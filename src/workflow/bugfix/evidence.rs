//! Keep the reviewed pair with the checkpoint, and seal it to the review attempt.
use super::{
    ApprovalError, Diagnosis, Gate, GateOutcome, GateRecord, Path, PathBuf, Report, Revision,
    Round, Settings, WorkflowError, digest,
};
use crate::{
    clean,
    run::RunId,
    store::Store,
    workflow::{Inputs, slots::Slot},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(super) struct Proof {
    revision: Revision,
    outcome: GateOutcome,
    pub(super) matched: Option<String>,
    artifact: PathBuf,
    receipt_sha256: String,
    log_sha256: String,
    slot: String,
}

impl Proof {
    pub(super) fn new(
        round: &Round<'_>,
        settings: &Settings,
        record: &GateRecord,
        artifact: PathBuf,
        files: &[PathBuf],
    ) -> Result<Self, WorkflowError> {
        Ok(Self {
            revision: record.revision.clone(),
            outcome: record.outcome,
            matched: settings.runner.recognize(record, files),
            artifact,
            receipt_sha256: digest(&serde_json::to_vec_pretty(record)?),
            log_sha256: digest(record.redacted_log().as_bytes()),
            slot: digest(&serde_json::to_vec(&round.slot)?),
        })
    }

    fn read(
        &self,
        state: &Path,
        policy: &str,
        gate: &str,
        revision: &Revision,
        outcome: GateOutcome,
    ) -> Option<GateRecord> {
        if self.matched.is_none() || self.revision != *revision || self.outcome != outcome {
            return None;
        }
        let file = state.join(&self.artifact);
        let bytes = clean::read_evidence(state, &file).ok()?;
        if digest(&bytes) != self.receipt_sha256 {
            return None;
        }
        let record: GateRecord = serde_json::from_slice(&bytes).ok()?;
        let log = record.diagnostics.as_ref()?.output_artifact.as_ref()?;
        let bytes = clean::read_evidence(state, &file.with_file_name(log)).ok()?;
        (record.name == gate
            && record.bound_to(policy)
            && record.revision == *revision
            && record.outcome == outcome
            && digest(&bytes) == self.log_sha256)
            .then_some(record)
    }

    pub(super) fn reusable(
        &self,
        input: &Inputs<'_>,
        slot: Option<&Slot>,
        gate: &Gate,
        tested: &Revision,
        outcome: GateOutcome,
    ) -> Option<GateRecord> {
        if !gate.reusable() || self.slot != digest(&serde_json::to_vec(&slot).ok()?) {
            return None;
        }
        let record = self.read(
            input.state_dir,
            &input.policy.digest,
            gate.name(),
            tested,
            outcome,
        )?;
        (record.environment == input.environment
            && record.image_digest.as_deref()
                == input.worker.map(crate::isolation::Worker::image_digest))
        .then_some(record)
    }
}

fn saved(db: &rusqlite::Connection, id: RunId) -> rusqlite::Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT json_extract(progress,'$[0].bugfix') FROM run_checkpoints WHERE run_id=?1",
            [id.get()],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

impl Store {
    pub(crate) fn bugfix_audit(&self, id: RunId) -> rusqlite::Result<Option<serde_json::Value>> {
        saved(&self.connection, id)?
            .map(|text| {
                serde_json::from_str::<Report>(&text)
                    .and_then(serde_json::to_value)
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })
            })
            .transpose()
    }

    pub(crate) fn not_reproduced(&self, id: RunId) -> rusqlite::Result<bool> {
        Ok(self.bugfix_audit(id)?.is_some_and(|report| {
            report["diagnosis"]["status"] == "cannot_reproduce"
                || (report["solution"].is_null()
                    && report["before"]["outcome"] == "passed"
                    && report["before"]["matched"].is_string())
        }))
    }

    fn requires_proof(&self, run: RunId) -> rusqlite::Result<bool> {
        self.connection.query_row(
            r#"SELECT EXISTS(
            SELECT 1 FROM run_checkpoints c,
            json_each(json_extract(c.inputs,'$."workflow definition"'),'$.steps') s
            WHERE c.run_id=?1 AND json_extract(s.value,'$.kind')='prove')"#,
            [run.get()],
            |r| r.get(0),
        )
    }

    fn proof_path(&self, run: RunId) -> Result<PathBuf, ApprovalError> {
        Ok(self
            .state_dir()?
            .join(format!("artifacts/run-{}/bugfix.json", run.get())))
    }

    pub(crate) fn bind_proof(&self, run: RunId, attempt: i64) -> Result<(), ApprovalError> {
        if self.requires_proof(run)? {
            let text = saved(&self.connection, run)?.ok_or(ApprovalError::Unproven)?;
            crate::workflow::write_bytes(&self.proof_path(run)?, text.as_bytes())
                .map_err(ApprovalError::Worktree)?;
            self.connection.execute(
                "INSERT INTO attempt_events(attempt_id,name) VALUES(?1,'bugfix_proof')",
                [attempt],
            )?;
            self.connection.execute(
                "INSERT INTO event_details(event_id,summary) VALUES(?1,?2)",
                params![self.connection.last_insert_rowid(), digest(text.as_bytes())],
            )?;
        }
        Ok(())
    }

    pub(crate) fn approved_bugfix(
        &self,
        run: RunId,
        attempt: i64,
        tested: &Revision,
        policy: &str,
    ) -> Result<Option<String>, ApprovalError> {
        let hash: Option<String> = self
            .connection
            .query_row(
                "SELECT d.summary FROM attempt_events e JOIN event_details d ON d.event_id=e.id
             WHERE e.attempt_id=?1 AND e.name='bugfix_proof'",
                [attempt],
                |row| row.get(0),
            )
            .optional()?;
        if hash.is_none() && !self.requires_proof(run)? {
            return Ok(None);
        }
        let text = saved(&self.connection, run)?.ok_or(ApprovalError::Unproven)?;
        let receipt = clean::read_evidence(self.state_dir()?, &self.proof_path(run)?)
            .map_err(|_| ApprovalError::Unproven)?;
        if receipt != text.as_bytes() || hash != Some(digest(text.as_bytes())) {
            return Err(ApprovalError::Unproven);
        }
        let report: Report = serde_json::from_str(&text)?;
        let valid: bool = self.connection.query_row(
            r#"SELECT EXISTS(
            SELECT 1 FROM run_checkpoints c JOIN reviews r USING(run_id)
            WHERE c.run_id=?1 AND json_extract(c.inputs,'$."base revision"')=?2
            AND json_extract(c.inputs,'$."policy digest"')=?3
            AND json_extract(c.inputs,'$."environment"')=r.environment)"#,
            params![run.get(), report.base.as_str(), policy],
            |r| r.get(0),
        )?;
        if !valid {
            return Err(ApprovalError::Unproven);
        }
        report
            .comment(self.state_dir()?, policy, tested)
            .map(Some)
            .ok_or(ApprovalError::Unproven)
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
        let before = self.before.as_ref()?.read(
            state,
            policy,
            &self.gate,
            self.test.as_ref()?,
            GateOutcome::Failed,
        )?;
        let after =
            self.after
                .as_ref()?
                .read(state, policy, &self.gate, tested, GateOutcome::Passed)?;
        if self.before.as_ref()?.slot != self.after.as_ref()?.slot
            || before.environment != after.environment
            || before.image_digest != after.image_digest
            || before.revision == after.revision
        {
            return None;
        }
        Some(format!(
            "Root cause: {root_cause}. Fix: {}. Prevention: {}.",
            solution.fix, solution.prevention
        ))
    }
}
