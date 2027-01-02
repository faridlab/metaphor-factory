//! Bind the checkpoint and both gate receipts to the reviewed attempt.
use super::{
    ApprovalError, Changes, Gate, GateOutcome, GateRecord, Inputs, Revision, Round, RunId, Store,
    StoreError, WorkflowError, digest, resume::Progress, slots::Slot, write_bytes,
};
use crate::{
    clean, git,
    worktree::{WorktreeError, approve_path},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::path::{Path, PathBuf};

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
        record: &GateRecord,
        artifact: PathBuf,
        matched: Option<String>,
    ) -> Result<Self, WorkflowError> {
        Ok(Self {
            revision: record.revision.clone(),
            outcome: record.outcome,
            matched,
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
        let mut record: GateRecord = serde_json::from_slice(&bytes).ok()?;
        let log = record.diagnostics.as_ref()?.output_artifact.as_ref()?;
        let bytes = clean::read_evidence(state, &file.with_file_name(log)).ok()?;
        if digest(&bytes) != self.log_sha256 {
            return None;
        }
        record.restore_log(String::from_utf8(bytes).ok()?);
        (record.name == gate
            && record.bound_to(policy)
            && record.revision == *revision
            && record.outcome == outcome)
            .then_some(record)
    }

    pub(super) fn verify_pair(
        &self,
        after: &Self,
        state: &Path,
        policy: &str,
        gate: &str,
        (base, expected): (&Revision, GateOutcome),
        tested: &Revision,
    ) -> Option<()> {
        let left = self.read(state, policy, gate, base, expected)?;
        let right = after.read(state, policy, gate, tested, GateOutcome::Passed)?;
        (self.slot == after.slot
            && left.environment == right.environment
            && left.image_digest == right.image_digest
            && left.revision != right.revision)
            .then_some(())
    }

    pub(super) fn reusable(
        &self,
        input: &Inputs<'_>,
        slot: Option<&Slot>,
        gate: &Gate,
        tested: &Revision,
        outcome: GateOutcome,
    ) -> Option<GateRecord> {
        if input.policy.document.selecting()
            || !gate.reusable()
            || self.slot != digest(&serde_json::to_vec(&slot).ok()?)
        {
            return None;
        }
        let record = self.read(
            input.state_dir,
            &input.policy.digest,
            gate.name(),
            tested,
            outcome,
        )?;
        (gate.matches_extension(&record)
            && record.environment == input.environment
            && record.image_digest.as_deref()
                == input.worker.map(crate::isolation::Worker::image_digest))
        .then_some(record)
    }
}

pub(super) trait Evidence: DeserializeOwned + Serialize {
    const KEY: &'static str;
    const STEP: &'static str;
    const INVALID: ApprovalError;

    fn base(&self) -> &Revision;
    fn verify(
        &self,
        state: &Path,
        policy: &str,
        tested: &Revision,
    ) -> Result<Option<String>, ApprovalError>;

    fn save(&self, round: &Round<'_>) -> Result<(), WorkflowError> {
        // Evidence updates must not invalidate other cached gates.
        round.store.connection.execute(
            "UPDATE run_checkpoints SET progress=json_set(progress,?2,json(?3)) WHERE run_id=?1",
            params![round.input.run.get(),format!("$[0].{}", Self::KEY),serde_json::to_string(self)?],
        ).map_err(StoreError::from)?;
        Ok(())
    }
}

fn saved<T: Evidence>(db: &rusqlite::Connection, id: RunId) -> rusqlite::Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT json_extract(progress,?2) FROM run_checkpoints WHERE run_id=?1",
            params![id.get(), format!("$[0].{}", T::KEY)],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

impl Store {
    fn audit_proof<T: Evidence>(&self, id: RunId) -> rusqlite::Result<Option<serde_json::Value>> {
        saved::<T>(&self.connection, id)?
            .map(|text| {
                serde_json::from_str::<T>(&text)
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

    pub(crate) fn bugfix_audit(&self, id: RunId) -> rusqlite::Result<Option<serde_json::Value>> {
        self.audit_proof::<super::bugfix::Report>(id)
    }

    pub(crate) fn refactor_audit(&self, id: RunId) -> rusqlite::Result<Option<serde_json::Value>> {
        self.audit_proof::<super::refactor::Report>(id)
    }

    fn requires_proof<T: Evidence>(&self, run: RunId) -> rusqlite::Result<bool> {
        self.connection.query_row(
            r#"SELECT EXISTS(
            SELECT 1 FROM run_checkpoints c,
            json_each(json_extract(c.inputs,'$."workflow definition"'),'$.steps') s
            WHERE c.run_id=?1 AND json_extract(s.value,'$.kind')=?2)"#,
            params![run.get(), T::STEP],
            |r| r.get(0),
        )
    }

    fn proof_path<T: Evidence>(&self, run: RunId) -> Result<PathBuf, ApprovalError> {
        Ok(self
            .state_dir()?
            .join(format!("artifacts/run-{}/{}.json", run.get(), T::KEY)))
    }

    pub(crate) fn bind_proof(&self, run: RunId, attempt: i64) -> Result<(), ApprovalError> {
        self.seal::<super::bugfix::Report>(run, attempt)?;
        self.seal::<super::refactor::Report>(run, attempt)
    }

    fn seal<T: Evidence>(&self, run: RunId, attempt: i64) -> Result<(), ApprovalError> {
        if self.requires_proof::<T>(run)? {
            let text = saved::<T>(&self.connection, run)?.ok_or(T::INVALID)?;
            write_bytes(&self.proof_path::<T>(run)?, text.as_bytes())
                .map_err(ApprovalError::Worktree)?;
            self.connection.execute(
                "INSERT INTO attempt_events(attempt_id,name) VALUES(?1,?2)",
                params![attempt, format!("{}_proof", T::KEY)],
            )?;
            self.connection.execute(
                "INSERT INTO event_details(event_id,summary) VALUES(?1,?2)",
                params![self.connection.last_insert_rowid(), digest(text.as_bytes())],
            )?;
        }
        Ok(())
    }

    pub(crate) fn approved_proof(
        &self,
        run: RunId,
        attempt: i64,
        tested: &Revision,
        policy: &str,
        verification: crate::approval::Verification<'_>,
    ) -> Result<Option<String>, ApprovalError> {
        self.verify_proof::<super::refactor::Report>(run, attempt, tested, policy, verification)?;
        self.verify_proof::<super::bugfix::Report>(run, attempt, tested, policy, verification)
    }

    fn verify_proof<T: Evidence>(
        &self,
        run: RunId,
        attempt: i64,
        tested: &Revision,
        policy: &str,
        verification: crate::approval::Verification<'_>,
    ) -> Result<Option<String>, ApprovalError> {
        let hash: Option<String> = self
            .connection
            .query_row(
                "SELECT d.summary FROM attempt_events e JOIN event_details d ON d.event_id=e.id
             WHERE e.attempt_id=?1 AND e.name=?2",
                params![attempt, format!("{}_proof", T::KEY)],
                |row| row.get(0),
            )
            .optional()?;
        if hash.is_none() && !self.requires_proof::<T>(run)? {
            return Ok(None);
        }
        let text = saved::<T>(&self.connection, run)?.ok_or(T::INVALID)?;
        let live = matches!(verification, crate::approval::Verification::Live(_));
        if live {
            let receipt = clean::read_evidence(self.state_dir()?, &self.proof_path::<T>(run)?)
                .map_err(|_| T::INVALID)?;
            if receipt != text.as_bytes() {
                return Err(T::INVALID);
            }
        }
        if hash != Some(digest(text.as_bytes())) {
            return Err(T::INVALID);
        }
        let report: T = serde_json::from_str(&text)?;
        let valid: bool = self.connection.query_row(
            r#"SELECT EXISTS(
            SELECT 1 FROM run_checkpoints c JOIN reviews r USING(run_id)
            WHERE c.run_id=?1 AND json_extract(c.inputs,'$."base revision"')=?2
            AND json_extract(c.inputs,'$."policy digest"')=?3
            AND json_extract(c.inputs,'$."environment"')=r.environment)"#,
            params![run.get(), report.base().as_str(), policy],
            |r| r.get(0),
        )?;
        if !valid {
            return Err(T::INVALID);
        }
        if live {
            report.verify(self.state_dir()?, policy, tested)
        } else {
            Ok(None)
        }
    }
}

pub(super) fn valid_paths(paths: &[PathBuf], allowed: &[PathBuf]) -> bool {
    !paths.is_empty()
        && paths
            .iter()
            .all(|p| !p.as_os_str().is_empty() && approve_path(p, allowed).is_ok())
}

pub(super) fn allowed_staging(
    round: &Round<'_>,
    tests: &[PathBuf],
    adding: bool,
) -> Result<Option<PathBuf>, WorkflowError> {
    let root = round.checkout.path();
    let paths = git::text(
        root,
        &[
            "diff",
            "--cached",
            "--no-renames",
            "--name-status",
            "-z",
            "--",
        ],
    )
    .map_err(WorktreeError::from)?;
    let mut refused = Vec::new();
    let mut fields = paths.split_terminator('\0');
    while let Some(status) = fields.next() {
        let path = Path::new(fields.next().ok_or(WorkflowError::Policy)?);
        if adding {
            if status != "A" || !root.join(path).symlink_metadata()?.is_file() {
                return Ok(Some(path.to_owned()));
            }
        } else if tests.iter().any(|test| path.starts_with(test)) {
            refused.push(path.to_owned());
        }
    }
    Ok(super::repair::preferred(round, refused.iter())?)
}

pub(super) fn valid_tests(
    round: &Round<'_>,
    step: &Progress,
    test: &Revision,
    expected: &[PathBuf],
    paths: &[PathBuf],
) -> Result<bool, WorkflowError> {
    let root = round.checkout.path();
    let base = round.checkout.base();
    let parents = git::text(root, &["show", "-s", "--format=%P", test.as_str()])
        .map_err(WorktreeError::from)?;
    let files = Changes::between(root, base, test.clone())?.files;
    let other = git::output(
        root,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--diff-filter=a",
            base.as_str(),
            test.as_str(),
            "--",
        ],
    )
    .map_err(WorktreeError::from)?;
    Ok(parents.trim() == base.as_str()
        && other.is_empty()
        && !files.is_empty()
        && files == expected
        && files.iter().all(|file| {
            !step.protected.contains(file)
                && approve_path(file, paths).is_ok()
                && root
                    .join(file)
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
        }))
}

pub(super) fn production_change(
    root: &Path,
    base: &Revision,
    tested: &Revision,
    paths: &[PathBuf],
    inspect: impl FnMut(&str, &str, &str, &str),
    protect_additions: bool,
) -> Result<bool, WorkflowError> {
    git::output(
        root,
        &[
            "merge-base",
            "--is-ancestor",
            base.as_str(),
            tested.as_str(),
        ],
    )
    .map_err(WorktreeError::from)?;
    let checks = crate::check_changes::assess_changes(root, base, tested, inspect)
        .map_err(ApprovalError::from)?;
    Ok(!checks.touched.is_empty()
        && checks.protected_paths().next().is_none()
        && !checks.touched.iter().any(|file| {
            (protect_additions && crate::check_changes::check_path(file))
                || paths.iter().any(|p| file.starts_with(p))
        }))
}

impl Round<'_> {
    pub(super) fn before_gate(
        &self,
        current: &Revision,
        base: &Revision,
        gate: &Gate,
        artifact: &Path,
    ) -> Result<GateRecord, WorkflowError> {
        self.check_owner()?;
        super::verify_revision(self.checkout.path(), current)?;
        self.checkout.restore(base)?;
        let result = self.run_gate(gate, base, artifact, None);
        crate::safety::check()?;
        self.checkout.restore(current)?;
        result
    }
}

impl Progress {
    pub(super) fn review_input(&self) -> Result<(&str, Option<&Self>), WorkflowError> {
        let implementation = self
            .implementation
            .as_ref()
            .ok_or(WorkflowError::ReviewMismatch)?;
        Ok((&implementation.claims, Some(self)))
    }
}

impl Round<'_> {
    pub(super) fn prepare_proof(
        &self,
        operations: &mut &[super::definition::Operation],
        step: &mut Progress,
        project: &mut super::context::Context,
        implementation: &mut impl super::Adapter,
    ) -> Result<(), WorkflowError> {
        if let Some((first, rest)) = operations.split_first() {
            match first.kind {
                super::Kind::Describe => {
                    self.describe(step, project, implementation, &first.gates)?;
                    *project = self.refactor_context(project)?;
                }
                super::Kind::Reproduce => self.reproduce(step, project, implementation)?,
                _ => return Ok(()),
            }
            *operations = rest;
        }
        Ok(())
    }
}
