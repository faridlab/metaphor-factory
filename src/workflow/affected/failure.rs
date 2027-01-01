use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::params;

use crate::{
    gates::{GateRecord, verify_revision},
    handoff::{GateOutcome, Revision},
    safety,
    store::StoreError,
    workflow::{Candidate, Changes, Round, WorkflowError},
};

// Recognize individual libtest and pytest result lines, never arbitrary panic text.
pub(in crate::workflow) fn failures(record: &GateRecord) -> BTreeSet<String> {
    if let Some(hidden) = &record.hidden {
        return hidden
            .scenarios
            .iter()
            .filter(|s| !s.passed)
            .map(|s| format!("{} v{}", s.criterion, s.version))
            .collect();
    }
    if record
        .diagnostics
        .as_ref()
        .is_none_or(|d| d.output_truncated)
    {
        return BTreeSet::new();
    }
    record
        .redacted_log()
        .lines()
        .filter_map(|line| {
            line.strip_prefix("test ")
                .and_then(|s| s.strip_suffix(" ... FAILED"))
                .or_else(|| {
                    line.strip_prefix("FAILED ")
                        .and_then(|s| s.split_whitespace().next())
                })
        })
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 256
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_:./-[]".contains(c))
        })
        .map(str::to_owned)
        .collect()
}

impl Round<'_> {
    // A crash after a failure must not turn resume into an unbounded retry.
    pub(super) fn check_prior_failure(&self, tested: &Revision) -> Result<(), WorkflowError> {
        let failed: bool = self
            .store
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM gate_decisions
             WHERE run_id=?1 AND revision=?2 AND outcome='failed')",
                (self.input.run.get(), tested.as_str()),
                |row| row.get(0),
            )
            .map_err(StoreError::from)?;
        if failed {
            return Err(WorkflowError::GateHeld(
                "a failed gate was recorded before interruption".into(),
            ));
        }
        Ok(())
    }

    pub(in crate::workflow) fn diagnose(
        &self,
        failure: &GateRecord,
        candidate: &Candidate,
        repairs: u8,
    ) -> Result<(), WorkflowError> {
        let policy = &self.input.policy.document;
        if !policy.selecting() || (!policy.repeat_failed && repairs == 0) {
            return Ok(());
        }
        let index = policy
            .gates
            .iter()
            .position(|gate| gate.name() == failure.name)
            .unwrap_or(candidate.records.len());
        let file = candidate.directory.join(format!("gate-{index}.json"));
        let names = failures(failure);
        if policy.repeat_failed {
            let path = candidate.directory.join(format!("repeat-{index}.json"));
            let repeated = self.recheck(failure, &candidate.changes, &failure.revision, &path)?;
            let second = failures(&repeated);
            if repeated.outcome != GateOutcome::Failed
                || repeated.exit_code != failure.exit_code
                || names != second
            {
                let mut identities: Vec<_> = names
                    .symmetric_difference(&second)
                    .map(String::as_str)
                    .collect();
                if identities.is_empty() {
                    identities.push("<gate>");
                }
                let tests = serde_json::to_string(&identities)?;
                return self.conclusion(
                    &file,
                    failure,
                    "unreliable results on repeat",
                    Some(&tests),
                    true,
                );
            }
        }
        if repairs == 0 {
            return Ok(());
        }
        let path = candidate.directory.join(format!("base-{index}.json"));
        let base = self.recheck(failure, &candidate.changes, self.checkout.base(), &path)?;
        let prior = failures(&base);
        let (reason, hold) = match base.outcome {
            GateOutcome::Passed => ("base passed", false),
            GateOutcome::Failed if names.is_empty() || prior.is_empty() => {
                ("existing failure on base (pass/fail only)", true)
            }
            GateOutcome::Failed if names.is_disjoint(&prior) => {
                ("different failed tests on base", false)
            }
            GateOutcome::Failed => ("existing failure on base (matching failed tests)", true),
            GateOutcome::Unavailable | GateOutcome::Skipped => ("base check unavailable", true),
        };
        self.conclusion(&file, failure, reason, None, hold)
    }

    fn recheck(
        &self,
        failure: &GateRecord,
        changes: &Changes,
        revision: &Revision,
        path: &Path,
    ) -> Result<GateRecord, WorkflowError> {
        let policy = &self.input.policy.document;
        if let Some(gate) = policy.gates.iter().find(|gate| gate.name() == failure.name) {
            if self.input.worker.is_none() {
                return self.check_copy(gate, &changes.tested, revision, path);
            }
            return self.before_gate(&changes.tested, revision, gate, path);
        }
        self.check_owner()?;
        verify_revision(self.checkout.path(), &changes.tested)?;
        self.checkout.restore(revision)?;
        let result = (|| {
            let artifact = self.input.state_dir.join(path);
            if failure.hidden.is_some()
                && let Some(suite) = &self.input.policy.hidden
            {
                return suite.verify(self, revision, &artifact);
            }
            if failure.browser.is_some()
                && let Some(browser) = &policy.browser
            {
                // Keep both galleries intact.
                let directory = artifact.with_extension("");
                std::fs::create_dir_all(&directory)?;
                let view = Changes {
                    base: changes.base.clone(),
                    tested: revision.clone(),
                    files: changes.files.clone(),
                };
                return browser
                    .verify(self, &view, &directory.join("gate-0.json"))?
                    .ok_or(WorkflowError::BrowserPolicy);
            }
            Err(WorkflowError::Policy)
        })();
        safety::check()?;
        self.checkout.restore(&changes.tested)?;
        result
    }

    fn conclusion(
        &self,
        path: &Path,
        failure: &GateRecord,
        reason: &str,
        tests: Option<&str>,
        hold: bool,
    ) -> Result<(), WorkflowError> {
        let run = self.input.run;
        self.store.connection.execute(
            "INSERT INTO gate_decisions(run_id,artifact,revision,gate,outcome,receipt_sha256,reason,tests,held)
             VALUES (?1,?2,?3,?4,'failed',?5,?6,?7,?8)
             ON CONFLICT(run_id,artifact) DO UPDATE SET reason=excluded.reason,tests=excluded.tests,held=excluded.held",
            params![
                run.get(), path.to_string_lossy().as_ref(), failure.revision.as_str(), failure.name,
                crate::workflow::digest(&serde_json::to_vec_pretty(failure)?), reason, tests, hold,
            ],
        ).map_err(StoreError::from)?;
        if hold {
            self.store.record_wait(run, Some("exception"))?;
            return Err(WorkflowError::GateHeld(format!(
                "{} ({reason})",
                failure.name
            )));
        }
        Ok(())
    }
}

impl crate::store::Store {
    pub(crate) fn gate_decision_pending(&self, run: crate::run::RunId) -> Result<bool, StoreError> {
        if crate::store::schema_version(&self.connection)? < crate::store::SELECTION_VERSION {
            return Ok(false);
        }
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM gate_decisions WHERE run_id=?1 AND held=1)",
            [run.get()],
            |row| row.get(0),
        )?)
    }
}
