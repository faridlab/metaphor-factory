//! Bind local review and approval history to stable DIT issues.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::run::{Run, RunId, RunStatus, TaskRef};
use crate::store::{Store, StoreError};

pub struct Publication {
    pub issue: String,
    pub key: String,
    pub published: bool,
}

impl Store {
    /// Register a successor for the same task after a review with findings.
    ///
    /// # Errors
    /// Returns an error when the prior review is ineligible or already replaced.
    pub fn register_replacement(&self, task: &TaskRef, previous: RunId) -> Result<Run, StoreError> {
        let _lock = self.lock_workflow(previous)?;
        let previous_run = self.audit(previous)?.run;
        if previous_run.status != RunStatus::ChangesRequired
            || previous_run.task.tracker() != task.tracker()
            || previous_run.task.issue() != task.issue()
        {
            return Err(StoreError::InvalidReplacement);
        }
        let tx =
            rusqlite::Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        self.ensure_current(previous)?;
        let run = self.register(TaskRef::new(task.tracker().to_owned(), task.issue())?)?;
        tx.execute(
            "INSERT INTO run_coordination (run_id, issue_id, predecessor)
             VALUES (?1, (SELECT issue_id FROM run_coordination WHERE run_id = ?2), ?2)",
            params![run.id.get(), previous.get()],
        )?;
        tx.commit()?;
        Ok(run)
    }

    pub(crate) fn bind_issue(&self, run: RunId, issue: &str) -> Result<(), StoreError> {
        let updated = self.connection.execute(
            "INSERT INTO run_coordination (run_id, issue_id) VALUES (?1, ?2)
             ON CONFLICT(run_id) DO UPDATE SET issue_id = excluded.issue_id
             WHERE run_coordination.issue_id IS NULL OR run_coordination.issue_id = excluded.issue_id",
            params![run.get(), issue],
        )?;
        if updated == 0 {
            return Err(StoreError::IssueBinding);
        }
        Ok(())
    }

    pub(crate) fn issue_binding(&self, run: RunId) -> Result<Option<String>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT issue_id FROM run_coordination WHERE run_id = ?1",
                [run.get()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    pub(crate) fn predecessor(&self, run: RunId) -> Result<Option<i64>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT predecessor FROM run_coordination WHERE run_id = ?1",
                [run.get()],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten())
    }

    pub(crate) fn ensure_current(&self, run: RunId) -> Result<(), StoreError> {
        let superseded: bool = self.connection.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM run_coordination newer
                 WHERE newer.predecessor = ?1
                    OR (newer.run_id > ?1 AND newer.issue_id = (
                        SELECT issue_id FROM run_coordination WHERE run_id = ?1
                    ) AND (SELECT tracker FROM runs WHERE id = newer.run_id) = (
                        SELECT tracker FROM runs WHERE id = ?1
                    ))
            )",
            [run.get()],
            |row| row.get(0),
        )?;
        if superseded {
            return Err(StoreError::Superseded(run.get()));
        }
        Ok(())
    }

    /// Reserve a durable publication key for a bound issue before writing to DIT.
    ///
    /// # Errors
    /// Returns an error for a superseded run, missing issue binding, or store failure.
    pub fn prepare_publication(&self, run: RunId) -> Result<Publication, StoreError> {
        self.ensure_current(run)?;
        self.connection
            .query_row(
                "UPDATE run_coordination
                 SET publication_key = COALESCE(publication_key, lower(hex(randomblob(16))))
                 WHERE run_id = ?1 AND issue_id IS NOT NULL
                 RETURNING issue_id, publication_key, published_at IS NOT NULL",
                [run.get()],
                |row| {
                    Ok(Publication {
                        issue: row.get(0)?,
                        key: row.get(1)?,
                        published: row.get(2)?,
                    })
                },
            )
            .optional()?
            .ok_or(StoreError::IssueBinding)
    }

    /// Mark a publication complete after DIT confirms the expected issue and evidence.
    ///
    /// # Errors
    /// Returns an error when the durable publication key does not match or the store fails.
    pub fn record_publication(&self, run: RunId, key: &str) -> Result<(), StoreError> {
        let updated = self.connection.execute(
            "UPDATE run_coordination SET published_at = COALESCE(published_at, CURRENT_TIMESTAMP)
             WHERE run_id = ?1 AND publication_key = ?2",
            params![run.get(), key],
        )?;
        if updated == 0 {
            return Err(StoreError::IssueBinding);
        }
        Ok(())
    }
}
