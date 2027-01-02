use super::{
    RunId, Store, StoreError, Transaction, TransactionBehavior, WAIT_VERSION, params,
    schema_version,
};
use std::fs::TryLockError;

impl Store {
    pub(crate) fn hold_for_provider(
        &self,
        id: RunId,
        provider: &str,
        reason: &str,
    ) -> Result<(), StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        self.record_limit_hold(id, reason)?;
        tx.execute(
            "INSERT INTO limit_waits(run_id,provider,selection,reason)
            VALUES(?1,?2,(SELECT selection FROM provider_waits WHERE provider=?2),?3)",
            (id.get(), provider, reason),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn defer_provider(
        &self,
        id: RunId,
        provider: &str,
        selection: Option<&str>,
    ) -> Result<(), StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        self.hold_queued(id, crate::queue::QueueHold::RateLimited)?;
        tx.execute(
            "INSERT INTO limit_waits(run_id,provider,selection)
            SELECT q.run_id,w.provider,coalesce(?3,w.selection) FROM queue_entries q JOIN provider_waits w ON w.provider=?2
            WHERE q.run_id=?1 AND q.dispatched=0 AND q.hold_reason='rate_limited' AND w.ended_at IS NULL
            ON CONFLICT(run_id) DO UPDATE SET provider=excluded.provider,selection=excluded.selection,reason=NULL",
            params![id.get(), provider, selection],
        )?;
        tx.commit()?;
        Ok(())
    }

    // Publication can still be in progress. Its message must remain identical on retry.
    pub(crate) fn automatic_hold(&self, id: RunId) -> Result<bool, StoreError> {
        Ok(schema_version(&self.connection)? >= WAIT_VERSION
            && self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM limit_waits w JOIN limit_holds h USING(run_id)
               JOIN queue_entries q USING(run_id) WHERE run_id=?1 AND q.dispatched=1
               AND h.released=0 AND h.reason=w.reason)",
                [id.get()],
                |r| r.get(0),
            )?)
    }

    pub(crate) fn releasable(&self, id: RunId) -> Result<bool, StoreError> {
        if !self.automatic_hold(id)? {
            return Ok(false);
        }
        let ready: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM runs r JOIN queue_entries q ON q.run_id=r.id
                LEFT JOIN run_controls c ON c.run_id=r.id LEFT JOIN run_coordination p ON p.run_id=r.id
                WHERE r.id=?1 AND r.status='gate_held' AND q.hold_reason IS NULL
                AND c.requested_at IS NULL AND c.conflict_at IS NULL
                AND (p.publication_key IS NULL OR p.published_at IS NOT NULL)
                AND NOT EXISTS(SELECT 1 FROM held_results WHERE run_id=?1)
                AND NOT EXISTS(SELECT 1 FROM technical_plans WHERE run_id=?1 AND decision='pending')
                AND NOT EXISTS(SELECT 1 FROM run_questions WHERE run_id=?1 AND answer IS NULL))",
                [id.get()],
            |r| r.get(0),
        )?;
        Ok(ready
            && !self.has_dependency_hold(id)?
            && self
                .instruction_conflicts(id)?
                .is_none_or(|report| !report.pending()))
    }

    pub(super) fn waiting(&self, provider: &str) -> Result<Vec<(i64, String, bool)>, StoreError> {
        let mut query = self.connection.prepare(
            "SELECT w.run_id,coalesce(w.selection,a.selection),w.reason IS NOT NULL
             FROM limit_waits w JOIN provider_waits a USING(provider)
             JOIN queue_entries q USING(run_id) JOIN runs r ON r.id=w.run_id
             WHERE w.provider=?1 AND ((w.reason IS NULL AND q.dispatched=0 AND r.status='registered'
               AND q.hold_reason='rate_limited') OR w.reason IS NOT NULL) ORDER BY w.run_id DESC",
        )?;
        let mut rows = query.query([provider])?;
        let mut runs = Vec::new();
        while let Some(row) = rows.next()? {
            let id = RunId::new(row.get(0)?)?;
            match self.ensure_current(id) {
                Err(StoreError::Superseded(_)) => continue,
                result => result?,
            }
            let held = row.get::<_, bool>(2)?;
            if held && (!self.releasable(id)? || self.active_run(id)?) {
                continue;
            }
            runs.push((id.get(), row.get(1)?, held));
        }
        Ok(runs)
    }

    /// Restart eligible queued runs independently of the check that succeeded.
    ///
    /// # Errors
    /// Returns an error when the state or history cannot be updated.
    pub fn release_waits(&self) -> Result<(), StoreError> {
        let db = &self.connection;
        let ids = db
            .prepare(
                "SELECT run_id FROM limit_waits w JOIN queue_entries USING(run_id)
             WHERE reason IS NOT NULL AND NOT EXISTS(
               SELECT 1 FROM provider_waits a WHERE a.provider=w.provider AND a.ended_at IS NULL)
             ORDER BY run_id",
            )?
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for value in ids {
            let id = RunId::new(value)?;
            let _lease = match self.lock_workflow(id) {
                Err(StoreError::Lock(TryLockError::WouldBlock)) => continue,
                result => result?,
            };
            let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
            match self.ensure_current(id) {
                Err(StoreError::Superseded(_)) => continue,
                result => result?,
            }
            if crate::safety::check().is_err() || self.queue_stopped()? || !self.releasable(id)? {
                continue;
            }
            let changed = tx.execute(
                "UPDATE limit_holds SET released=1 WHERE run_id=?1 AND EXISTS(
                  SELECT 1 FROM limit_waits w WHERE w.run_id=?1
                  AND NOT EXISTS(SELECT 1 FROM provider_waits a WHERE a.provider=w.provider AND a.ended_at IS NULL)
                  AND NOT EXISTS(SELECT 1 FROM provider_pauses p WHERE p.provider=w.provider AND p.until_time>unixepoch()))",
                [value],
            )?;
            if changed == 1 {
                crate::history::automatic_release(&tx, id)?;
                self.restart_dispatch(id)?;
            }
            tx.commit()?;
        }
        Ok(())
    }
}
