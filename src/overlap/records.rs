use std::path::PathBuf;

use anyhow::ensure;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;

use super::{Project, label};
use crate::{
    queue::QueueHold,
    run::RunId,
    store::{OVERLAP_VERSION, Store, schema_version},
};

pub(super) struct Peer {
    pub id: RunId,
    pub project: Option<Project>,
    pub revision: Option<String>,
    pub worktree: Option<PathBuf>,
    pub approved: bool,
    pub issue: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Override {
    operator: String,
    reason: String,
    recorded_at: String,
}

impl Store {
    pub(super) fn peers(&self, limit: u32) -> anyhow::Result<Vec<Peer>> {
        let mut query = self.connection.prepare(
            "SELECT r.id,
              CASE WHEN json_valid(q.request) THEN json_extract(q.request,'$.spec.target.workspace') ELSE x.workspace END,
              CASE WHEN json_valid(q.request) THEN json_extract(q.request,'$.spec.target.project') ELSE x.project END,
              v.revision,v.worktree,a.run_id IS NOT NULL,c.issue_id
            FROM runs r LEFT JOIN queue_entries q ON q.run_id=r.id
            LEFT JOIN run_controls x ON x.run_id=r.id
            LEFT JOIN run_coordination c ON c.run_id=r.id
            LEFT JOIN reviews v ON v.run_id=r.id AND r.status IN ('registered','awaiting_approval','changes_required','approved')
              AND v.attempt_id=(SELECT MAX(id) FROM attempts WHERE run_id=r.id)
            LEFT JOIN approvals a ON a.run_id=r.id AND a.attempt_id=v.attempt_id
              AND a.revision=v.revision AND a.policy=v.policy
            WHERE v.run_id IS NOT NULL OR r.status IN ('implementing','checking','reviewing')
            ORDER BY a.run_id IS NOT NULL, r.id DESC LIMIT ?1")?;
        let mut rows = query.query([limit])?;
        let mut peers = Vec::new();
        while let Some(row) = rows.next()? {
            let id = RunId::new(row.get(0)?)?;
            match self.ensure_current(id) {
                Err(crate::store::StoreError::Superseded(_)) => continue,
                result => result?,
            }
            peers.push(Peer {
                id,
                project: row.get::<_, Option<String>>(1)?.zip(row.get(2)?),
                revision: row.get(3)?,
                worktree: row.get::<_, Option<String>>(4)?.map(PathBuf::from),
                approved: row.get(5)?,
                issue: row.get(6)?,
            });
        }
        Ok(peers)
    }

    pub(super) fn save_estimate(
        &self,
        run: RunId,
        report: &Value,
        hold: bool,
    ) -> anyhow::Result<()> {
        let tx = self.connection.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO overlap_estimates VALUES(?1,?2)
            ON CONFLICT(run_id) DO UPDATE SET report=excluded.report WHERE report!=excluded.report",
            params![run.get(), report.to_string()],
        )?;
        if hold {
            self.hold_queued(run, QueueHold::Overlap)?;
        } else {
            tx.execute(
                "UPDATE queue_entries SET hold_reason=NULL WHERE run_id=?1 AND hold_reason='overlap'",
                [run.get()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Last worker estimates for pending and open work, or one run's history.
    ///
    /// # Errors
    /// Returns an error if stored estimates cannot be read.
    pub fn overlap_estimates(&self, run: Option<RunId>) -> anyhow::Result<Vec<Value>> {
        if schema_version(&self.connection)? < OVERLAP_VERSION {
            return Ok(Vec::new());
        }
        let mut query = self.connection.prepare(
            "SELECT r.id,e.report FROM overlap_estimates e JOIN runs r ON r.id=e.run_id
             WHERE r.id=?1 OR (?1 IS NULL AND r.status IN
               ('registered','implementing','checking','reviewing','awaiting_approval','changes_required')
               AND NOT EXISTS(SELECT 1 FROM approvals a JOIN reviews v ON v.attempt_id=a.attempt_id WHERE v.run_id=r.id))
             ORDER BY r.id")?;
        let mut rows = query.query([run.map(RunId::get)])?;
        let mut reports = Vec::new();
        while let Some(row) = rows.next()? {
            let id = RunId::new(row.get(0)?)?;
            if run.is_none() {
                match self.ensure_current(id) {
                    Err(crate::store::StoreError::Superseded(_)) => continue,
                    result => result?,
                }
            }
            reports.push(serde_json::from_str(&row.get::<_, String>(1)?)?);
        }
        Ok(reports)
    }

    /// Bind the owner's exception to the displayed pair and the exact reviewed diff.
    ///
    /// # Errors
    /// Rejects stale, unrelated or already dispatched pairs and missing explanations.
    pub fn override_overlap(
        &self,
        run: RunId,
        other: RunId,
        revision: &str,
        operator: &str,
        reason: &str,
    ) -> anyhow::Result<()> {
        for value in [operator, reason] {
            ensure!(
                !value.trim().is_empty() && value == label(value),
                "supply a short operator and reason without secrets or control characters"
            );
        }
        let tx =
            rusqlite::Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        self.ensure_current(run)?;
        self.ensure_current(other)?;
        let recorded = tx.execute(
            "INSERT INTO overlap_overrides(run_id,other_run,base,revision,operator,reason)
            SELECT q.run_id,v.run_id,json_extract(pair.value,'$.base'),v.revision,?4,?5
            FROM queue_entries q JOIN overlap_estimates e ON e.run_id=q.run_id
            JOIN json_each(e.report,'$.comparisons') pair
            JOIN reviews v ON v.run_id=json_extract(pair.value,'$.other_run')
            JOIN runs r ON r.id=v.run_id
            WHERE q.run_id=?1 AND q.dispatched=0 AND v.run_id=?2 AND v.revision=?3
              AND r.status IN ('registered','awaiting_approval','changes_required','approved')
              AND v.attempt_id=(SELECT MAX(id) FROM attempts WHERE run_id=v.run_id)
              AND json_extract(pair.value,'$.revision')=v.revision
              AND json_extract(pair.value,'$.base') IS NOT NULL
              AND json_extract(pair.value,'$.estimate') IN ('same_area','same_contract')",
            params![run.get(), other.get(), revision, operator, reason],
        )?;
        ensure!(
            recorded == 1,
            "expected a pending run and a matching reviewed overlap estimate"
        );
        crate::history::append(
            &tx,
            &crate::history::Entry::run("overlap-exception", run)
                .revision(revision)
                .details(serde_json::json!({"operator":operator,"other":other,"reason":reason})),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn exception(
        &self,
        run: RunId,
        other: RunId,
        base: &str,
        revision: &str,
    ) -> rusqlite::Result<Option<Override>> {
        self.connection
            .query_row(
                "SELECT operator,reason,recorded_at FROM overlap_overrides
            WHERE run_id=?1 AND other_run=?2 AND base=?3 AND revision=?4",
                params![run.get(), other.get(), base, revision],
                |row| {
                    Ok(Override {
                        operator: row.get(0)?,
                        reason: row.get(1)?,
                        recorded_at: row.get(2)?,
                    })
                },
            )
            .optional()
    }
}
