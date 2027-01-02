use super::{
    AttemptAudit, AuditEvent, Run, RunId, RunStatus, Store, StoreError, read_attempts,
    schema_version,
};
use crate::store::{SLOT_VERSION, STEPS_VERSION};

impl Store {
    /// Whether the current implementation is checking the approved base.
    ///
    /// # Errors
    /// Returns an error if the step history cannot be read.
    pub fn baseline_open(&self, run: &Run) -> Result<bool, StoreError> {
        if run.status != RunStatus::Implementing
            || schema_version(&self.connection)? < STEPS_VERSION
        {
            return Ok(false);
        }
        // Baseline gates run serially. A newer attempt supersedes an interrupted check.
        Ok(self.connection.query_row(
            "WITH latest AS (SELECT max(id) AS attempt FROM attempts WHERE run_id=?1),
             steps AS (
                SELECT name,position AS cursor FROM initial_steps
                WHERE run_id=?1 AND (SELECT attempt FROM latest) IS NULL
                UNION ALL
                SELECT name,id FROM attempt_events
                WHERE attempt_id=(SELECT attempt FROM latest)
             )
             SELECT coalesce((SELECT name='baseline_started' FROM steps
                WHERE name IN ('baseline_started','baseline_finished')
                ORDER BY cursor DESC LIMIT 1),0)",
            [run.id.get()],
            |row| row.get(0),
        )?)
    }

    /// Locate the last event and attempt already shown and whether its finish is pending.
    /// Without a cursor, start at the end.
    ///
    /// # Errors
    /// Returns an error if the history cannot be read.
    pub fn progress_cursor(
        &self,
        id: RunId,
        after: Option<i64>,
    ) -> Result<(i64, i64, bool), StoreError> {
        let version = schema_version(&self.connection)?;
        if version < 2 {
            return Ok((0, 0, false));
        }
        let offset = if version >= SLOT_VERSION {
            "(SELECT count(*) FROM initial_waits WHERE run_id=?1)"
        } else {
            "0"
        };
        Ok(self.connection.query_row(
            &format!(
                "WITH seen AS (
                SELECT coalesce(?2,coalesce(max(e.id),0)+{offset}) AS cursor, coalesce(max(a.id),0) AS last
                FROM attempts a LEFT JOIN attempt_events e ON e.attempt_id=a.id
                WHERE a.run_id=?1 AND (?2 IS NULL OR e.id <= ?2-{offset})
             )
             SELECT cursor, last, ?2 IS NOT NULL AND (
                 EXISTS(SELECT 1 FROM attempts WHERE id=last AND status='running')
                 OR EXISTS(SELECT 1 FROM attempt_events WHERE attempt_id=last AND id>?2-{offset}
                           AND name IN ('provider_completed','provider_failed','error'))
             ) FROM seen"
            ),
            (id.get(), after),
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    }

    /// Read one page with its attempt boundaries in the same SQLite snapshot.
    ///
    /// # Errors
    /// Returns an error if the history cannot be read.
    pub fn progress_page(
        &self,
        id: RunId,
        after: i64,
    ) -> Result<(Vec<AuditEvent>, Vec<AttemptAudit>), StoreError> {
        let db = self.connection.unchecked_transaction()?;
        let version = schema_version(&db)?;
        let events = self.events_after(id, after)?;
        let attempts = if version >= 2 {
            read_attempts(&db, id, version)?
        } else {
            Vec::new()
        };
        db.commit()?;
        Ok((events, attempts))
    }
}
