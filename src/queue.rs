//! Durable local dispatch entries. Review and approval remain properties of runs.

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;

use crate::audit::PublicationStatus;
use crate::run::{Run, RunId, RunStatus, TaskRef};
use crate::store::{Store, StoreError, schema_version};

pub struct QueueRequest {
    pub run: RunId,
    pub request: String,
    pub resume_publication: bool,
}

#[derive(Serialize)]
pub struct QueueItem {
    pub run: Run,
    pub dispatched: bool,
    pub current: bool,
    pub pending_failure: bool,
    pub hold_reason: Option<String>,
    pub tested_revision: Option<String>,
    pub dit_publication: Option<PublicationStatus>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueHold {
    InputsChanged,
    InputsUnavailable,
    DitClaimLost,
    DitUnavailable,
    RepositoryBusy,
    IsolationRequired,
    OperatorPaused,
}

impl QueueHold {
    fn as_str(self) -> &'static str {
        match self {
            Self::InputsChanged => "inputs_changed",
            Self::InputsUnavailable => "inputs_unavailable",
            Self::DitClaimLost => "dit_claim_lost",
            Self::DitUnavailable => "dit_unavailable",
            Self::RepositoryBusy => "repository_busy",
            Self::IsolationRequired => "isolation_required",
            Self::OperatorPaused => "operator_paused",
        }
    }
}

impl Store {
    /// Enqueue one registered run with a stable DIT identity and an immutable request.
    ///
    /// # Errors
    /// Returns an error for a changed request, a started run, or an invalid issue binding.
    pub fn enqueue_run(&self, run: RunId, issue: &str, request: &str) -> Result<bool, StoreError> {
        let _lease = self.lock_workflow(run)?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let item = self.run(run)?;
        let existing = tx
            .query_row(
                "SELECT issue_id, request FROM queue_entries WHERE run_id = ?1",
                [run.get()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((existing_issue, existing_request)) = existing {
            if existing_request != request || existing_issue != issue {
                return Err(StoreError::QueueMismatch(run.get()));
            }
            return Ok(false);
        }
        if item.status != RunStatus::Registered {
            return Err(StoreError::QueueStarted(run.get()));
        }
        self.ensure_current(run)?;
        if self.issue_binding(run)?.is_some_and(|bound| bound != issue) {
            return Err(StoreError::IssueBinding);
        }
        tx.execute(
            "INSERT INTO queue_entries (run_id, issue_id, request) VALUES (?1, ?2, ?3)",
            params![run.get(), issue, request],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Atomically register and enqueue an approved issue if it has no local run.
    ///
    /// # Errors
    /// Returns an error if the queue transaction cannot be committed.
    pub fn import_run(
        &self,
        task: TaskRef,
        issue: &str,
        request: &str,
    ) -> Result<(RunId, bool), StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        if let Some(id) = self.existing_intake_run(&task, issue)? {
            return Ok((id, false));
        }
        let run = self.register(task)?.id;
        tx.execute(
            "INSERT INTO queue_entries (run_id, issue_id, request) VALUES (?1, ?2, ?3)",
            params![run.get(), issue, request],
        )?;
        tx.commit()?;
        Ok((run, true))
    }

    /// Find a run with an already verified tracker, number, and DIT identity.
    ///
    /// # Errors
    /// Returns an error if run history cannot be read.
    pub fn known_intake_run(
        &self,
        task: &TaskRef,
        issue: &str,
    ) -> Result<Option<RunId>, StoreError> {
        let id: Option<i64> = self
            .connection
            .query_row(
                "SELECT r.id
             FROM runs r
             LEFT JOIN queue_entries q ON q.run_id = r.id
             LEFT JOIN run_coordination c ON c.run_id = r.id
             WHERE r.tracker = ?2 AND r.issue = ?3 AND (q.issue_id = ?1 OR c.issue_id = ?1)
             ORDER BY r.id DESC LIMIT 1",
                params![issue, task.tracker(), task.issue().get()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id.map(RunId::new).transpose()?)
    }

    fn existing_intake_run(
        &self,
        task: &TaskRef,
        issue: &str,
    ) -> Result<Option<RunId>, StoreError> {
        let existing: Option<i64> = self
            .connection
            .query_row(
                "SELECT r.id
             FROM runs r
             LEFT JOIN queue_entries q ON q.run_id = r.id
             LEFT JOIN run_coordination c ON c.run_id = r.id
             WHERE q.issue_id = ?1 OR c.issue_id = ?1
                OR (r.tracker = ?2 AND r.issue = ?3 AND q.issue_id IS NULL AND c.issue_id IS NULL)
             ORDER BY r.id DESC LIMIT 1",
                params![issue, task.tracker(), task.issue().get()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(existing.map(RunId::new).transpose()?)
    }

    /// Read the persisted execution request for a queued run.
    ///
    /// # Errors
    /// Returns an error if the queue cannot be read.
    pub fn queue_request(&self, id: RunId) -> Result<Option<String>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT request FROM queue_entries WHERE run_id = ?1",
                [id.get()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Read the queued requests for this worker pass in registration order.
    ///
    /// # Errors
    /// Returns an error if the queue cannot be read.
    pub fn queued_requests(&self) -> Result<Vec<QueueRequest>, StoreError> {
        let mut query = self.connection.prepare(
            "SELECT q.run_id, q.request, q.dispatched
             FROM queue_entries q JOIN runs r ON r.id = q.run_id
             WHERE (q.dispatched = 0 AND r.status = 'registered' AND q.hold_reason IS NOT 'operator_paused') OR (
                q.dispatched = 1 AND r.status IN ('reviewing', 'checking', 'tracker_held')
                AND q.hold_reason IS NOT 'dit_claim_lost'
                AND json_valid(q.request) AND json_type(q.request, '$.shared') = 'object'
                AND (r.status = 'tracker_held' OR EXISTS (SELECT 1 FROM reviews WHERE run_id = q.run_id))
             ) ORDER BY q.run_id",
        )?;
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        let mut requests = Vec::new();
        for row in rows {
            let (id, request, resume_publication) = row?;
            let run = RunId::new(id)?;
            match self.ensure_current(run) {
                Ok(()) => requests.push(QueueRequest {
                    run,
                    request,
                    resume_publication,
                }),
                Err(StoreError::Superseded(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(requests)
    }

    /// A shared dispatch held without a review can only publish its failure.
    ///
    /// # Errors
    /// Returns an error if the queue or the run cannot be read.
    pub fn pending_failure(&self, id: RunId) -> Result<bool, StoreError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM queue_entries q JOIN runs r ON r.id = q.run_id
                WHERE q.run_id = ?1 AND q.dispatched = 1 AND r.status = 'tracker_held'
                AND q.hold_reason IS NOT 'dit_claim_lost'
                AND json_valid(q.request) AND json_type(q.request, '$.shared') = 'object'
                AND NOT EXISTS (SELECT 1 FROM reviews WHERE run_id = q.run_id)
            )",
            [id.get()],
            |row| row.get(0),
        )?)
    }

    /// Record a shared publication hold on a dispatched run.
    ///
    /// # Errors
    /// Returns an error if queue state cannot be updated.
    pub fn record_review_hold(
        &self,
        id: RunId,
        reason: Option<QueueHold>,
    ) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE queue_entries SET hold_reason = ?2 WHERE run_id = ?1 AND dispatched = 1",
            params![id.get(), reason.map(QueueHold::as_str)],
        )?;
        Ok(())
    }

    /// List queue entries with current review and approval state.
    ///
    /// # Errors
    /// Returns an error if the queue or run evidence cannot be read.
    pub fn queue_items(&self) -> Result<Vec<QueueItem>, StoreError> {
        if schema_version(&self.connection)? < 6 {
            return Ok(Vec::new());
        }
        let mut query = self
            .connection
            .prepare("SELECT run_id, dispatched, hold_reason FROM queue_entries ORDER BY run_id")?;
        let rows: Vec<(i64, bool, Option<String>)> = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(id, dispatched, hold_reason)| {
                let audit = self.audit(RunId::new(id)?)?;
                let current = match self.ensure_current(audit.run.id) {
                    Ok(()) => true,
                    Err(StoreError::Superseded(_)) => false,
                    Err(error) => return Err(error),
                };
                let pending_failure = current
                    && dispatched
                    && audit.run.status == RunStatus::TrackerHeld
                    && self.pending_failure(audit.run.id)?;
                Ok(QueueItem {
                    run: audit.run,
                    dispatched,
                    current,
                    pending_failure,
                    hold_reason,
                    tested_revision: audit.review.map(|review| review.revision),
                    dit_publication: audit.dit_publication,
                })
            })
            .collect()
    }

    /// Record why a worker skipped a queued request before dispatch.
    ///
    /// # Errors
    /// Returns an error if queue history cannot be updated.
    pub fn hold_queued(&self, run: RunId, reason: QueueHold) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE queue_entries SET hold_reason = ?2
             WHERE run_id = ?1 AND dispatched = 0 AND hold_reason IS NOT 'operator_paused'",
            params![run.get(), reason.as_str()],
        )?;
        Ok(())
    }

    /// Pause or resume a queued run before dispatch reserves it.
    ///
    /// # Errors
    /// Returns an error if the run is already dispatched or another operation owns its lease.
    pub fn set_queue_paused(&self, run: RunId, paused: bool) -> Result<(), StoreError> {
        let _lease = self.lock_workflow(run)?;
        self.ensure_current(run)?;
        let updated = self.connection.execute(
            "UPDATE queue_entries SET hold_reason = CASE
                WHEN ?2 THEN 'operator_paused'
                WHEN hold_reason = 'operator_paused' THEN NULL
                ELSE hold_reason END
             WHERE run_id = ?1 AND dispatched = 0",
            params![run.get(), paused],
        )?;
        if updated == 0 {
            return Err(StoreError::QueuePauseUnavailable(run.get()));
        }
        Ok(())
    }

    pub(crate) fn require_direct_run(&self, run: RunId) -> Result<(), StoreError> {
        let exists: bool = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM queue_entries WHERE run_id = ?1)",
            [run.get()],
            |row| row.get(0),
        )?;
        if exists {
            return Err(StoreError::QueueManaged(run.get()));
        }
        Ok(())
    }

    pub(crate) fn dispatch_queued(&self, run: RunId) -> Result<String, StoreError> {
        let reserved = self
            .connection
            .query_row(
                "UPDATE queue_entries SET dispatched = 1, hold_reason = NULL
             WHERE run_id = ?1 AND dispatched = 0 AND hold_reason IS NOT 'operator_paused'
             RETURNING issue_id",
                [run.get()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(issue) = reserved {
            return Ok(issue);
        }
        let paused: bool = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM queue_entries
             WHERE run_id = ?1 AND dispatched = 0 AND hold_reason = 'operator_paused')",
            [run.get()],
            |row| row.get(0),
        )?;
        Err(if paused {
            StoreError::QueuePaused(run.get())
        } else {
            StoreError::QueueUnavailable(run.get())
        })
    }

    pub(crate) fn defer_unclaimed(&self, run: RunId, reason: &str) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE queue_entries SET dispatched = 0, hold_reason = ?2 WHERE run_id = ?1",
            params![run.get(), reason],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::TaskRef;

    #[test]
    fn repeated_submission_and_restart_preserve_one_dispatch() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("factory.sqlite3");
        let store = Store::open_for_write(&path)?;
        let run = store
            .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
            .id;
        let issue = "00000000000000000000000001";
        assert!(store.enqueue_run(run, issue, "request")?);
        assert!(!store.enqueue_run(run, issue, "request")?);
        assert!(matches!(
            store.enqueue_run(run, issue, "other"),
            Err(StoreError::QueueMismatch(_))
        ));
        assert!(matches!(
            store.require_direct_run(run),
            Err(StoreError::QueueManaged(_))
        ));
        store.hold_queued(run, QueueHold::InputsChanged)?;
        assert_eq!(
            store.queue_items()?[0].hold_reason.as_deref(),
            Some("inputs_changed")
        );
        store.set_queue_paused(run, true)?;
        store.hold_queued(run, QueueHold::InputsChanged)?;
        assert_eq!(
            store.queue_items()?[0].hold_reason.as_deref(),
            Some("operator_paused")
        );
        assert!(store.queued_requests()?.is_empty());
        assert!(matches!(
            store.dispatch_queued(run),
            Err(StoreError::QueuePaused(_))
        ));
        store.set_queue_paused(run, false)?;
        assert_eq!(store.queued_requests()?.len(), 1);
        let worker = store.lock_queue()?;
        assert!(matches!(store.lock_queue(), Err(StoreError::Lock(_))));
        assert_eq!(store.dispatch_queued(run)?, issue);
        assert!(matches!(
            store.set_queue_paused(run, true),
            Err(StoreError::QueuePauseUnavailable(_))
        ));
        assert!(matches!(
            store.dispatch_queued(run),
            Err(StoreError::QueueUnavailable(_))
        ));
        drop(worker);
        drop(store);

        let reopened = Store::open_for_write(&path)?;
        assert!(reopened.queued_requests()?.is_empty());
        assert_eq!(reopened.confirm_stopped(run)?, 1);
        let entries = reopened.queue_items()?;
        assert!(entries[0].dispatched);
        assert!(entries[0].hold_reason.is_none());
        assert_eq!(entries[0].run.status.as_str(), "recovered");
        assert!(reopened.queued_requests()?.is_empty());
        Ok(())
    }

    #[test]
    fn a_superseded_run_does_not_reenter_the_queue() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("factory.sqlite3");
        let store = Store::open_for_write(&path)?;
        let issue_number = 1.try_into()?;
        let task = || TaskRef::new("fixture".to_owned(), issue_number);
        let old = store.register(task()?)?.id;
        let issue = "00000000000000000000000001";
        store.enqueue_run(old, issue, "{}")?;
        store.bind_issue(old, issue)?;
        let successor = store.register(task()?)?.id;
        store.bind_issue(successor, issue)?;
        store.enqueue_run(successor, issue, "{}")?;
        let entries = store.queued_requests()?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].run.get(), successor.get());
        assert!(!store.queue_items()?[0].current);
        Ok(())
    }
}
