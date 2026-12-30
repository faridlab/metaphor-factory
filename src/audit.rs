//! Read a run's allowlisted audit and resource metadata.

use rusqlite::OptionalExtension;
use serde::Serialize;

use crate::run::{Run, RunId};
use crate::store::{Store, StoreError, schema_version};

#[derive(Serialize)]
pub struct RunAudit {
    pub version: u32,
    pub run: Run,
    pub attempts: Vec<AttemptAudit>,
    pub review: Option<ReviewAudit>,
    pub approvals: Vec<ApprovalAudit>,
    pub token_usage: Option<u64>,
    pub cost: Option<u64>,
    pub remaining_quota: Option<u64>,
}

#[derive(Serialize)]
pub struct AttemptAudit {
    pub id: i64,
    pub role: Option<String>,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_seconds: Option<i64>,
    pub event_count: i64,
}

#[derive(Serialize)]
pub struct ReviewAudit {
    pub attempt: i64,
    pub revision: String,
    pub environment: String,
    pub policy: String,
    pub findings: u32,
}

#[derive(Serialize)]
pub struct ApprovalAudit {
    pub attempt: i64,
    pub revision: String,
    pub policy: String,
    pub recorded_at: String,
}

impl Store {
    /// Export a consistent snapshot of structured audit data for a run.
    ///
    /// # Errors
    /// Returns an error if the run or its audit metadata cannot be read.
    pub fn audit(&self, id: RunId) -> Result<RunAudit, StoreError> {
        let db = self.connection.unchecked_transaction()?;
        let version = schema_version(&db)?;
        let mut report = RunAudit {
            version: 1,
            run: self.run(id)?,
            attempts: Vec::new(),
            review: None,
            approvals: Vec::new(),
            token_usage: None,
            cost: None,
            remaining_quota: None,
        };
        if version >= 2 {
            let role = if version >= 3 { "a.role" } else { "NULL" };
            let mut query = db.prepare(&format!(
                "SELECT a.id, {role}, a.status, a.started_at, a.finished_at,
                        MAX(0, unixepoch(a.finished_at) - unixepoch(a.started_at)),
                        (SELECT COUNT(*) FROM attempt_events e WHERE e.attempt_id = a.id)
                 FROM attempts a WHERE a.run_id = ?1 ORDER BY a.id"
            ))?;
            report.attempts = query
                .query_map([id.get()], |row| {
                    Ok(AttemptAudit {
                        id: row.get(0)?,
                        role: row.get(1)?,
                        status: row.get(2)?,
                        started_at: row.get(3)?,
                        finished_at: row.get(4)?,
                        duration_seconds: row.get(5)?,
                        event_count: row.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
        if version >= 3 {
            report.review = db
                .query_row(
                    "SELECT attempt_id, revision, environment, policy, findings
                     FROM reviews WHERE run_id = ?1",
                    [id.get()],
                    |row| {
                        Ok(ReviewAudit {
                            attempt: row.get(0)?,
                            revision: row.get(1)?,
                            environment: row.get(2)?,
                            policy: row.get(3)?,
                            findings: row.get(4)?,
                        })
                    },
                )
                .optional()?;
            let mut query = db.prepare(
                "SELECT attempt_id, revision, policy, recorded_at
                 FROM approvals WHERE run_id = ?1 ORDER BY attempt_id",
            )?;
            report.approvals = query
                .query_map([id.get()], |row| {
                    Ok(ApprovalAudit {
                        attempt: row.get(0)?,
                        revision: row.get(1)?,
                        policy: row.get(2)?,
                        recorded_at: row.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
        db.commit()?;
        Ok(report)
    }
}
