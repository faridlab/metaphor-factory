//! Read the same receipts and reported costs as run audit.
use std::collections::BTreeMap;

use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::RunAudit;
use crate::run::{RunId, RunStatus};
use crate::store::{CHECKPOINT_VERSION, Store, StoreError, schema_version};

const MINIMUM: usize = 10;

#[derive(Default, Serialize)]
struct Totals {
    runs: usize,
    accepted_without_change: usize,
    repair_rounds: usize,
    findings: usize,
    seconds: i64,
    cost_usd: Option<f64>,
    attempts_without_cost: usize,
    too_small: bool,
}

impl Totals {
    fn add(&mut self, audit: &RunAudit, seconds: i64) {
        self.runs += 1;
        self.seconds += seconds;
        // Gate-only repairs have attempt markers but no review-round receipts.
        let last = audit
            .attempts
            .iter()
            .filter_map(|a| a.round)
            .max()
            .unwrap_or(1);
        let repairs = usize::from(last.saturating_sub(1));
        self.repair_rounds += repairs;
        if audit.run.status == RunStatus::Approved
            && repairs == 0
            && audit.predecessor_run.is_none()
        {
            self.accepted_without_change += 1;
        }
        self.findings += if audit.rounds.is_empty() {
            audit.review.as_ref().map_or(0, |r| r.findings as usize)
        } else {
            audit.rounds.iter().map(|r| r.findings.len()).sum::<usize>()
        };
        if let Some(cost) = &audit.cost {
            *self.cost_usd.get_or_insert_default() += cost.amount;
        }
        self.attempts_without_cost += audit
            .attempts
            .iter()
            .filter(|a| a.usage.as_ref().is_none_or(|u| u.cost.is_none()))
            .count();
    }
}

impl Store {
    /// Read the operator decision without exporting the rest of the checkpoint.
    ///
    /// # Errors
    /// Returns an error for unreadable or malformed checkpoint data.
    pub fn saved_route(&self, id: RunId) -> Result<Option<Value>, StoreError> {
        if schema_version(&self.connection)? < CHECKPOINT_VERSION {
            return Ok(None);
        }
        let raw: Option<String> = self
            .connection
            .query_row(
                "SELECT json_extract(inputs,'$.route') FROM run_checkpoints WHERE run_id=?1",
                [id.get()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        raw.map(|text| {
            serde_json::from_str(&text).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
                .into()
            })
        })
        .transpose()
    }

    /// Compare finished routed runs by the UTC month of their last attempt.
    ///
    /// # Errors
    /// Returns an error for an invalid month or unreadable audit history.
    pub fn profile_month(&self, month: &str) -> anyhow::Result<Value> {
        anyhow::ensure!(
            month.len() == 7
                && month.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && month.as_bytes()[4] == b'-'
                && month[5..]
                    .parse::<u8>()
                    .is_ok_and(|n| (1..=12).contains(&n))
                && month.as_bytes()[5..].iter().all(u8::is_ascii_digit),
            "expected a UTC month YYYY-MM"
        );
        let mut profiles = BTreeMap::from([
            ("economy", Totals::default()),
            ("balanced", Totals::default()),
            ("quality", Totals::default()),
        ]);
        if schema_version(&self.connection)? >= CHECKPOINT_VERSION {
            let mut query = self.connection.prepare(
                "SELECT r.id, max(0, unixepoch(max(a.finished_at))-unixepoch(min(a.started_at)))
                 FROM runs r JOIN run_checkpoints c ON c.run_id=r.id JOIN attempts a ON a.run_id=r.id
                 WHERE json_type(c.inputs,'$.route')='object'
                 GROUP BY r.id HAVING count(*)=count(a.finished_at)
                 AND strftime('%Y-%m',max(a.finished_at))=?1 ORDER BY r.id")?;
            let rows = query
                .query_map([month], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id, seconds) in rows {
                let audit = self.audit(RunId::new(id)?)?;
                if !matches!(
                    audit.run.status,
                    RunStatus::Approved
                        | RunStatus::ChangesRequired
                        | RunStatus::Failed
                        | RunStatus::Cancelled
                        | RunStatus::NotReproduced
                ) {
                    continue;
                }
                let group = audit
                    .route
                    .as_ref()
                    .and_then(|r| r["selected"].as_str())
                    .and_then(|name| profiles.get_mut(name))
                    .ok_or_else(|| anyhow::anyhow!("invalid saved profile for run {id}"))?;
                group.add(&audit, seconds);
            }
        }
        for group in profiles.values_mut() {
            group.too_small = group.runs < MINIMUM;
        }
        let mut report = json!({"month":month,"minimum_runs":MINIMUM,"profiles":profiles});
        let problems = self.problems_after_approval(month)?;
        if !problems.is_empty() {
            report["problems_after_approval"] = json!(problems);
        }
        Ok(report)
    }
}
