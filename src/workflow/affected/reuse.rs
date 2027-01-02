use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};

use super::{Selection, global, selectable};
use crate::{
    clean,
    gates::{Gate, GateRecord, Skipped, verify_revision},
    handoff::{GateOutcome, Revision},
    store::StoreError,
    workflow::{Round, WorkflowError, digest, repair},
};

impl Selection {
    pub(in crate::workflow) fn lookup(
        &self,
        round: &Round<'_>,
        gate: &Gate,
        tested: &Revision,
        artifact: &Path,
    ) -> Result<(Option<GateRecord>, Option<String>), WorkflowError> {
        if self.files.is_empty() || !selectable(gate) {
            return Ok((None, None));
        }
        let input = round.input;
        input.scanner().check("gate name", gate.name())?;
        input
            .scanner()
            .check("gate environment", input.environment)?;
        let mut record = GateRecord::built_in(
            gate.name(),
            tested,
            input.environment,
            0,
            0,
            None,
            String::new(),
        );
        // No current command, exit status or timing is implied by a reference.
        record.diagnostics = None;
        record.image_digest = input.worker.map(|worker| worker.image_digest().to_owned());
        record.limits = input.worker.map(crate::isolation::Worker::limits);
        let mut key = None;
        if self.required.contains(gate.name()) {
            if gate.reuse.is_empty() {
                return Ok((None, None));
            }
            key = self.cache_key(round, gate)?;
            verify_revision(round.checkout.path(), tested)?;
            let Some(hash) = &key else {
                return Ok((None, None));
            };
            let Some(previous) = round.previous_pass(gate, hash)? else {
                return Ok((None, key));
            };
            record.reused_from = Some(previous);
        } else {
            record.outcome = GateOutcome::Skipped;
            record.skipped = Some(Skipped {
                reason: "No changed file or direct user matches the declared inputs".into(),
                files: self.files.clone(),
            });
        }
        verify_revision(round.checkout.path(), tested)?;
        let step = crate::workflow::steps::Step::new(
            round.store,
            input.run,
            round.checkout.base(),
            tested,
        );
        let saved = round.finish_gate(step, gate, artifact, None, Ok(record))?;
        Ok((Some(saved), key))
    }

    fn cache_key(&self, round: &Round<'_>, gate: &Gate) -> Result<Option<String>, WorkflowError> {
        let input = round.input;
        let policy = &input.policy.document;
        let root = round.checkout.path();
        let mut paths = gate.inputs.clone();
        if let Some(names) = policy.gate_dependencies.get(gate.name()) {
            for dependency in policy
                .gates
                .iter()
                .filter(|g| names.iter().any(|n| n == g.name()))
            {
                if dependency.inputs.is_empty() {
                    return Ok(None);
                }
                paths.extend_from_slice(&dependency.inputs);
            }
        }
        paths.extend_from_slice(&self.files);
        paths.extend(repair::definitions(input.policy, root));
        let Some(tree) = self
            .tree
            .as_deref()
            .and_then(|entries| tree_identity(entries, &paths))
        else {
            return Ok(None);
        };
        let mut tools = Vec::new();
        for tool in &gate.reuse {
            let Some(output) = tool.output(round, Vec::new())? else {
                return Ok(None);
            };
            tools.push(digest(&output));
        }
        Ok(Some(digest(&serde_json::to_vec(&(
            input.source.canonicalize()?,
            &input.policy.digest,
            gate,
            input.environment,
            gate.environment_variables()
                .fingerprint(gate.allow_sensitive()),
            round.slot,
            input.worker.map(crate::isolation::Worker::image_digest),
            input.worker.map(crate::isolation::Worker::limits),
            tools,
            tree,
        ))?)))
    }
}

// Include modes and paths, not just blob IDs. Never follow a link out of a declared tree.
fn tree_identity(tree: &str, paths: &[PathBuf]) -> Option<String> {
    let mut entries = Vec::new();
    for entry in tree.split_terminator('\0') {
        let (meta, file) = entry.split_once('\t')?;
        let path = Path::new(file);
        if global(path) || paths.iter().any(|input| path.starts_with(input)) {
            if !matches!(meta.split_whitespace().next(), Some("100644" | "100755")) {
                return None;
            }
            entries.push(entry);
        }
    }
    Some(digest(&serde_json::to_vec(&entries).ok()?))
}

impl Round<'_> {
    fn previous_pass(&self, gate: &Gate, key: &str) -> Result<Option<PathBuf>, WorkflowError> {
        let prior: Option<(String, String, String)> = self
            .store
            .connection
            .query_row(
                "SELECT artifact,receipt_sha256,outcome FROM gate_decisions
             WHERE cache_key=?1 AND run_id<>?2 AND NOT EXISTS (
                SELECT 1 FROM gate_decisions newer WHERE newer.gate=gate_decisions.gate
                AND newer.rowid>gate_decisions.rowid AND newer.outcome='failed')
             ORDER BY rowid DESC LIMIT 1",
                (key, self.input.run.get()),
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(StoreError::from)?;
        let Some((file, hash, outcome)) = prior else {
            return Ok(None);
        };
        let root = self.input.state_dir;
        if outcome == "passed"
            && let Ok(bytes) = clean::read_evidence(root, &root.join(&file))
            && digest(&bytes) == hash
            && let Ok(record) = serde_json::from_slice::<GateRecord>(&bytes)
            && record.name == gate.name()
            && record.outcome == GateOutcome::Passed
            && record.exit_code == Some(0)
            && record.bound_to(&self.input.policy.digest)
            && record.environment == self.input.environment
            && record.image_digest.as_deref()
                == self
                    .input
                    .worker
                    .map(crate::isolation::Worker::image_digest)
            && record.reused_from.is_none()
        {
            return Ok(Some(PathBuf::from(file)));
        }
        Ok(None)
    }

    pub(in crate::workflow) fn save_decision(
        &self,
        artifact: &Path,
        record: &GateRecord,
        key: Option<&str>,
    ) -> Result<(), WorkflowError> {
        if !self.input.policy.document.selecting() {
            return Ok(());
        }
        let reason = record
            .skipped
            .as_ref()
            .map(|s| s.reason.clone())
            .or_else(|| {
                record
                    .reused_from
                    .as_ref()
                    .map(|p| format!("Reused {}", p.display()))
            });
        let cache = key.filter(|_| record.reused_from.is_none());
        self.store
            .connection
            .execute(
                "INSERT OR REPLACE INTO gate_decisions
             (run_id,artifact,revision,gate,outcome,reason,cache_key,receipt_sha256)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    self.input.run.get(),
                    artifact.to_string_lossy().as_ref(),
                    record.revision.as_str(),
                    record.name,
                    repair::outcome_name(record.outcome),
                    reason,
                    cache,
                    digest(&serde_json::to_vec_pretty(record)?)
                ],
            )
            .map_err(StoreError::from)?;
        Ok(())
    }
}
