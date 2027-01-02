//! Reuse native baseline evidence only across a live provider switch.
//! Dispatch has already checked the policy, base and environment values.
use std::path::Path;

use super::{
    Gate, GateOutcome, GateRecord, Revision, Round, StoreError, Worker, WorkflowError, digest,
    slots::Slot, steps::Step,
};
use crate::{
    clean,
    gates::{Baseline, GateFailure, Operation},
    isolation::GateLimits,
};

#[cfg(test)]
mod tests;

fn fingerprint(slot: &str, record: &GateRecord) -> Result<String, serde_json::Error> {
    let receipt = digest(&serde_json::to_vec_pretty(record)?);
    let log = digest(record.redacted_log().as_bytes());
    Ok(format!("{slot}:{receipt}:{log}"))
}

fn read(state: &Path, relative: &Path, slot: &str, saved: &str) -> Option<GateRecord> {
    let (previous, hashes) = saved.split_once(':')?;
    let (receipt, output) = hashes.split_once(':')?;
    if previous != slot {
        return None;
    }
    let file = state.join(relative);
    let bytes = clean::read_evidence(state, &file).ok()?;
    if digest(&bytes) != receipt {
        return None;
    }
    let mut record: GateRecord = serde_json::from_slice(&bytes).ok()?;
    let log = record.diagnostics.as_ref()?.output_artifact.as_ref()?;
    if log.file_name()? != log.as_os_str() {
        return None;
    }
    let bytes = clean::read_evidence(state, &file.with_file_name(log)).ok()?;
    if digest(&bytes) != output {
        return None;
    }
    record.restore_log(String::from_utf8(bytes).ok()?);
    record.reused_from = Some(relative.to_owned());
    Some(record)
}

struct Expected<'a> {
    base: &'a Revision,
    environment: &'a str,
    policy: &'a str,
    image: Option<&'a str>,
    limits: Option<GateLimits>,
    root: &'a Path,
    slot: Option<&'a Slot>,
}

impl Expected<'_> {
    fn accepts(&self, gate: &Gate, record: &GateRecord) -> bool {
        let reason = record.diagnostics.as_ref().and_then(|d| d.failure_reason);
        let usable = match (record.outcome, record.exit_code, reason) {
            (GateOutcome::Passed, Some(0), None) => true,
            (GateOutcome::Failed, Some(code), Some(GateFailure::ExitNonzero)) => {
                gate.baseline == Some(Baseline::Observe)
                    && code > 0
                    && (code != 125 || self.image.is_none())
            }
            _ => false,
        };
        usable
            && matches!(gate.operation, Operation::Native { .. })
            && record.name == gate.name()
            && record.revision == *self.base
            && record.environment == self.environment
            && record.bound_to(self.policy)
            && record.image_digest.as_deref() == self.image
            && record.limits == self.limits
            && gate.matches_environment(self.root, self.slot, record)
    }
}

impl Round<'_> {
    fn archived_baseline(
        &self,
        gate: &Gate,
        archive: &Path,
        artifact: &Path,
        slot: &str,
        key: &str,
    ) -> Option<GateRecord> {
        let input = self.input;
        let saved: String = self
            .store
            .connection
            .query_row(
                "SELECT json_extract(receipts,?2) FROM run_checkpoints WHERE run_id=?1",
                (input.run.get(), key),
                |row| row.get(0),
            )
            .ok()?;
        let path = archive
            .join("artifacts")
            .join(artifact.strip_prefix(self.artifacts).ok()?);
        let record = read(input.state_dir, &path, slot, &saved)?;
        let expected = Expected {
            base: self.checkout.base(),
            environment: input.environment,
            policy: &input.policy.digest,
            image: input.worker.map(Worker::image_digest),
            limits: input.worker.map(Worker::limits),
            root: self.checkout.path(),
            slot: self.slot,
        };
        expected.accepts(gate, &record).then_some(record)
    }

    pub(super) fn baseline_gate(
        &self,
        gate: &Gate,
        index: usize,
        artifact: &Path,
        prior: Option<&Path>,
    ) -> Result<GateRecord, WorkflowError> {
        let base = self.checkout.base();
        if !self.input.policy.has_fallback() || !matches!(gate.operation, Operation::Native { .. })
        {
            return self.run_gate(gate, base, artifact, None);
        }
        let key = format!("$.b{index}");
        let slot = digest(&serde_json::to_vec(&self.slot)?);
        let record = if let Some(record) =
            prior.and_then(|dir| self.archived_baseline(gate, dir, artifact, &slot, &key))
        {
            let step = Step::new(self.store, self.input.run, base, base);
            self.finish_gate(step, gate, artifact, None, Ok(record))?
        } else {
            self.run_gate(gate, base, artifact, None)?
        };
        // No attempt exists yet. Saving round progress clears these keys.
        self.store
            .connection
            .execute(
                "UPDATE run_checkpoints SET receipts=json_set(receipts,?2,?3) WHERE run_id=?1",
                (self.input.run.get(), key, fingerprint(&slot, &record)?),
            )
            .map_err(StoreError::from)?;
        Ok(record)
    }
}
