use super::{
    Checks, Reset, RunId, Store, StoreError, Transaction, TransactionBehavior, clock, day, params,
    schedule,
};
use crate::provider::Usage;

pub(super) struct Outcome {
    pub code: &'static str,
    pub usage: Usage,
    pub limit: Option<(u32, Reset)>,
}

impl Store {
    pub(crate) fn check_due(
        &self,
        provider: &str,
        direct: Option<RunId>,
    ) -> Result<bool, StoreError> {
        if crate::safety::check().is_err() || self.queue_stopped()? {
            return Ok(false);
        }
        let due: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM provider_waits w LEFT JOIN provider_pauses p USING(provider)
             WHERE provider=?1 AND ended_at IS NULL AND next_check<=unixepoch()
             AND (granted OR last_outcome='cancelled' OR coalesce(p.until_time,0)<=unixepoch()))",
            [provider],
            |r| r.get(0),
        )?;
        if !due {
            return Ok(false);
        }
        if let Some(id) = direct {
            self.ensure_current(id)?;
            return Ok(!self.cancel_requested(id)?);
        }
        Ok(!self.waiting(provider)?.is_empty())
    }

    pub(super) fn budget_free(&self, provider: &str, settings: Checks) -> rusqlite::Result<bool> {
        let db = &self.connection;
        let (start, end) = day(db, clock(db)?)?;
        let full = db.execute(
            "UPDATE provider_waits SET next_check=max(?3,
             coalesce((SELECT until_time FROM provider_pauses WHERE provider=?1),0))
            WHERE provider=?1 AND ended_at IS NULL AND granted=0 AND
            (SELECT count(*) FROM provider_wait_checks WHERE provider=?1 AND started_at>=?2 AND started_at<?3)>=?4",
            (provider, start, end, settings.per_day),
        )?;
        Ok(full == 0)
    }

    // The caller holds the account lease. Only a dead process can leave a running row.
    pub(super) fn claim_check(
        &self,
        provider: &str,
        settings: Checks,
        direct: Option<RunId>,
    ) -> Result<Option<i64>, StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        if !self.check_due(provider, direct)? {
            return Ok(None);
        }
        tx.execute(
            "UPDATE provider_wait_checks SET outcome='interrupted',finished_at=unixepoch()
            WHERE provider=?1 AND outcome='running'",
            [provider],
        )?;
        if !self.budget_free(provider, settings)? {
            tx.commit()?;
            return Ok(None);
        }
        let now = clock(&tx)?;
        let id = tx.query_row(
            "INSERT INTO provider_wait_checks(provider,started_at) VALUES(?1,?2) RETURNING id",
            (provider, now),
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE provider_waits SET granted=0,next_check=?2+max(seconds,?3),last_outcome='running'
             WHERE provider=?1",
            (provider, now, settings.timeout_seconds),
        )?;
        tx.commit()?;
        Ok(Some(id))
    }

    pub(super) fn finish_check(
        &self,
        provider: &str,
        id: i64,
        settings: Checks,
        result: &Outcome,
    ) -> Result<(), StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let now = clock(&tx)?;
        let usage = &result.usage;
        let counter = |n: u64| i64::try_from(n).ok();
        tx.execute(
            "UPDATE provider_wait_checks SET finished_at=?2,outcome=?3,input_tokens=?4,
             output_tokens=?5,cost_usd=?6 WHERE id=?1",
            params![
                id,
                now,
                result.code,
                usage.input_tokens.and_then(counter),
                usage.output_tokens.and_then(counter),
                usage.cost_usd
            ],
        )?;
        // An outstanding role may have reported a newer limit during this check.
        let current: bool = tx.query_row(
            "SELECT last_outcome IS 'running' FROM provider_waits WHERE provider=?1",
            [provider],
            |r| r.get(0),
        )?;
        if !current {
            tx.commit()?;
            return Ok(());
        }
        match result.code {
            "passed" => {
                tx.execute(
                    "UPDATE provider_waits SET ended_at=?2,last_outcome='passed',granted=0 WHERE provider=?1",
                    (provider, now),
                )?;
                tx.execute("DELETE FROM provider_pauses WHERE provider=?1", [provider])?;
            }
            "cancelled" => {
                tx.execute(
                    "UPDATE provider_waits SET next_check=?2,last_outcome='cancelled' WHERE provider=?1",
                    (provider, now),
                )?;
            }
            _ => {
                let (previous, reported): (i64, Option<i64>) = tx.query_row(
                    "SELECT seconds,reset_at FROM provider_waits WHERE provider=?1",
                    [provider],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let seconds = (previous * 2).min(3600);
                let mut reset = None;
                if let Some((minimum, hint)) = result.limit {
                    super::super::backoff(&tx, provider, now, minimum)?;
                    reset = hint.resolve(&tx, now)?;
                }
                let reset = reset.or(reported.filter(|&at| at > now));
                let next = schedule(now, seconds, reset);
                tx.execute(
                    "UPDATE provider_waits SET last_outcome=?2,seconds=?3,reset_at=?4,
                     next_check=max(?5,coalesce((SELECT until_time FROM provider_pauses WHERE provider=?1),0))
                     WHERE provider=?1",
                    params![provider, result.code, seconds, reset, next],
                )?;
                self.budget_free(provider, settings)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Grant one early check. The worker still needs a waiting run and the account lease.
    ///
    /// # Errors
    /// Refuses an unknown account, unsafe name, duplicate grant or closed wait.
    pub fn grant_check(&self, provider: &str, operator: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !operator.trim().is_empty()
                && operator.len() <= 256
                && !operator.chars().any(char::is_control),
            "invalid operator"
        );
        crate::secret_scan::Scanner::new(self.state_dir()?, &[]).check("operator", operator)?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE provider_waits SET next_check=unixepoch(),granted=1
            WHERE provider=?1 AND ended_at IS NULL AND granted=0",
            [provider],
        )?;
        anyhow::ensure!(changed == 1, "no open wait or a check is already granted");
        crate::history::control(
            &tx,
            "limit-check",
            serde_json::json!({"operator":operator,"provider":provider}),
        )?;
        tx.commit()?;
        Ok(())
    }
}
