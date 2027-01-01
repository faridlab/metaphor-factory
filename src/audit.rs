//! Read a run's allowlisted audit and resource metadata.

use rusqlite::OptionalExtension;
use serde::Serialize;

use crate::run::{Run, RunId, RunStatus};
use crate::store::{Store, StoreError, schema_version};

#[derive(Serialize)]
pub struct RunAudit {
    pub version: u32,
    pub run: Run,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p0_override_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_requested_at: Option<String>,
    pub attempts: Vec<AttemptAudit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub baseline: Vec<BaselineAudit>,
    pub review: Option<ReviewAudit>,
    pub approvals: Vec<ApprovalAudit>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub finding_decisions: Vec<crate::finding_decisions::Decision>,
    pub predecessor_run: Option<i64>,
    pub dit_publication: Option<PublicationStatus>,
    pub token_usage: Option<u64>,
    pub cost: Option<u64>,
    pub remaining_quota: Option<u64>,
}

#[derive(Serialize)]
pub struct BaselineAudit {
    pub name: String,
    pub revision: String,
    pub outcome: String,
    pub tested: Option<String>,
    pub after_change: Option<String>,
    pub fixed: bool,
}

fn read_baseline(
    db: &rusqlite::Connection,
    id: RunId,
    version: u32,
) -> rusqlite::Result<Vec<BaselineAudit>> {
    if version < crate::store::CHECKS_VERSION {
        return Ok(Vec::new());
    }
    let mut query = db.prepare(
        "SELECT name, revision, outcome, tested, after_change
         FROM gate_baselines WHERE run_id = ?1 ORDER BY rowid",
    )?;
    query
        .query_map([id.get()], |row| {
            let outcome: String = row.get(2)?;
            let after_change: Option<String> = row.get(4)?;
            Ok(BaselineAudit {
                name: row.get(0)?,
                revision: row.get(1)?,
                fixed: outcome == "failed" && after_change.as_deref() == Some("passed"),
                outcome,
                tested: row.get(3)?,
                after_change,
            })
        })?
        .collect()
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationStatus {
    Pending,
    Published,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round: Option<u8>,
}

#[derive(Serialize)]
pub struct ReviewAudit {
    pub attempt: i64,
    pub revision: String,
    pub environment: String,
    pub policy: String,
    pub findings: u32,
    pub blocking_findings: u32,
}

#[derive(Serialize)]
pub struct ApprovalAudit {
    pub attempt: i64,
    pub revision: String,
    pub policy: String,
    pub recorded_at: String,
}

pub struct AuditEvent {
    pub id: i64,
    pub attempt: i64,
    pub name: String,
    pub observed_at: String,
}

impl RunAudit {
    fn read_controls(&mut self, store: &Store) -> Result<(), StoreError> {
        if let Some((requested, priority)) = store
            .connection
            .query_row(
                "SELECT requested_at, override_at FROM run_controls WHERE run_id = ?1",
                [self.run.id.get()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
        {
            self.cancel_requested_at = requested;
            self.p0_override_at = priority;
        }
        if self.cancel_requested_at.is_some()
            && matches!(
                self.run.status,
                RunStatus::Registered
                    | RunStatus::Implementing
                    | RunStatus::Checking
                    | RunStatus::Reviewing
            )
        {
            self.run.status = RunStatus::Cancelling;
            #[cfg(unix)]
            if !store.active_run(self.run.id)? {
                self.run.status = RunStatus::Interrupted;
            }
        }
        Ok(())
    }

    fn status(&self) -> RunStatus {
        let Some(attempt) = self.attempts.last() else {
            return self.run.status;
        };
        if self
            .approvals
            .iter()
            .any(|entry| entry.attempt == attempt.id)
        {
            return RunStatus::Approved;
        }
        match attempt.status.as_str() {
            "interrupted" => return RunStatus::Interrupted,
            "recovered" => return RunStatus::Recovered,
            _ => {}
        }
        if self.run.status != RunStatus::Registered {
            return self.run.status;
        }
        if let Some(review) = &self.review
            && review.attempt == attempt.id
        {
            return if review.blocking_findings == 0 {
                RunStatus::AwaitingApproval
            } else {
                RunStatus::ChangesRequired
            };
        }
        match (attempt.status.as_str(), attempt.role.as_deref()) {
            ("running", Some("review")) => RunStatus::Reviewing,
            ("running", _) => RunStatus::Implementing,
            ("cancelled", _) => RunStatus::Cancelled,
            ("completed", _) => RunStatus::Interrupted,
            _ => RunStatus::Failed,
        }
    }
}

fn read_review(
    db: &rusqlite::Connection,
    id: RunId,
    version: u32,
) -> rusqlite::Result<Option<ReviewAudit>> {
    let blocking = if version >= 7 {
        "COALESCE(blocking_findings, findings)"
    } else {
        "findings"
    };
    db.query_row(
        &format!(
            "SELECT attempt_id, revision, environment, policy, findings, {blocking}
                     FROM reviews WHERE run_id = ?1"
        ),
        [id.get()],
        |row| {
            Ok(ReviewAudit {
                attempt: row.get(0)?,
                revision: row.get(1)?,
                environment: row.get(2)?,
                policy: row.get(3)?,
                findings: row.get(4)?,
                blocking_findings: row.get(5)?,
            })
        },
    )
    .optional()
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
            p0_override_at: None,
            cancel_requested_at: None,
            attempts: Vec::new(),
            baseline: read_baseline(&db, id, version)?,
            review: None,
            approvals: Vec::new(),
            #[cfg(unix)]
            finding_decisions: Vec::new(),
            predecessor_run: None,
            dit_publication: None,
            token_usage: None,
            cost: None,
            remaining_quota: None,
        };
        if version >= 2 {
            let role = if version >= 3 { "a.role" } else { "NULL" };
            let mut query = db.prepare(&format!(
                "SELECT a.id, {role}, a.status, a.started_at, a.finished_at,
                        MAX(0, unixepoch(a.finished_at) - unixepoch(a.started_at)),
                        (SELECT COUNT(*) FROM attempt_events e WHERE e.attempt_id = a.id),
                        (SELECT CAST(substr(e.name, 7) AS INTEGER) FROM attempt_events e
                         WHERE e.attempt_id = a.id AND e.name GLOB 'round_[1-6]' ORDER BY e.id LIMIT 1)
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
                        round: row.get(7)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
        if version >= 3 {
            report.review = read_review(&db, id, version)?;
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
        if version >= 4
            && let Some((predecessor, has_key, published)) = db
                .query_row(
                    "SELECT predecessor, publication_key IS NOT NULL, published_at IS NOT NULL
                 FROM run_coordination WHERE run_id = ?1",
                    [id.get()],
                    |row| Ok((row.get(0)?, row.get::<_, bool>(1)?, row.get::<_, bool>(2)?)),
                )
                .optional()?
        {
            report.predecessor_run = predecessor;
            if has_key {
                report.dit_publication = Some(if published {
                    PublicationStatus::Published
                } else {
                    PublicationStatus::Pending
                });
            }
        }
        #[cfg(unix)]
        if version >= 9 {
            if let Some(review) = &mut report.review {
                review.blocking_findings = crate::finding_decisions::unresolved(
                    &db,
                    review.attempt,
                    &review.revision,
                    &review.policy,
                    review.blocking_findings,
                )?;
            }
            report.finding_decisions = crate::finding_decisions::history(&db, id)?;
        }
        report.run.status = report.status();
        if version >= crate::store::CONTROL_VERSION {
            report.read_controls(self)?;
        }
        db.commit()?;
        Ok(report)
    }

    /// Read the newest registered run IDs, up to the given limit.
    ///
    /// # Errors
    /// Returns an error if the database cannot be read.
    pub fn recent_runs(&self, limit: u8) -> Result<Vec<RunId>, StoreError> {
        let mut query = self
            .connection
            .prepare("SELECT id FROM runs ORDER BY id DESC LIMIT ?1")?;
        let rows = query.query_map([limit], |row| row.get(0))?;
        rows.map(|row| Ok(RunId::new(row?)?)).collect()
    }

    /// Read up to 64 events after the last displayed cursor.
    ///
    /// # Errors
    /// Returns an error if the run history cannot be read.
    pub fn events_after(&self, id: RunId, after: i64) -> Result<Vec<AuditEvent>, StoreError> {
        if schema_version(&self.connection)? < 2 {
            return Ok(Vec::new());
        }
        let mut query = self.connection.prepare(
            "SELECT e.id, e.attempt_id, e.name, e.observed_at
             FROM attempt_events e JOIN attempts a ON a.id = e.attempt_id
             WHERE a.run_id = ?1 AND e.id > ?2 ORDER BY e.id LIMIT 64",
        )?;
        let rows = query.query_map((id.get(), after), |row| {
            Ok(AuditEvent {
                id: row.get(0)?,
                attempt: row.get(1)?,
                name: row.get(2)?,
                observed_at: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
