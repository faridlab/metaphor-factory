//! Split provider admission, supervision and recording at the thread boundary.
use std::sync::atomic::Ordering;

use super::{
    Adapter, AtomicBool, AttemptKind, AttemptOptions, Completion, Duration, ExecutionError,
    PreparedCall, Progress, RecordedAttempt, Redactor, Request, RunId, Store, StoreError,
    supervisor,
};
use crate::limits::Reservation;
use crate::provider::{Invocation, ProviderError, Role, Usage};

pub(crate) struct Job {
    attempt: i64,
    invocation: Result<Invocation, ExecutionError>,
    decoder: Box<dyn Adapter + Send>,
    timeout: Duration,
    markers: usize,
}

struct Activity {
    name: &'static str,
    model: Option<String>,
    path: Option<String>,
    usage: Option<Usage>,
    at_least: u32,
    reset: Option<crate::limits::wait::Reset>,
}

pub(crate) struct Finished {
    attempt: i64,
    started: bool,
    markers: usize,
    events: Vec<Activity>,
    reads: Vec<String>,
    outcome: Result<Completion, ExecutionError>,
}

impl Job {
    pub(crate) fn run(mut self, stop: &AtomicBool) -> Finished {
        let mut events = Vec::new();
        let mut started = false;
        let outcome = self.invocation.and_then(|invocation| {
            supervisor::execute_observed(
                &mut *self.decoder,
                invocation,
                self.timeout,
                stop,
                None,
                &mut started,
                |event| {
                    let forbidden = matches!(event.name, "editing" | "running_command");
                    let terminal = matches!(
                        event.name,
                        "provider_completed" | "provider_failed" | "rate_limited"
                    );
                    if events.len() < 253 || forbidden || terminal {
                        if events.len() >= 256 {
                            return Err(ExecutionError::OutputLimit);
                        }
                        events.push(Activity {
                            name: event.name,
                            model: event.model.map(str::to_owned),
                            path: event.path.filter(|p| p.len() <= 4096).map(str::to_owned),
                            usage: event.usage.cloned(),
                            at_least: event.at_least,
                            reset: event.reset,
                        });
                    }
                    if forbidden {
                        return Err(ProviderError::ReviewOperation.into());
                    }
                    Ok(())
                },
            )
        });
        if outcome.is_err() {
            stop.store(true, Ordering::Relaxed);
        }
        Finished {
            attempt: self.attempt,
            started,
            markers: self.markers,
            events,
            reads: self.decoder.take_review_reads(),
            outcome,
        }
    }
}

impl Store {
    pub(crate) fn reserve_review(
        &self,
        id: RunId,
        adapter: &dyn Adapter,
        request: &Request<'_>,
        timeout: Duration,
        options: AttemptOptions<'_>,
        settings: (&str, Option<Reservation>),
    ) -> Result<Job, StoreError> {
        let decoder = adapter
            .review_decoder()
            .ok_or(ExecutionError::Protocol(ProviderError::ReviewContext))?;
        let (version, reservation) = settings;
        let invocation = adapter
            .prepare_probed(request, options.selection, false)
            .map_err(ExecutionError::from);
        let call = PreparedCall {
            id,
            request,
            project: options.project,
            selection: options.selection,
            agent: options.agent,
            templates: options.templates,
            round: options.round,
            kind: AttemptKind::Role,
            review_pass: options.review_pass,
            version,
            invocation,
        };
        let (attempt, switched) = self.reserve_call(
            adapter,
            timeout,
            &Redactor::for_process(),
            reservation,
            &call,
        )?;
        Ok(Job {
            attempt,
            invocation: call.invocation,
            decoder,
            timeout,
            markers: usize::from(switched)
                + usize::from(call.agent.is_some())
                + call.templates.len(),
        })
    }

    pub(crate) fn abandon_reviews(&self, jobs: &[Job]) -> Result<(), StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        for job in jobs {
            tx.execute(
                "UPDATE attempts SET status='not_started',finished_at=CURRENT_TIMESTAMP
                WHERE id=?1 AND status='running'",
                [job.attempt],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn finish_review_pass(
        &self,
        id: RunId,
        adapter: &dyn Adapter,
        checkout: &std::path::Path,
        finished: Finished,
    ) -> Result<(RecordedAttempt, Vec<String>), StoreError> {
        let Finished {
            attempt,
            started,
            markers,
            events,
            reads,
            outcome,
        } = finished;
        let mut progress = Progress {
            account: adapter.account().to_owned(),
            count: markers,
            ..Progress::default()
        };
        let redactor = Redactor::for_process();
        let request = Request {
            role: Role::Review,
            checkout,
            prompt: "",
        };
        let mut recorded = Ok(());
        for event in events {
            recorded = progress.observe(
                self,
                attempt,
                &request,
                &redactor,
                supervisor::Observation {
                    name: event.name,
                    model: event.model.as_deref(),
                    path: event.path.as_deref(),
                    usage: event.usage.as_ref(),
                    at_least: event.at_least,
                    reset: event.reset,
                },
            );
            if recorded.is_err() {
                break;
            }
        }
        self.finish_attempt(id, attempt, adapter, started, &progress, &outcome)?;
        let completion = outcome?;
        recorded?;
        Ok((
            RecordedAttempt {
                id: attempt,
                completion,
            },
            reads,
        ))
    }
}
