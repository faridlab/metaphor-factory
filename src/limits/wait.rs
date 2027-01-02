//! A provider pause can expire without proving that the shared account works.
use super::{RunId, Store, StoreError, clock};
use crate::{
    model_policy::ModelSelection,
    provider::Role,
    store::{WAIT_VERSION, schema_version},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[path = "reset.rs"]
mod reset;
pub(crate) use reset::Reset;
#[path = "budget.rs"]
mod budget;
#[path = "check.rs"]
mod check;
pub use check::Checker;
#[path = "status.rs"]
mod status;
#[path = "waiting_runs.rs"]
mod waiting_runs;
#[cfg(test)]
use reset::plan_clock;
#[cfg(test)]
#[path = "wait_tests.rs"]
mod tests;

#[derive(Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Checks {
    #[serde(deserialize_with = "per_day")]
    per_day: u32,
    #[serde(deserialize_with = "timeout")]
    timeout_seconds: u32,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            per_day: 24,
            timeout_seconds: 60,
        }
    }
}

fn per_day<'de, D: serde::Deserializer<'de>>(input: D) -> Result<u32, D::Error> {
    let n = u32::deserialize(input)?;
    if (1..=96).contains(&n) {
        Ok(n)
    } else {
        Err(serde::de::Error::custom("per_day must be 1 to 96"))
    }
}

fn timeout<'de, D: serde::Deserializer<'de>>(input: D) -> Result<u32, D::Error> {
    let n = u32::deserialize(input)?;
    if (10..=300).contains(&n) {
        Ok(n)
    } else {
        Err(serde::de::Error::custom(
            "timeout_seconds must be 10 to 300",
        ))
    }
}

#[derive(Deserialize, Serialize)]
struct Selection {
    provider: String,
    model: Option<String>,
    accepted_tool_version: String,
    effort: Option<String>,
    role: Role,
}

fn selected(profile: &ModelSelection, role: Role) -> String {
    let mut value = serde_json::json!(profile);
    value["role"] = serde_json::json!(role);
    value.to_string()
}

pub(super) fn day(db: &Connection, now: i64) -> rusqlite::Result<(i64, i64)> {
    db.query_row(
        "SELECT unixepoch(?1,'unixepoch','localtime','start of day','utc'),
        unixepoch(?1,'unixepoch','localtime','start of day','+1 day','utc')",
        [now],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

impl Store {
    /// List the accounts that cannot start work now, with the deadline used at
    /// dispatch and whether a check is required first.
    ///
    /// # Errors
    /// Returns an error for unreadable pause records.
    pub fn paused_accounts(&self) -> rusqlite::Result<Vec<(String, i64, bool)>> {
        let db = &self.connection;
        let version = schema_version(db)?;
        if version < crate::store::LIMITS_VERSION {
            return Ok(Vec::new());
        }
        let waits = if version < WAIT_VERSION {
            ""
        } else {
            "UNION SELECT provider FROM provider_waits WHERE ended_at IS NULL"
        };
        let keys = db
            .prepare(&format!(
                "SELECT provider FROM provider_pauses {waits} ORDER BY provider"
            ))?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let now = clock(db)?;
        let mut paused = Vec::new();
        for key in keys {
            if let Some((until, check)) = deadline(db, &key, now)? {
                paused.push((key, until, check));
            }
        }
        Ok(paused)
    }
}

pub(super) fn deadline(
    db: &Connection,
    provider: &str,
    now: i64,
) -> rusqlite::Result<Option<(i64, bool)>> {
    let version = schema_version(db)?;
    if version < crate::store::LIMITS_VERSION {
        return Ok(None);
    }
    let pause: Option<i64> = db
        .query_row(
            "SELECT until_time FROM provider_pauses WHERE provider=?1 AND until_time>?2",
            (provider, now),
            |r| r.get(0),
        )
        .optional()?;
    if version < WAIT_VERSION {
        return Ok(pause.map(|until| (until, false)));
    }
    let check = db
        .query_row(
            "SELECT max(next_check,coalesce(reset_at,0)) FROM provider_waits
        WHERE provider=?1 AND ended_at IS NULL",
            [provider],
            |r| r.get(0),
        )
        .optional()?;
    Ok(pause.max(check).map(|until| (until, check.is_some())))
}

fn schedule(now: i64, seconds: i64, reset: Option<i64>) -> i64 {
    reset.map_or(now + seconds, |at| at.min(now + 6 * 3600))
}

fn open(
    db: &Connection,
    provider: &str,
    selection: &str,
    minimum: u32,
    reset: Reset,
) -> rusqlite::Result<()> {
    let now = clock(db)?;
    let reset = reset.resolve(db, now)?;
    let first = if minimum >= crate::outage::MAX_PAUSE {
        300
    } else {
        60
    };
    let previous = db
        .query_row(
            "SELECT seconds,ended_at FROM provider_waits WHERE provider=?1",
            [provider],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .optional()?;
    let (seconds, delay) = match previous {
        Some((seconds, Some(end))) if end > now - 3600 => {
            let doubled = (2 * seconds).min(3600).max(first);
            (doubled, schedule(now, doubled, reset).max(now + doubled))
        }
        Some((seconds, None)) => (seconds.max(first), schedule(now, first, reset)),
        _ => (first, schedule(now, first, reset)),
    };
    db.execute(
        "INSERT INTO provider_waits(provider,since,selection,reset_at,next_check,seconds)
        VALUES(?1,?2,?3,?4,max(?5,coalesce((SELECT until_time FROM provider_pauses WHERE provider=?1),0)),?6)
        ON CONFLICT(provider) DO UPDATE SET
        since=CASE WHEN ended_at IS NULL THEN since ELSE excluded.since END,
        selection=excluded.selection, seconds=excluded.seconds,
        next_check=CASE WHEN ended_at IS NULL THEN max(next_check,excluded.next_check) ELSE excluded.next_check END,
        reset_at=CASE WHEN ended_at IS NULL AND reset_at>coalesce(excluded.reset_at,0) THEN reset_at ELSE excluded.reset_at END,
        last_outcome=CASE WHEN last_outcome='running' THEN 'limited'
                          WHEN ended_at IS NULL THEN last_outcome END,
        granted=CASE WHEN ended_at IS NULL THEN granted ELSE 0 END, ended_at=NULL",
        params![provider, now, selection, reset, delay, seconds],
    )?;
    Ok(())
}

pub(crate) fn limited_attempt(
    db: &Connection,
    attempt: i64,
    role: Role,
    minimum: u32,
    reset: Reset,
) -> rusqlite::Result<()> {
    let (provider, selection): (String, String) = db.query_row(
        "SELECT p.adapter,json_object('provider',m.provider,'model',nullif(m.requested_model,'unknown'),
         'accepted_tool_version',m.tool_version,'effort',nullif(m.effort,'unknown'),'role',?2)
         FROM attempt_models m JOIN attempt_profiles p USING(attempt_id) WHERE m.attempt_id=?1",
        (attempt, role.as_str()),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    open(db, &provider, &selection, minimum, reset)
}

pub(crate) fn unmetered(
    db: &Connection,
    provider: &str,
    profile: &ModelSelection,
    role: Role,
    minimum: Option<u32>,
    reset: Option<Reset>,
) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    if let Some(seconds) = minimum {
        super::backoff(&tx, provider, clock(&tx)?, seconds)?;
    }
    if let Some(hint) = reset {
        open(
            &tx,
            provider,
            &selected(profile, role),
            minimum.unwrap_or_default(),
            hint,
        )?;
    }
    tx.commit()
}
