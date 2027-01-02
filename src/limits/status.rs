use super::{Checks, Store, StoreError, WAIT_VERSION, clock, day, schema_version};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

impl Store {
    /// Public account summaries omit approved models, registry entries and prompts.
    ///
    /// # Errors
    /// Returns an error if the wait or check history is unreadable.
    pub fn provider_waits(&self, settings: Checks) -> Result<Vec<Value>, StoreError> {
        let db = &self.connection;
        if schema_version(db)? < WAIT_VERSION {
            return Ok(Vec::new());
        }
        let (start, end) = day(db, clock(db)?)?;
        let mut query = db.prepare(
            "SELECT provider,since,reset_at,next_check,last_outcome,granted FROM provider_waits
            WHERE ended_at IS NULL ORDER BY provider",
        )?;
        let mut rows = query.query([])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let provider: String = row.get(0)?;
            let runs = self.waiting(&provider)?;
            let held: Vec<_> = runs
                .iter()
                .filter_map(|(id, _, held)| held.then_some(*id))
                .collect();
            let (used, input, output, complete): (u32, i64, i64, bool) = db.query_row(
                "SELECT count(*),coalesce(sum(input_tokens),0),coalesce(sum(output_tokens),0),
                count(*)=count(input_tokens) AND count(*)=count(output_tokens)
                FROM provider_wait_checks WHERE provider=?1 AND started_at>=?2 AND started_at<?3",
                (&provider, start, end),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let last = db
                .query_row(
                    "SELECT started_at,finished_at,outcome FROM provider_wait_checks
                 WHERE provider=?1 ORDER BY id DESC LIMIT 1",
                    [&provider],
                    |r| {
                        Ok(json!({
                            "started_at": r.get::<_, i64>(0)?,
                            "finished_at": r.get::<_, Option<i64>>(1)?,
                            "outcome": r.get::<_, String>(2)?,
                        }))
                    },
                )
                .optional()?;
            let granted: bool = row.get(5)?;
            let full = used >= settings.per_day && !granted;
            let next: i64 = row.get(3)?;
            let reason = if full {
                "Daily check budget used up. Checks resume at local midnight."
            } else {
                "Provider rate limit reached. Waiting for a successful check."
            };
            let spaces = crate::spaces::Account::users(self, &provider).map_err(|e| {
                StoreError::Worker(crate::isolation::IsolationError::Space(e.to_string()))
            })?;
            let mut item = json!({
                "provider": provider, "since": row.get::<_, i64>(1)?, "reason": reason,
                "reported_reset": row.get::<_, Option<i64>>(2)?,
                "next_check": if full { next.max(end) } else { next },
                "last_outcome": row.get::<_, Option<String>>(4)?, "last_check": last,
                "checks_used": used, "checks_allowed": settings.per_day, "owner_check": granted,
                "input_tokens": input, "output_tokens": output, "tokens_complete": complete,
                "waiting_runs": runs.len(), "held_runs": held,
            });
            if !spaces.is_empty() {
                item["spaces"] = json!(spaces);
            }
            result.push(item);
        }
        Ok(result)
    }
}
