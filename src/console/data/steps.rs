use super::{Agent, AttemptAudit, Clock, List, RunAudit, Serialize, Store, Words};
use metaphor_factory::{
    audit::{AuditEvent, PublicationStatus},
    estimate::gate_name,
};
use std::collections::BTreeMap;

const PLAN: Words = Words::new("plan", "Planning the work");
pub(super) const IMPLEMENT: Words = Words::new("implement", "Writing the change");
pub(super) const GATE: Words = Words::new("gate", "Running the checks");
pub(super) const REVIEW: Words = Words::new("review", "Reviewing the change");
const PUBLISH: Words = Words::new("publish", "Publishing the result");

const PENDING: Words = Words::new("not_started", "Not started");
const RUNNING: Words = Words::new("running", "Running");
const DONE: Words = Words::new("done", "Done");
const FAILED: Words = Words::new("failed", "Failed");
const STOPPED: Words = Words::new("stopped", "Stopped");

#[derive(Serialize)]
pub(super) struct Step {
    #[serde(flatten)]
    description: Words,
    state: Words,
    #[serde(flatten)]
    agent: Agent,
    started_at: Option<String>,
    duration_seconds: Option<i64>,
    attempts: usize,
}

pub(super) fn first(audit: &RunAudit) -> Option<&str> {
    audit
        .attempts
        .iter()
        .find(|a| a.status != "not_started")
        .map(|a| a.started_at.as_str())
}

pub(super) fn kind(attempt: &AttemptAudit) -> Option<Words> {
    match attempt.role.as_deref() {
        Some("plan") => Some(PLAN),
        Some("implement" | "report") => Some(IMPLEMENT),
        Some("review" | "compatibility") => Some(REVIEW),
        _ => None,
    }
}

impl Step {
    fn new(step: Words) -> Self {
        Self {
            description: step,
            state: PENDING,
            agent: Agent::default(),
            started_at: None,
            duration_seconds: None,
            attempts: 0,
        }
    }

    fn attempt(&mut self, attempt: &AttemptAudit, clock: &Clock) {
        if attempt.status == "not_started" {
            return;
        }
        let duration = attempt
            .finished_at
            .as_deref()
            .and_then(|end| clock.elapsed(&attempt.started_at, Some(end)));
        if self.attempts == 0 {
            self.started_at = clock.time(&attempt.started_at);
            self.duration_seconds = duration;
        } else {
            self.duration_seconds = self
                .duration_seconds
                .zip(duration)
                .and_then(|(a, b)| a.checked_add(b));
        }
        self.attempts += 1;
        self.agent = Agent::from_attempt(Some(attempt));
        self.state = match attempt.status.as_str() {
            "running" => RUNNING,
            "completed" => DONE,
            "failed" | "timed_out" => FAILED,
            _ => STOPPED,
        };
    }
}

#[derive(PartialEq, Eq)]
enum Outcome {
    Open,
    Passed,
    Failed,
    Interrupted,
    Unknown,
}

#[derive(Default)]
pub(super) struct Checks {
    pub recorded: bool,
    pub passed: Option<bool>,
    pub at: Option<String>,
    started: Option<String>,
    attempts: usize,
    latest: BTreeMap<String, Outcome>,
    millis: Option<i64>,
}

impl Checks {
    pub fn read(
        store: &Store,
        audit: &RunAudit,
        events: &[AuditEvent],
        clock: &Clock,
    ) -> anyhow::Result<Self> {
        let mut checks = Self::default();
        for event in events {
            checks.event(event, clock);
        }
        if events.len() == 64 {
            let mut cursor = events[63].id;
            loop {
                let page = store.events_after(audit.run.id, cursor)?;
                for event in &page {
                    checks.event(event, clock);
                }
                if page.len() < 64 {
                    break;
                }
                cursor = page[63].id;
            }
        }
        if !checks.recorded {
            for baseline in &audit.baseline {
                checks.outcome(
                    &baseline.name,
                    Some(baseline.after_change.as_ref().unwrap_or(&baseline.outcome)),
                );
            }
        }
        let revision = audit
            .rounds
            .last()
            .and_then(|round| round.revision.as_ref())
            .or_else(|| audit.review.as_ref().map(|review| &review.revision))
            .or_else(|| {
                audit
                    .gate_decisions
                    .last()
                    .map(|decision| &decision.revision)
            });
        for decision in &audit.gate_decisions {
            if revision.is_none_or(|current| current == &decision.revision) {
                checks.outcome(&decision.gate, Some(&decision.outcome));
            }
        }
        checks.passed = if checks.latest.values().any(|v| *v == Outcome::Failed) {
            Some(false)
        } else if !checks.latest.is_empty() && checks.latest.values().all(|v| *v == Outcome::Passed)
        {
            Some(true)
        } else {
            None
        };
        Ok(checks)
    }

    fn outcome(&mut self, name: &str, result: Option<&str>) {
        self.recorded = true;
        let outcome = match result {
            Some("passed" | "reused") => Outcome::Passed,
            Some("failed" | "error" | "timed out" | "timed_out") => Outcome::Failed,
            Some("cancelled" | "interrupted") => Outcome::Interrupted,
            Some("skipped") => {
                self.latest.remove(name);
                return;
            }
            _ => Outcome::Unknown,
        };
        self.latest.insert(name.to_owned(), outcome);
    }

    fn event(&mut self, event: &AuditEvent, clock: &Clock) {
        let name = gate_name(event.summary.as_deref().unwrap_or_default());
        match event.name.as_str() {
            "gate_started" | "baseline_started" => {
                if self.attempts == 0 {
                    self.started = clock.time(&event.observed_at);
                    self.millis = Some(0);
                }
                self.attempts += 1;
                self.latest.insert(name.to_owned(), Outcome::Open);
                self.recorded = true;
            }
            "gate_finished" | "baseline_finished" => {
                let result = event.result.as_deref();
                let open = self.latest.get(name) == Some(&Outcome::Open);
                self.outcome(name, result);
                if open || !matches!(result, Some("skipped" | "reused")) {
                    if !open {
                        self.attempts += 1;
                    }
                    self.millis = self
                        .millis
                        .zip(event.duration_ms)
                        .and_then(|(sum, n)| sum.checked_add(n));
                }
            }
            _ => return,
        }
        self.at = clock.time(&event.observed_at);
    }

    fn step(&self, active: bool) -> Step {
        let open = self.latest.values().any(|v| *v == Outcome::Open);
        let mut step = Step::new(GATE);
        step.attempts = self.attempts;
        step.started_at.clone_from(&self.started);
        step.duration_seconds = self
            .millis
            .filter(|&ms| !open && ms >= 0)
            .map(|ms| ms / 1000);
        step.state = if open && active {
            RUNNING
        } else if self.passed == Some(false) {
            FAILED
        } else if open || self.latest.values().any(|v| *v == Outcome::Interrupted) {
            STOPPED
        } else if self.recorded {
            DONE
        } else {
            PENDING
        };
        step
    }
}

pub(super) fn list(
    store: &Store,
    audit: &RunAudit,
    checks: &Checks,
    clock: &Clock,
    active: bool,
) -> List<Step> {
    let mut plan = Step::new(PLAN);
    let mut implement = Step::new(IMPLEMENT);
    let mut review = Step::new(REVIEW);
    let mut publish = Step::new(PUBLISH);
    let mut planned = audit.technical_plan.is_some();
    for attempt in &audit.attempts {
        match kind(attempt).map(|k| k.code) {
            Some("plan") => {
                planned = true;
                plan.attempt(attempt, clock);
            }
            Some("implement") => implement.attempt(attempt, clock),
            Some("review") => review.attempt(attempt, clock),
            _ => {}
        }
    }
    if !planned {
        planned = store.workflow_snapshot(audit).is_ok_and(|saved| {
            saved.plan["steps"]
                .as_array()
                .is_some_and(|steps| steps.iter().any(|step| step["kind"] == "plan"))
        });
    }
    publish.state = match audit.dit_publication {
        Some(PublicationStatus::Published) => DONE,
        Some(PublicationStatus::Pending) => STOPPED,
        None => PENDING,
    };
    planned
        .then_some(plan)
        .into_iter()
        .chain([implement, checks.step(active), review, publish])
        .collect()
}
