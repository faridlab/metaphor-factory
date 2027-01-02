use rusqlite::{Connection, Result};
use serde::Serialize;

// Field order and explicit nulls are part of the run approval statement.
#[derive(Serialize)]
pub(super) struct Providers {
    attempts: Vec<Contributor>,
    switches: Vec<Switch>,
}

#[derive(Serialize)]
struct Contributor {
    attempt: i64,
    role: String,
    provider: Option<String>,
    adapter: Option<String>,
    model: Option<String>,
}

#[derive(Serialize)]
struct Switch {
    role: String,
    from: String,
    to: String,
    reason: String,
}

impl Providers {
    pub(super) fn load(db: &Connection, run: i64, through: i64) -> Result<Self> {
        let attempts = db
            .prepare(
                "SELECT a.id,a.role,m.provider,p.adapter,m.requested_model FROM attempts a
                 LEFT JOIN attempt_models m ON m.attempt_id=a.id
                 LEFT JOIN attempt_profiles p ON p.attempt_id=a.id
                 WHERE a.run_id=?1 AND a.id<=?2 AND a.status='completed'
                   AND a.role IN ('implement','review') ORDER BY a.id",
            )?
            .query_map((run, through), |row| {
                Ok(Contributor {
                    attempt: row.get(0)?,
                    role: row.get(1)?,
                    provider: row.get(2)?,
                    adapter: row.get(3)?,
                    model: row.get(4)?,
                })
            })?
            .collect::<Result<_>>()?;
        // A probe can trigger a switch before there is an attempt.
        let switches = db
            .prepare(
                "SELECT role,from_provider,to_provider,reason FROM provider_switches
                 WHERE run_id=?1 ORDER BY id",
            )?
            .query_map([run], |row| {
                Ok(Switch {
                    role: row.get(0)?,
                    from: row.get(1)?,
                    to: row.get(2)?,
                    reason: row.get(3)?,
                })
            })?
            .collect::<Result<_>>()?;
        Ok(Self { attempts, switches })
    }
}
