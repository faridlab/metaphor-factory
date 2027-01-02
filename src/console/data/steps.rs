use super::{Agent, AttemptAudit, Clock, List, RunAudit, Serialize, Store, Words};
use metaphor_factory::audit::{AuditEvent, PublicationStatus};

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

#[derive(Default)]
pub(super) struct Checks {
    pub recorded: bool,
    pub passed: Option<bool>,
    pub at: Option<String>,
    started: Option<String>,
    attempts: usize,
    open: usize,
    interrupted: bool,
    millis: Option<i64>,
    unknown: bool,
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
        for decision in &audit.gate_decisions {
            checks.outcome(Some(&decision.outcome));
        }
        if !checks.recorded {
            for baseline in &audit.baseline {
                checks.outcome(Some(
                    baseline.after_change.as_ref().unwrap_or(&baseline.outcome),
                ));
            }
        }
        if checks.passed != Some(false) && (checks.open > 0 || checks.unknown) {
            checks.passed = None;
        }
        Ok(checks)
    }

    fn outcome(&mut self, result: Option<&str>) {
        self.recorded = true;
        match result {
            Some("passed") => {
                self.passed.get_or_insert(true);
            }
            Some("failed" | "error" | "timed out" | "timed_out") => self.passed = Some(false),
            Some("cancelled" | "interrupted") => {
                self.interrupted = true;
                self.unknown = true;
            }
            Some("skipped" | "reused") => {}
            _ => self.unknown = true,
        }
    }

    fn event(&mut self, event: &AuditEvent, clock: &Clock) {
        match event.name.as_str() {
            "gate_started" | "baseline_started" => {
                if self.attempts == 0 {
                    self.started = clock.time(&event.observed_at);
                    self.millis = Some(0);
                }
                self.attempts += 1;
                self.open += 1;
                self.recorded = true;
            }
            "gate_finished" | "baseline_finished" => {
                let result = event.result.as_deref();
                self.outcome(result);
                if !matches!(result, Some("skipped" | "reused")) || self.open > 0 {
                    if self.open == 0 {
                        self.attempts += 1;
                    }
                    self.open = self.open.saturating_sub(1);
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
        let mut step = Step::new(GATE);
        step.attempts = self.attempts;
        step.started_at.clone_from(&self.started);
        step.duration_seconds = self
            .millis
            .filter(|&ms| self.open == 0 && ms >= 0)
            .map(|ms| ms / 1000);
        step.state = if self.open > 0 && active {
            RUNNING
        } else if self.passed == Some(false) {
            FAILED
        } else if self.open > 0 || self.interrupted {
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
