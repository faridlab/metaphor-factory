//! Keep progress independent of the run status and the recovery checkpoint.
use super::{
    ExecutionError, Gate, GateError, GateOutcome, GateRecord, Revision, RunId, Store, StoreError,
    WorkflowError, repair,
};
use crate::{gates::GateFailure, store::StepResult};

#[derive(Clone, Copy)]
pub(super) struct Step<'a> {
    store: &'a Store,
    run: RunId,
    baseline: bool,
}

impl<'a> Step<'a> {
    pub(super) fn new(store: &'a Store, run: RunId, base: &Revision, tested: &Revision) -> Self {
        Self {
            store,
            run,
            baseline: base == tested,
        }
    }

    pub(super) fn start(self, name: &str) -> Result<(), StoreError> {
        let event = if self.baseline {
            "baseline_started"
        } else {
            "gate_started"
        };
        self.store.gate_event(self.run, event, name)
    }

    fn finish(
        self,
        name: &str,
        outcome: StepResult,
        receipt: Option<(&str, &str)>,
    ) -> Result<(), StoreError> {
        let event = if self.baseline {
            "baseline_finished"
        } else {
            "gate_finished"
        };
        self.store
            .gate_checkpoint(self.run, event, name, outcome, receipt)
    }

    pub(super) fn gate(
        self,
        gate: &Gate,
        result: &Result<GateRecord, GateError>,
        receipt: Option<(&str, &str)>,
    ) -> Result<(), StoreError> {
        let outcome = match result {
            Ok(record) => measured(record),
            Err(error) => failure(error),
        };
        self.finish(&gate.event_name(Some(result)), outcome, receipt)
    }

    pub(super) fn skipped(self, name: &str) -> Result<(), StoreError> {
        self.finish(&format!("{name} (skipped)"), unmeasured("skipped"), None)
    }

    pub(super) fn reused(self, gate: &Gate) -> Result<(), StoreError> {
        self.finish(
            &format!("{} (reused)", gate.name()),
            unmeasured("reused"),
            None,
        )
    }

    pub(super) fn check(
        self,
        name: &str,
        execute: impl FnOnce() -> Result<GateRecord, WorkflowError>,
    ) -> Result<GateRecord, WorkflowError> {
        self.start(name)?;
        let result = execute();
        let outcome = match &result {
            Ok(record) => measured(record),
            Err(WorkflowError::Gate(error)) => failure(error),
            Err(error) if error.cancelled() => unmeasured("cancelled"),
            Err(WorkflowError::Store(StoreError::Execution(ExecutionError::TimedOut))) => {
                unmeasured("timed out")
            }
            Err(_) => unmeasured("error"),
        };
        let finished = self.finish(name, outcome, None);
        let record = result?;
        finished?;
        Ok(record)
    }
}

fn unmeasured(result: &'static str) -> StepResult {
    StepResult {
        result: Some(result),
        duration_ms: None,
    }
}

fn failure(error: &GateError) -> StepResult {
    unmeasured(match error {
        GateError::Execution(ExecutionError::Cancelled) => "cancelled",
        GateError::Execution(ExecutionError::TimedOut) => "timed out",
        _ => "error",
    })
}

fn measured(record: &GateRecord) -> StepResult {
    if record.outcome == GateOutcome::Skipped {
        return unmeasured("skipped");
    }
    if record.reused_from.is_some() {
        return unmeasured("reused");
    }
    let details = record.diagnostics.as_ref();
    let result = match details.and_then(|d| d.failure_reason) {
        Some(GateFailure::Cancelled) => "cancelled",
        Some(GateFailure::TimedOut) => "timed out",
        _ => repair::outcome_name(record.outcome),
    };
    StepResult {
        result: Some(result),
        duration_ms: details.and_then(|d| i64::try_from(d.duration_ms).ok()),
    }
}

#[test]
fn gate_results_distinguish_failures_from_interruptions() -> anyhow::Result<()> {
    let revision = Revision::try_from("a".repeat(40))?;
    for (reason, expected) in [
        (None, "passed"),
        (Some(GateFailure::Browser), "failed"),
        (Some(GateFailure::Execution), "unavailable"),
        (Some(GateFailure::TimedOut), "timed out"),
        (Some(GateFailure::Cancelled), "cancelled"),
    ] {
        let mut record =
            GateRecord::built_in("tests", &revision, "local", 0, 123, reason, String::new());
        let result = measured(&record);
        assert_eq!(result.result, Some(expected));
        assert_eq!(result.duration_ms, Some(123));
        record.outcome = GateOutcome::Skipped;
        assert_eq!(measured(&record).result, Some("skipped"));
        assert_eq!(measured(&record).duration_ms, None);
    }
    assert_eq!(failure(&GateError::StaleRevision).result, Some("error"));
    Ok(())
}
