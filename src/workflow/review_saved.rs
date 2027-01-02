//! A synced report and its event together identify a finished review pass.
//! Only the workflow lease holder reads or changes these private files.
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::ops::Range;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::review_copy::ReviewCopy;
use super::{
    Adapter, Changes, Evidence, GateRecord, RecordedAttempt, ReviewReady, Role, Round, RunId,
    StoreError, WorkflowError, digest, migrations, resume,
};
use crate::context::InstructionSource;
use crate::store::insert_event;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    run: i64,
    attempt: i64,
    label: String,
    revision: String,
    policy: String,
    provider: Value,
    prompt: String,
    output: String,
    opened: Vec<InstructionSource>,
}

#[derive(Deserialize)]
struct Receipt {
    revision: String,
    policy: String,
    sha256: String,
}

pub(super) struct Saved {
    root: PathBuf,
    revision: String,
    provider: Value,
    pending: BTreeMap<String, Record>,
}

pub(super) struct Key {
    pub label: String,
    pub prompt: String,
}

// Only the health note depends on when the comparison of these two revisions
// finished. Keep both the focus and any team text following the note.
pub(super) fn prompt_digest(focus: &str, prompt: &str, health: &Range<usize>) -> String {
    digest(
        [focus, &prompt[..health.start], &prompt[health.end..]]
            .concat()
            .as_bytes(),
    )
}

fn path(root: &Path, id: i64) -> PathBuf {
    root.join(format!("review-pass-{id}.json"))
}

pub(super) fn is_record(name: &str) -> bool {
    name.strip_prefix("review-pass-")
        .and_then(|s| s.strip_suffix(".json"))
        .is_some_and(|s| s.parse::<i64>().is_ok_and(|id| id > 0))
}

pub(crate) fn remove_records(root: &Path) {
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if is_record(&entry.file_name().to_string_lossy()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn pending(db: &Connection, run: RunId) -> rusqlite::Result<Vec<(i64, String, String)>> {
    db.prepare(
        "SELECT a.id, coalesce(label.summary,''), coalesce(receipt.summary,'')
         FROM attempts a JOIN attempt_events e ON a.id=e.attempt_id
         LEFT JOIN event_details receipt ON receipt.event_id=e.id
         LEFT JOIN attempt_events p ON p.attempt_id=a.id AND p.name='review_pass'
         LEFT JOIN event_details label ON label.event_id=p.id
         WHERE a.run_id=?1 AND a.role='review' AND a.status='completed'
         AND e.name='review_pass_stored'
         AND e.id > coalesce((SELECT max(c.id) FROM attempt_events c
             JOIN attempts b ON b.id=c.attempt_id
             WHERE b.run_id=?1 AND c.name='review_passes_closed'),0)
         AND NOT EXISTS (SELECT 1 FROM attempt_events d
             WHERE d.attempt_id=a.id AND d.name='review_pass_discarded')
         ORDER BY e.id",
    )?
    .query_map([run.get()], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?
    .collect()
}

// Commit the boundary with the review, including intermediate rounds. A crash
// before unlinking the reports cannot make them eligible again.
pub(crate) fn close(db: &Connection, run: RunId, attempt: i64) -> rusqlite::Result<()> {
    if !pending(db, run)?.is_empty() {
        db.execute(
            "INSERT INTO attempt_events(attempt_id,name) VALUES (?1,'review_passes_closed')",
            [attempt],
        )?;
    }
    Ok(())
}

fn discard(db: &Connection, root: &Path, id: i64, reason: &str) -> Result<(), StoreError> {
    let tx = db.unchecked_transaction()?;
    // This terminal event must survive even if repeated restarts filled the
    // attempt's ordinary progress event budget.
    tx.execute(
        "INSERT INTO attempt_events(attempt_id,name) VALUES (?1,'review_pass_discarded')",
        [id],
    )?;
    tx.execute(
        "INSERT INTO event_details(event_id,summary) VALUES (?1,?2)",
        (tx.last_insert_rowid(), reason),
    )?;
    tx.commit()?;
    let _ = fs::remove_file(path(root, id));
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .inspect_err(|_| {
            let _ = fs::remove_file(path);
        })
}

impl Saved {
    pub(super) fn load(
        round: &Round<'_>,
        reviewer: &dyn Adapter,
        snapshot: &crate::context::Snapshot,
    ) -> Result<Self, StoreError> {
        let policy = round.input.policy;
        let selection = policy.model(Role::Review);
        let mut saved = Self {
            root: round.input.state_dir.join(round.artifacts),
            revision: snapshot.revision.clone(),
            provider: json!({
                "id": reviewer.provider_id(),
                "account": reviewer.account(),
                "adapter": reviewer.adapter_name(),
                "profile": reviewer.permission_profile(false),
                "model": selection.map(|s| &s.model),
                "effort": selection.and_then(|s| s.effort.as_ref()),
                "agent": snapshot.agent
            }),
            pending: BTreeMap::new(),
        };
        let db = &round.store.connection;
        let run = round.input.run;
        for (id, label, summary) in pending(db, run)? {
            let mut reasons = Vec::new();
            let receipt = serde_json::from_str::<Receipt>(&summary).ok();
            if let Some(meta) = &receipt {
                if meta.revision != snapshot.revision {
                    reasons.push("revision changed");
                }
                if meta.policy != policy.digest {
                    reasons.push("policy changed");
                }
            }
            let record = receipt.and_then(|meta| {
                let bytes =
                    crate::clean::read_evidence(&saved.root, &path(&saved.root, id)).ok()?;
                if digest(&bytes) != meta.sha256 {
                    return None;
                }
                let record: Record = serde_json::from_slice(&bytes).ok()?;
                (record.version == 1
                    && record.attempt == id
                    && record.run == run.get()
                    && record.label == label
                    && !label.is_empty()
                    && record.revision == meta.revision
                    && record.policy == meta.policy)
                    .then_some(record)
            });
            if let Some(record) = record {
                if record.provider != saved.provider {
                    reasons.push("provider changed");
                }
                if reasons.is_empty() {
                    saved.pending.insert(label, record);
                    continue;
                }
            } else if reasons.is_empty() {
                reasons.push("record missing or damaged");
            }
            discard(db, &saved.root, id, &reasons.join(", "))?;
        }
        Ok(saved)
    }

    pub(super) fn store(
        &self,
        round: &Round<'_>,
        key: &Key,
        attempt: &RecordedAttempt,
        opened: &[InstructionSource],
    ) -> Result<(), WorkflowError> {
        let id = attempt.id;
        let policy = &round.input.policy.digest;
        let record = Record {
            version: 1,
            run: round.input.run.get(),
            attempt: id,
            label: key.label.clone(),
            revision: self.revision.clone(),
            policy: policy.clone(),
            provider: self.provider.clone(),
            prompt: key.prompt.clone(),
            output: attempt.output().to_owned(),
            opened: opened.to_vec(),
        };
        let bytes = serde_json::to_vec(&record)?;
        let file = path(&self.root, id);
        if bytes.len() as u64 > crate::clean::EVIDENCE_LIMIT || write(&file, &bytes).is_err() {
            return Ok(());
        }
        let summary =
            json!({"revision":self.revision,"policy":policy,"sha256":digest(&bytes)}).to_string();
        let tx = round
            .store
            .connection
            .unchecked_transaction()
            .map_err(StoreError::from)?;
        let event = insert_event(&tx, id, "review_pass_stored", Some(&summary))
            .map_err(StoreError::from)?;
        tx.commit().map_err(StoreError::from)?;
        if event.is_none() {
            let _ = fs::remove_file(file);
        }
        Ok(())
    }

    pub(super) fn take(
        &mut self,
        round: &Round<'_>,
        key: &Key,
        copy: Option<&ReviewCopy>,
    ) -> Result<Option<(RecordedAttempt, Vec<String>)>, StoreError> {
        let Some(record) = self.pending.remove(&key.label) else {
            return Ok(None);
        };
        let reads: Option<Vec<_>> = record
            .opened
            .iter()
            .map(|source| {
                let name = source.path.to_str()?;
                let current = copy?.opened(name)?;
                (current.path == source.path && current.git_blob == source.git_blob)
                    .then(|| name.to_owned())
            })
            .collect();
        let reason = if record.prompt != key.prompt {
            "prompt changed"
        } else if let Some(reads) = reads {
            return Ok(Some((
                RecordedAttempt::saved_review(record.attempt, record.output),
                reads,
            )));
        } else {
            "record missing or damaged"
        };
        self.reject(round, record.attempt, reason)?;
        Ok(None)
    }

    pub(super) fn reject(
        &self,
        round: &Round<'_>,
        id: i64,
        reason: &str,
    ) -> Result<(), StoreError> {
        discard(&round.store.connection, &self.root, id, reason)
    }

    pub(super) fn finish_groups(&mut self, round: &Round<'_>) -> Result<(), StoreError> {
        for record in std::mem::take(&mut self.pending).into_values() {
            self.reject(round, record.attempt, "file groups changed")?;
        }
        Ok(())
    }
}

impl Round<'_> {
    pub(super) fn reuse_pass(&self, id: i64, prompt: &str) -> Result<(), WorkflowError> {
        self.input.scanner().check("review prompt", prompt)?;
        self.check_owner()?;
        self.input.policy.recheck_skills(Role::Review)?;
        self.store
            .connection
            .execute(
                "INSERT INTO attempt_events(attempt_id,name) VALUES (?1,'review_pass_reused')",
                [id],
            )
            .map_err(StoreError::from)?;
        Ok(())
    }

    pub(super) fn review(
        &self,
        change: (
            &Changes,
            &str,
            Option<migrations::Assessment>,
            crate::health::Job,
        ),
        reviewer: &mut impl Adapter,
        records: &[GateRecord],
        evidence: Vec<Evidence>,
        patch: &str,
        implementation: (&str, Option<&resume::Progress>),
    ) -> Result<(ReviewReady, bool), WorkflowError> {
        let result = self.review_inner(change, reviewer, records, evidence, patch, implementation);
        let root = self.input.state_dir.join(self.artifacts);
        match &result {
            Ok(_) => remove_records(&root),
            Err(error)
                if super::safety::check().is_err()
                    || error.cancelled()
                    || error.unconfirmed_stop()
                    || matches!(
                        error,
                        WorkflowError::Store(_)
                            | WorkflowError::Dit(_)
                            | WorkflowError::ProviderSwitched
                            | WorkflowError::NeedsInput { .. }
                    ) => {}
            Err(_) => {
                let db = &self.store.connection;
                for (id, _, _) in pending(db, self.input.run).map_err(StoreError::from)? {
                    discard(db, &root, id, "review refused its result")?;
                }
            }
        }
        result
    }
}
