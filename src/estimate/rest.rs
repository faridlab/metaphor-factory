//! Active work left at the current group of calls.
use super::{
    History, MINIMUM, RunStatus, Store, Target, UNREADABLE, Value, history::Record, json, range,
};
use crate::run::Run;

struct Point<'a> {
    role: &'a str,
    number: usize,
    start: Option<i64>,
}

impl Point<'_> {
    fn elapsed(&self, record: &Record, now: i64) -> Option<u64> {
        self.start
            .and_then(|from| record.active(Some(from), Some(now)))
    }

    fn step(&self, elapsed: Option<u64>) -> Value {
        json!({"role":self.role,"number":self.number,"active_seconds":elapsed})
    }
}

impl Record {
    // Matching checks only the roles in the target. An implementer alone
    // cannot identify which reviewer will be used.
    fn comparison(&self) -> Option<Target> {
        self.observed(None)
            .filter(|t| t.models.contains_key("implement") && t.models.contains_key("review"))
    }

    fn points(&self) -> Vec<Point<'_>> {
        let mut groups = Vec::new();
        let mut counts = std::collections::BTreeMap::new();
        let mut previous = "";
        for call in &self.calls {
            let role = call.role.as_str();
            if role == "compatibility" || role == previous {
                continue;
            }
            previous = role;
            let count = counts.entry(role).or_insert(0);
            *count += 1;
            groups.push(Point {
                role,
                number: *count,
                start: call.start,
            });
        }
        groups
    }

    fn tail(&self, point: &Point<'_>) -> Option<u64> {
        let start = self
            .points()
            .into_iter()
            .find(|p| p.role == point.role && p.number == point.number)?
            .start?;
        self.active(Some(start), None)
    }

    fn observed(&self, policy: Option<&Target>) -> Option<Target> {
        let workflow = self
            .workflow
            .as_ref()
            .or_else(|| policy.map(|p| &p.workflow))?
            .clone();
        let mut models = super::BTreeMap::new();
        for call in self.calls.iter().filter(|c| c.role != "compatibility") {
            let selection = call.model.as_ref()?;
            let role = call.profile.as_ref().unwrap_or(&call.role);
            if models
                .insert(role.clone(), selection.clone())
                .is_some_and(|old| old != *selection)
            {
                return None;
            }
        }
        Some(Target {
            workflow,
            models,
            project: self.project.clone(),
            digest: policy.map_or_else(String::new, |p| p.digest.clone()),
        })
    }
}

fn unknown(state: &str, reason: &str) -> Value {
    json!({"version":1,"state":state,"seconds":null,"reason":reason,"step":null,"basis":null})
}

fn inactive(status: RunStatus, current: Option<&Record>) -> Option<Value> {
    let reason = match status {
        RunStatus::Approved
        | RunStatus::Failed
        | RunStatus::Cancelled
        | RunStatus::Recovered
        | RunStatus::NotReproduced => return Some(unknown("finished", "finished")),
        RunStatus::Registered | RunStatus::GateHeld if current.is_some_and(|r| r.pending) => {
            "Waiting for the owner to decide on the plan."
        }
        RunStatus::Registered
            if current
                .is_some_and(|r| matches!(r.hold.as_deref(), Some("question" | "exception"))) =>
        {
            "Waiting for owner input."
        }
        RunStatus::Registered
            if current.is_some_and(|r| r.hold.as_deref() == Some("operator_paused")) =>
        {
            "Waiting for the operator to resume the run."
        }
        RunStatus::NeedsInput => "Waiting for owner input.",
        RunStatus::GateHeld => "Waiting for an operator to resolve the hold.",
        RunStatus::TrackerHeld => "Waiting for the tracker.",
        RunStatus::Interrupted => "Waiting for operator recovery.",
        RunStatus::AwaitingApproval | RunStatus::ChangesRequired | RunStatus::ReportReady => {
            "Waiting for the owner to review the result."
        }
        RunStatus::Registered
        | RunStatus::Implementing
        | RunStatus::Checking
        | RunStatus::Reviewing
        | RunStatus::Cancelling => return None,
    };
    Some(unknown("waiting", reason))
}

impl History {
    fn full(&self, id: i64, policy: Option<&Target>, state: &str) -> Value {
        let Some(target) = policy else {
            return unknown(state, "The stored policy is unavailable.");
        };
        let sample = self.sample(target, Some(id));
        sample.full(state, sample.duration())
    }

    pub(super) fn remaining(
        &self,
        id: i64,
        status: RunStatus,
        now: i64,
        policy: Option<&Target>,
    ) -> Value {
        let current = self.runs.get(&id);
        if let Some(answer) = inactive(status, current) {
            return answer;
        }
        if status == RunStatus::Registered {
            let saved = if policy.is_none() {
                current.and_then(Record::comparison)
            } else {
                None
            };
            return self.full(id, policy.or(saved.as_ref()), "not_started");
        }
        let Some(run) = current else {
            return unknown("running", "No recorded workflow.");
        };
        let Some(point) = run.points().pop() else {
            return self.full(id, policy, "running");
        };
        let elapsed = point.elapsed(run, now);
        let Some(target) = run.observed(policy) else {
            let mut answer = unknown(
                "running",
                "The workflow or a single model for each role is unknown.",
            );
            answer["step"] = point.step(elapsed);
            return answer;
        };
        self.sample(&target, Some(id)).at_point(&point, elapsed)
    }
}

impl super::history::Sample<'_> {
    pub(super) fn duration(&self) -> Option<super::Range<u64>> {
        range(self.records.iter().map(|r| r.active(None, None)))
    }

    fn full(&self, state: &str, seconds: Option<super::Range<u64>>) -> Value {
        json!({"version":1,"state":state,"step":null,"basis":self.basis,"seconds":seconds,
            "reason":seconds.is_none().then_some("Fewer than five comparable runs have complete times.")})
    }

    fn at_point(&self, point: &Point<'_>, elapsed: Option<u64>) -> Value {
        let step = point.step(elapsed);
        let tails: Vec<_> = self.records.iter().filter_map(|r| r.tail(point)).collect();
        let seconds = elapsed.and_then(|used| {
            range(
                tails
                    .iter()
                    .map(|&time| time.checked_sub(used).filter(|&n| n > 0)),
            )
        });
        let reason = if elapsed.is_none() {
            Some("The current work interval is incomplete.")
        } else if tails.len() < MINIMUM {
            Some("Fewer than five comparable runs reached this step with complete times.")
        } else if seconds.is_none() {
            Some("This run is already slower than too many comparable runs.")
        } else {
            None
        };
        json!({"version":1,"state":"running","seconds":seconds,"step":step,"basis":self.basis,"reason":reason})
    }
}

/// Reuse one history and one clock reading across a list of audited runs.
pub struct Remaining {
    data: Option<(History, i64)>,
}

impl Remaining {
    #[must_use]
    pub fn load(store: &Store) -> Self {
        let data = store
            .read_snapshot(|| {
                Ok((
                    History::load(&store.connection)?,
                    store
                        .connection
                        .query_row("SELECT unixepoch()", [], |r| r.get(0))?,
                ))
            })
            .ok();
        Self { data }
    }

    /// Compare an audited run using only recorded selections. Reuse the
    /// same sample for the whole run and the current step.
    #[cfg(unix)]
    #[must_use]
    pub fn forecast(&self, run: &Run) -> Value {
        let id = run.id.get();
        let Some((history, now, record)) = self
            .data
            .as_ref()
            .and_then(|(history, now)| history.runs.get(&id).map(|record| (history, *now, record)))
        else {
            return json!({"remaining":self.for_run(run, || None)});
        };
        let active = record.active(None, Some(now));
        // A started run is compared by the roles called so far, as `for_run` does.
        let target = if run.status == RunStatus::Registered {
            record.comparison()
        } else {
            record.observed(None)
        };
        let Some(target) = target else {
            return json!({"active_seconds":active});
        };
        let sample = history.sample(&target, Some(id));
        let estimate = sample.duration();
        let (_, cost, complete) = sample.prices();
        let remaining = if inactive(run.status, Some(record)).is_some() {
            Value::Null
        } else if run.status == RunStatus::Registered {
            sample.full("not_started", estimate)
        } else if let Some(point) = record.points().pop() {
            sample.at_point(&point, point.elapsed(record, now))
        } else {
            Value::Null
        };
        json!({"estimate":estimate, "active_seconds":active, "remaining":remaining,
            "cost_estimate":super::Sample::price(cost, complete)})
    }

    /// Pass the effective run status from the audit. Resolve a saved policy
    /// only when the attempt history does not identify the work to come.
    #[must_use]
    pub fn for_run(&self, run: &Run, policy: impl FnOnce() -> Option<Target>) -> Value {
        let Some((history, now)) = &self.data else {
            return inactive(run.status, None).unwrap_or_else(|| {
                unknown(
                    if run.status == RunStatus::Registered {
                        "not_started"
                    } else {
                        "running"
                    },
                    UNREADABLE,
                )
            });
        };
        let id = run.id.get();
        let current = history.runs.get(&id);
        if let Some(answer) = inactive(run.status, current) {
            return answer;
        }
        let needed = run.status == RunStatus::Registered
            || current.is_some_and(|r| r.workflow.is_none() || r.points().is_empty());
        let target = needed.then(policy).flatten();
        history.remaining(id, run.status, *now, target.as_ref())
    }
}
