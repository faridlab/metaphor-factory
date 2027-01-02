//! Bounded batches within a single workflow operation.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{
    Candidate, Gate, GateError, GateOutcome, GateRecord, Revision, Round, WorkflowError, Worktree,
    definition, digest, repair, safety, slots, steps::Step, verify_revision,
};
use crate::gates::Operation;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    #[serde(default = "one")]
    max: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reservation: Option<crate::limits::Reservation>,
}

fn one() -> u8 {
    1
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max: one(),
            reviewers: Vec::new(),
            reservation: None,
        }
    }
}

impl Settings {
    pub(crate) fn enabled(&self) -> bool {
        self.max > 1
    }

    pub(super) fn configure(
        &self,
        gates: &mut [Gate],
        integration: Option<&mut crate::integration::IntegrationPolicy>,
    ) -> Result<(), WorkflowError> {
        self.check_reviewers(&self.reviewers)?;
        if self.enabled() {
            if let Some(options) = integration.and_then(|i| i.target_moved.as_mut()) {
                options.reserve_builds();
            }
            for gate in gates {
                gate.reserve_build();
            }
        }
        Ok(())
    }

    pub(super) fn check_reviewers(&self, reviewers: &[String]) -> Result<(), WorkflowError> {
        let mut seen = BTreeSet::new();
        if !(1..=4).contains(&self.max)
            || reviewers.len() > usize::from(self.max)
            || reviewers.len() == 1
            || self
                .reservation
                .is_some_and(|r| reviewers.is_empty() || !r.valid())
            || reviewers.iter().any(|name| {
                name.len() > 32 || !crate::model_policy::valid_id(name) || !seen.insert(name)
            })
        {
            return Err(WorkflowError::Resources("parallel.max must be 1 to 4. Supply either no reviewers or two to max distinct review focuses".into()));
        }
        Ok(())
    }

    // Only adjacent gates share a batch. A conflict starts a new batch,
    // so even starts and resource waits follow the declared order.
    fn width(&self, gates: &[Gate], indices: &[usize]) -> usize {
        let mut held = BTreeSet::new();
        indices
            .iter()
            .take(usize::from(self.max))
            .take_while(|&&index| {
                let gate = &gates[index];
                gate.baseline.is_none()
                    && matches!(gate.operation, Operation::Native { .. })
                    && gate.resources().iter().all(|name| held.insert(name))
            })
            .count()
    }
}

struct Check<'a> {
    gate: &'a Gate,
    artifact: PathBuf,
    key: String,
    cache: Option<String>,
    saved: Option<GateRecord>,
}

impl Round<'_> {
    // Only the owner polls SQLite and the tracker. Supervisors inherit the run
    // identity, including its process markers and emergency stop generation.
    pub(super) fn batch<T: Send, R: Send>(
        &self,
        jobs: Vec<T>,
        work: impl Fn(T, &AtomicBool) -> R + Sync,
    ) -> (Vec<R>, Result<(), WorkflowError>) {
        let stop = AtomicBool::new(false);
        let work = &work;
        let stop = &stop;
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for job in jobs {
                let control = safety::current();
                workers.push(scope.spawn(move || {
                    let _scope = safety::install(control);
                    crate::supervisor::batch_child();
                    work(job, stop)
                }));
            }
            let mut owner = Ok(());
            let mut last_claim = Instant::now();
            while workers.iter().any(|worker| !worker.is_finished()) {
                if owner.is_ok() {
                    // Cancellation polling is local. A shared claim check can fetch Git.
                    owner = if last_claim.elapsed() >= Duration::from_secs(1) {
                        last_claim = Instant::now();
                        self.check_owner()
                    } else {
                        slots::check_cancel(self.cancel)
                    };
                    if owner.is_err() {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let records = workers
                .into_iter()
                .map(|worker| worker.join().expect("supervisor panicked"))
                .collect();
            (records, owner.and_then(|()| self.check_owner()))
        })
    }

    pub(super) fn finish_gate(
        &self,
        step: Step<'_>,
        gate: &Gate,
        artifact: &Path,
        checkpoint: Option<(&str, &str)>,
        result: Result<GateRecord, GateError>,
    ) -> Result<GateRecord, WorkflowError> {
        let input = self.input;
        let result = result.and_then(|mut record| {
            record.bind_policy(&input.policy.digest);
            record.persist(&input.state_dir.join(artifact))?;
            Ok(record)
        });
        let checkpoint = checkpoint.filter(|_| !input.policy.document.selecting());
        let receipt = match (&result, checkpoint) {
            (Ok(record), Some((key, slot))) if record.outcome == GateOutcome::Passed => Some((
                key,
                format!("{slot}:{}", digest(&serde_json::to_vec_pretty(record)?)),
            )),
            _ => None,
        };
        let finished = step.gate(
            gate,
            &result,
            receipt.as_ref().map(|(key, value)| (*key, value.as_str())),
        );
        let record = result?;
        finished?;
        Ok(record)
    }

    pub(super) fn verify_gates(
        &self,
        operation: &definition::Operation,
        current: &mut Candidate,
    ) -> Result<Option<GateRecord>, WorkflowError> {
        let tested = &current.changes.tested;
        let artifacts = &current.directory;
        let selection = &current.selection;
        let policy = &self.input.policy.document;
        let slot = digest(&serde_json::to_vec(&self.slot)?);
        let mut remaining = operation.gates.as_slice();
        while !remaining.is_empty() {
            // Container cleanup and mount authorization are scoped to the
            // original run checkout, so these gates keep their serial path.
            let width = if policy.parallel.enabled() && self.input.worker.is_none() {
                policy.parallel.width(&policy.gates, remaining)
            } else {
                0
            };
            let (indices, rest) = remaining.split_at(width.max(1));
            remaining = rest;
            let mut checks = Vec::new();
            for &index in indices {
                let gate = &policy.gates[index];
                safety::check()?;
                if self.number.is_some() {
                    gate.verify_target(self.checkout.path(), self.input.orcargo)?;
                }
                let artifact = artifacts.join(format!("gate-{index}.json"));
                let (saved, cache) = if policy.requires_chaos(gate.name(), &current.changes.files) {
                    (None, None)
                } else if policy.selecting() {
                    selection.lookup(self, gate, tested, &artifact)?
                } else {
                    (
                        self.cached_gate(index, gate, tested, &artifact, &slot)?,
                        None,
                    )
                };
                checks.push(Check {
                    cache,
                    gate,
                    artifact,
                    key: format!("$.g{index}"),
                    saved,
                });
            }
            if width > 0 {
                self.run_checks(&mut checks, tested, tested, &slot)?;
                for check in &checks {
                    if let Some(record) = &check.saved {
                        self.save_decision(&check.artifact, record, check.cache.as_deref())?;
                    }
                }
            }
            for check in checks {
                let gate = check.gate;
                let record = match check.saved {
                    Some(saved) => saved,
                    None => self.run_gate(
                        gate,
                        tested,
                        &check.artifact,
                        gate.reusable()
                            .then_some((check.key.as_str(), slot.as_str())),
                    )?,
                };
                if width == 0 {
                    self.save_decision(&check.artifact, &record, check.cache.as_deref())?;
                }
                // A cancelled sibling can precede the first actual failure.
                if record.cancelled() {
                    continue;
                }
                if gate.baseline.is_some() {
                    self.record_comparison(&record)?;
                }
                if !matches!(record.outcome, GateOutcome::Passed | GateOutcome::Skipped) {
                    let isolated = self.input.worker.is_some();
                    if self.number.is_some() && gate.repairable(&record, isolated) {
                        return Ok(Some(record));
                    }
                    if policy.repeat_failed && gate.failed_test(&record, isolated) {
                        self.diagnose(&record, current, 0)?;
                    }
                    return Err(WorkflowError::GateHeld(record.hold_reason()));
                }
                current.evidence.push(record.evidence(check.artifact));
                current.records.push(record);
            }
        }
        Ok(None)
    }

    // Keep the original checkout pinned while testing a clean copy of either revision.
    pub(super) fn check_copy(
        &self,
        gate: &Gate,
        current: &Revision,
        tested: &Revision,
        artifact: &Path,
    ) -> Result<GateRecord, WorkflowError> {
        let mut check = Check {
            gate,
            artifact: artifact.to_owned(),
            cache: None,
            key: String::new(),
            saved: None,
        };
        self.run_checks(std::slice::from_mut(&mut check), current, tested, "")?;
        check.saved.ok_or(WorkflowError::ReviewMismatch)
    }

    fn run_checks(
        &self,
        checks: &mut [Check<'_>],
        current: &Revision,
        tested: &Revision,
        slot: &str,
    ) -> Result<(), WorkflowError> {
        let input = self.input;
        let limits = &input.policy.resource_limits;
        let pending: Vec<_> = checks.iter_mut().filter(|c| c.saved.is_none()).collect();
        if pending.is_empty() {
            return Ok(());
        }
        let resources: Vec<_> = pending
            .iter()
            .flat_map(|c| c.gate.resources())
            .cloned()
            .collect();
        limits.run(self.store, input.run, &resources, self.cancel, || {
            verify_revision(self.checkout.path(), current)?;
            let mut trees = Vec::new();
            let mut jobs = Vec::new();
            for check in &pending {
                slots::check_cancel(self.cancel)?;
                let tree = tempfile::Builder::new()
                    .prefix("gate-work-")
                    .tempdir_in(input.state_dir.join(self.artifacts))?;
                let path = Worktree::disposable(self.checkout.path(), tested, tree.path())?;
                trees.push(tree);
                limits.check_disk(input.state_dir)?;
                jobs.push((check.gate, path));
            }
            self.check_owner()?;
            let step = Step::new(self.store, input.run, self.checkout.base(), tested);
            for check in &pending {
                step.start(check.gate.name())?;
            }
            let environment = input.environment;
            let scanner = input.scanner();
            let timeout = Duration::from_secs(input.policy.document.timeout_seconds);
            let allocation = self.slot;
            let (results, owner) = self.batch(jobs, |(gate, path), stop| {
                let result = gate.run_in_slot(
                    &path,
                    tested,
                    environment,
                    timeout,
                    stop,
                    (None, scanner, allocation),
                );
                if !result
                    .as_ref()
                    .is_ok_and(|r| r.outcome == GateOutcome::Passed)
                {
                    stop.store(true, Ordering::Relaxed);
                }
                result
            });
            let result = self.collect_checks(step, pending, results, owner, slot);
            if result.as_ref().is_err_and(WorkflowError::unconfirmed_stop) {
                // Recovery must confirm the process groups before removing their files.
                for tree in trees {
                    let _ = tree.keep();
                }
            }
            result?;
            Ok(verify_revision(self.checkout.path(), current)?)
        })
    }

    fn collect_checks(
        &self,
        step: Step<'_>,
        checks: Vec<&mut Check<'_>>,
        results: Vec<Result<GateRecord, GateError>>,
        owner: Result<(), WorkflowError>,
        slot: &str,
    ) -> Result<(), WorkflowError> {
        let mut error = None;
        let mut failed = false;
        let mut cancelled = false;
        for (check, result) in checks.into_iter().zip(results) {
            let checkpoint = check.gate.reusable().then_some((check.key.as_str(), slot));
            match self.finish_gate(step, check.gate, &check.artifact, checkpoint, result) {
                Ok(record) => {
                    if record.cancelled() {
                        cancelled = true;
                    } else if record.outcome != GateOutcome::Passed && !failed {
                        failed = true;
                        safety::gate_failure(
                            &record.name,
                            record.exit_code,
                            &repair::normalize(record.redacted_log()),
                        );
                    }
                    check.saved = Some(record);
                }
                Err(reason) if error.is_none() || reason.unconfirmed_stop() => error = Some(reason),
                Err(_) => {}
            }
        }
        if let Some(reason) = error {
            return Err(reason);
        }
        owner?;
        if !failed && cancelled {
            return Err(WorkflowError::Cancelled);
        }
        Ok(())
    }
}
