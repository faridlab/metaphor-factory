//! Owner decisions tied to a finding on one exact revision.
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::{
    approval::{ApprovalError, verify_checkout},
    handoff::Revision,
    run::RunId,
    store::Store,
};

#[derive(Clone, Copy)]
pub enum Disposition {
    Accept,
    Reject,
}

impl Disposition {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Accept => "accepted",
            Self::Reject => "rejected",
        }
    }
}

pub struct DecisionInput<'a> {
    pub finding: &'a str,
    pub revision: &'a Revision,
    pub operator: &'a str,
    pub reason: &'a str,
    pub disposition: Disposition,
    pub confirmation: Option<&'a str>,
}

#[derive(Serialize)]
pub struct Decision {
    pub attempt: i64,
    pub finding: String,
    pub revision: String,
    pub policy: String,
    pub severity: String,
    pub disposition: String,
    pub reason: String,
    pub recorded_at: String,
}

impl Store {
    /// Record an explicit decision for one finding in the latest clean review or dependency hold.
    /// # Errors
    /// Returns an error for stale or approved reviews, missing input, or an incompatible existing decision.
    pub fn decide_finding(
        &self,
        run: RunId,
        input: &DecisionInput<'_>,
    ) -> Result<Decision, ApprovalError> {
        let _lease = self.lock_workflow(run)?;
        self.ensure_current(run)?;
        let operator = input.operator.trim();
        if operator.is_empty() || operator.chars().any(char::is_control) {
            return Err(ApprovalError::MissingOperator);
        }
        let reason = input.reason.trim();
        if reason.is_empty() || reason.chars().any(char::is_control) {
            return Err(ApprovalError::MissingReason);
        }
        let scanner = crate::secret_scan::Scanner::new(self.state_dir()?, &[]);
        scanner.check("decision operator", operator)?;
        scanner.check("decision reason", reason)?;
        let tx = self.connection.unchecked_transaction()?;
        let (attempt, policy, checkout, severity, summary) = tx.query_row(
            "WITH receipts AS (
                 SELECT run_id, attempt_id, revision, policy, worktree FROM reviews WHERE run_id = ?1
                 UNION ALL
                 SELECT a.run_id, h.attempt_id, h.revision, h.policy, h.worktree
                 FROM dependency_holds h JOIN attempts a ON a.id = h.attempt_id
                 JOIN runs u ON u.id = a.run_id
                 WHERE a.run_id = ?1 AND a.role = 'implement' AND a.status = 'completed'
                   AND u.status = 'gate_held'
             )
             SELECT r.attempt_id, r.policy, r.worktree, f.severity, f.summary
             FROM receipts r JOIN review_findings f ON f.attempt_id = r.attempt_id
             WHERE r.run_id = ?1 AND f.id = ?2 AND r.revision = ?3 AND f.status = 'open'
               AND r.attempt_id = (SELECT MAX(id) FROM attempts WHERE run_id = ?1)
               AND NOT EXISTS (SELECT 1 FROM approvals a WHERE a.run_id = ?1 AND a.attempt_id = r.attempt_id)",
            params![run.get(), input.finding, input.revision.as_str()],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?, row.get::<_, String>(4)?)),
        ).optional()?.ok_or(ApprovalError::FindingUnavailable)?;
        self.require_final_review(run, attempt)?;
        verify_checkout(Path::new(&checkout), input.revision.as_str())?;
        if input.finding.starts_with("ac-") && matches!(input.disposition, Disposition::Reject) {
            return Err(ApprovalError::CriterionDecision);
        }
        if input.finding == "change-size" && matches!(input.disposition, Disposition::Reject) {
            return Err(ApprovalError::SizeDecision);
        }
        if input.finding.starts_with("interface-")
            && matches!(input.disposition, Disposition::Reject)
        {
            return Err(ApprovalError::InterfaceDecision);
        }
        if severity == "critical" && input.confirmation != Some(summary.as_str()) {
            return Err(ApprovalError::FindingConfirmation);
        }
        crate::history::finding(&tx, run, input, &policy, attempt, &summary)?;
        let changed = tx.execute(
            "INSERT INTO finding_decisions (attempt_id, finding_id, revision, policy, disposition, operator, reason)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(attempt_id, finding_id) DO UPDATE SET reason = excluded.reason
             WHERE finding_decisions.revision = excluded.revision AND finding_decisions.policy = excluded.policy
               AND finding_decisions.disposition = excluded.disposition
               AND finding_decisions.operator = excluded.operator AND finding_decisions.reason = excluded.reason",
            params![attempt, input.finding, input.revision.as_str(), policy, input.disposition.label(), operator, reason],
        )?;
        if changed == 0 {
            return Err(ApprovalError::FindingDecided);
        }
        let recorded_at = tx.query_row(
            "SELECT recorded_at FROM finding_decisions WHERE attempt_id = ?1 AND finding_id = ?2",
            params![attempt, input.finding],
            |row| row.get(0),
        )?;
        // A decision on an implementation attempt can only inform a later run.
        let blocking = tx.query_row(
            "SELECT COALESCE(blocking_findings, findings) FROM reviews WHERE run_id = ?1 AND attempt_id = ?2",
            params![run.get(), attempt],
            |row| row.get(0),
        ).optional()?;
        if let Some(blocking) = blocking
            && unresolved(&tx, attempt, input.revision.as_str(), &policy, blocking)? == 0
            && self.completion_satisfied(run, input.revision.as_str())?
        {
            tx.execute("UPDATE runs SET status = 'awaiting_approval' WHERE id = ?1 AND status = 'changes_required'", [run.get()])?;
        }
        tx.commit()?;
        if matches!(input.disposition, Disposition::Reject) {
            self.end_preview(run);
        }
        Ok(Decision {
            attempt,
            finding: input.finding.to_owned(),
            revision: input.revision.as_str().to_owned(),
            policy,
            severity,
            disposition: input.disposition.label().to_owned(),
            reason: reason.to_owned(),
            recorded_at,
        })
    }
}

pub(crate) fn unresolved(
    db: &Connection,
    attempt: i64,
    revision: &str,
    policy: &str,
    original: u32,
) -> rusqlite::Result<u32> {
    // Legacy reviews may have a count without rows. Keep those blockers. For structured
    // reviews, Factory's size and criterion findings always block. The remaining
    // blockers are the highest severities at the policy threshold.
    db.query_row(
        "SELECT ?1 - COUNT(*) FROM finding_decisions d
         JOIN (SELECT id FROM review_findings WHERE attempt_id = ?2 AND id NOT GLOB 'reuse-*'
               ORDER BY (id GLOB 'ac-*' OR id='change-size') DESC, CASE severity WHEN 'critical' THEN 4 WHEN 'major' THEN 3 WHEN 'minor' THEN 2 ELSE 1 END DESC, id
               LIMIT ?1) blocking ON blocking.id = d.finding_id
         WHERE d.attempt_id = ?2 AND d.revision = ?3 AND d.policy = ?4
           AND ((d.finding_id NOT GLOB 'ac-*' AND d.finding_id!='change-size' AND d.finding_id NOT GLOB 'interface-*') OR d.disposition = 'accepted')",
        params![original, attempt, revision, policy], |row| row.get(0),
    )
}

pub(crate) fn history(db: &Connection, run: RunId) -> rusqlite::Result<Vec<Decision>> {
    db.prepare(
        "SELECT d.attempt_id, d.finding_id, d.revision, d.policy, f.severity, d.disposition, d.reason, d.recorded_at
         FROM finding_decisions d JOIN review_findings f ON f.attempt_id = d.attempt_id AND f.id = d.finding_id
         JOIN attempts a ON a.id = d.attempt_id WHERE a.run_id = ?1 ORDER BY d.attempt_id, d.finding_id",
    )?.query_map([run.get()], |row| Ok(Decision {
        attempt: row.get(0)?, finding: row.get(1)?, revision: row.get(2)?, policy: row.get(3)?,
        severity: row.get(4)?, disposition: row.get(5)?, reason: row.get(6)?, recorded_at: row.get(7)?,
    }))?.collect()
}
