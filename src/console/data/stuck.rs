//! Count unsuccessful tries since the last success within this run only.
use super::{AttemptAudit, Clock, Cost, RunAudit, Serialize, Store, options::Choice};
use metaphor_factory::{
    audit::AuditEvent, commands::console_text, estimate::gate_name, run::RunStatus,
};
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(super) struct Stuck {
    #[serde(skip)]
    pub code: &'static str,
    sentence: String,
    since: Option<String>,
    tries: usize,
    cost: Option<Cost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<Choice>>,
}

#[derive(Default)]
struct Failures<'a> {
    tries: usize,
    first: Option<&'a str>,
    calls: Vec<&'a AttemptAudit>,
}

impl<'a> Failures<'a> {
    fn fail(&mut self, call: &'a AttemptAudit) {
        self.first
            .get_or_insert(call.finished_at.as_deref().unwrap_or(&call.started_at));
        self.tries += 1;
        self.calls.push(call);
    }

    fn finish(self, clock: &Clock, code: &'static str, what: &str) -> Option<Stuck> {
        (self.tries >= 2).then(|| Stuck {
            code,
            sentence: format!("This run has {} {what} since the last pass.", self.tries),
            since: self.first.and_then(|at| clock.time(at)),
            tries: self.tries,
            cost: Some(Cost::calls(self.calls.into_iter())),
            options: None,
        })
    }
}

fn attempts<'a>(audit: &'a RunAudit, role: &str) -> Failures<'a> {
    let mut failures = Failures::default();
    for call in audit
        .attempts
        .iter()
        .filter(|call| call.role.as_deref() == Some(role))
    {
        match call.status.as_str() {
            "failed" | "timed_out" => failures.fail(call),
            "completed" => failures = Failures::default(),
            _ => {}
        }
    }
    failures
}

fn reviews(audit: &RunAudit) -> Failures<'_> {
    let mut failures = Failures::default();
    let calls: Vec<_> = audit
        .attempts
        .iter()
        .filter(|call| call.role.as_deref() == Some("review"))
        .collect();
    let completed: BTreeMap<_, _> = calls
        .iter()
        .copied()
        .filter(|call| call.status == "completed")
        .map(|call| (call.id, call))
        .collect();
    let mut results = BTreeMap::new();
    for round in &audit.rounds {
        let members: Vec<_> = round
            .attempts
            .iter()
            .filter_map(|id| completed.get(id).copied())
            .collect();
        if let Some(last) = members.last() {
            results.insert(last.id, (round, members));
        }
    }
    for call in calls {
        if matches!(call.status.as_str(), "failed" | "timed_out") {
            failures.fail(call);
        } else if let Some((round, members)) = results.remove(&call.id) {
            match round.blocking_findings {
                Some(0) => failures = Failures::default(),
                Some(_) => {
                    failures.tries += 1;
                    failures
                        .first
                        .get_or_insert(round.finished_at.as_deref().unwrap_or(&round.started_at));
                    failures.calls.extend(members);
                }
                None => {}
            }
        } else if call.status == "completed" && call.round.is_none() {
            failures = Failures::default();
        }
    }
    failures
}

fn check(
    store: &Store,
    audit: &RunAudit,
    events: &[AuditEvent],
    clock: &Clock,
) -> anyhow::Result<Option<Stuck>> {
    let mut failed = BTreeMap::new();
    crate::console::pages::visit_events(store, audit.run.id, events, |event| {
        if event.name != "gate_finished" {
            return;
        }
        let Some(name) = event
            .summary
            .as_deref()
            .map(gate_name)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        match event.result.as_deref() {
            Some("passed" | "reused") => {
                failed.remove(name);
            }
            Some("failed") => {
                let entry = failed
                    .entry(name.to_owned())
                    .or_insert((0usize, clock.time(&event.observed_at)));
                entry.0 += 1;
            }
            _ => {}
        }
    })?;
    Ok(failed
        .into_iter()
        .filter(|(_, (tries, _))| *tries >= 2)
        .max_by_key(|(_, (tries, _))| *tries)
        .map(|(name, (tries, since))| {
            let title = console_text(&name).unwrap_or_else(|| "a check".into());
            Stuck {
                code: "gate",
                sentence: format!(
                    "In this run, {title} failed {tries} times without a later pass."
                ),
                tries,
                since,
                cost: None,
                options: None,
            }
        }))
}

pub(super) fn read(
    store: &Store,
    audit: &RunAudit,
    clock: &Clock,
    events: &[AuditEvent],
) -> anyhow::Result<Vec<Stuck>> {
    if matches!(
        audit.run.status,
        RunStatus::Approved
            | RunStatus::ReportReady
            | RunStatus::Cancelled
            | RunStatus::Recovered
            | RunStatus::Failed
            | RunStatus::NotReproduced
    ) {
        return Ok(Vec::new());
    }
    let mut items: Vec<_> = [
        attempts(audit, "plan").finish(clock, "plan", "failed or timed out planning attempts"),
        attempts(audit, "implement").finish(
            clock,
            "implement",
            "failed or timed out implementation attempts",
        ),
        reviews(audit).finish(
            clock,
            "review",
            "failed review attempts or rounds with blocking findings",
        ),
        check(store, audit, events, clock)?,
    ]
    .into_iter()
    .flatten()
    .collect();
    items.sort_by(|a, b| a.since.cmp(&b.since));
    Ok(items)
}

pub(super) fn one(store: &Store, audit: &RunAudit, clock: &Clock) -> anyhow::Result<Option<Stuck>> {
    Ok(read(store, audit, clock, &store.events_after(audit.run.id, 0)?)?.pop())
}
