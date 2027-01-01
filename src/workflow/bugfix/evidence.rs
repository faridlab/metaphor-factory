use super::{ApprovalError, Diagnosis, Gate, GateOutcome, Inputs, Path, Report, Revision};
use crate::{run::RunId, store::Store, workflow::proof::Evidence};

impl Store {
    pub(crate) fn not_reproduced(&self, id: RunId) -> rusqlite::Result<bool> {
        Ok(self.bugfix_audit(id)?.is_some_and(|report| {
            report["diagnosis"]["status"] == "cannot_reproduce"
                || (report["solution"].is_null()
                    && report["before"]["outcome"] == "passed"
                    && report["before"]["matched"].is_string())
        }))
    }
}

impl Evidence for Report {
    const KEY: &'static str = "bugfix";
    const STEP: &'static str = "prove";
    const INVALID: ApprovalError = ApprovalError::Unproven;

    fn base(&self) -> &Revision {
        &self.base
    }

    fn verify(
        &self,
        state: &Path,
        policy: &str,
        tested: &Revision,
    ) -> Result<Option<String>, ApprovalError> {
        self.comment(state, policy, tested)
            .map(Some)
            .ok_or(Self::INVALID)
    }
}

impl Report {
    pub(in crate::workflow) fn cached_pair(
        &self,
        input: &Inputs<'_>,
        gate: &Gate,
        tested: &Revision,
    ) -> bool {
        let (Some(test), Some(before), Some(after)) = (&self.test, &self.before, &self.after)
        else {
            return false;
        };
        self.base == *input.expected_base
            && before
                .reusable(input, None, gate, test, GateOutcome::Failed)
                .is_some()
            && after
                .reusable(input, None, gate, tested, GateOutcome::Passed)
                .is_some()
    }

    fn comment(&self, state: &Path, policy: &str, tested: &Revision) -> Option<String> {
        let Diagnosis::Ready { root_cause, .. } = &self.diagnosis else {
            return None;
        };
        let solution = self.solution.as_ref()?;
        self.before.as_ref()?.verify_pair(
            self.after.as_ref()?,
            state,
            policy,
            &self.gate,
            (self.test.as_ref()?, GateOutcome::Failed),
            tested,
        )?;
        Some(format!(
            "Root cause: {root_cause}. Fix: {}. Prevention: {}.",
            solution.fix, solution.prevention
        ))
    }
}
