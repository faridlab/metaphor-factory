//! Only Factory can bind an implementation finding to a dependency proposal.
//! Provider reviews have no row in `dependency_holds`, regardless of category or ID.
use std::path::Path;

use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use crate::{
    approval::{ApprovalError, record_findings, verify_checkout},
    handoff::Revision,
    review::Findings,
    run::RunId,
    store::{Store, StoreError, append_event},
};

#[derive(Serialize)]
pub(crate) struct Previous {
    pub(crate) run: i64,
    attempt: i64,
    pub(crate) finding: String,
    #[serde(skip)]
    pub(crate) accepted: bool,
    #[serde(skip)]
    pub(crate) reason: String,
    #[serde(skip)]
    pub(crate) scenario: String,
}

impl Store {
    // Restore the original hold after retrying a failed tracker update.
    pub(crate) fn has_dependency_hold(&self, run: RunId) -> Result<bool, StoreError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM dependency_holds
                WHERE attempt_id = (SELECT MAX(id) FROM attempts WHERE run_id = ?1))",
            [run.get()],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn hold_dependencies(
        &self,
        attempt: i64,
        checkout: &Path,
        revision: &Revision,
        policy: &str,
        proposal: Option<&[u8]>,
        findings: &Findings,
    ) -> Result<(), ApprovalError> {
        verify_checkout(checkout, revision.as_str())?;
        let checkout = checkout.to_str().ok_or(ApprovalError::Path)?;
        let tx = self.connection.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO dependency_holds (attempt_id, revision, policy, worktree, proposal)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![attempt, revision.as_str(), policy, checkout, proposal],
        )?;
        record_findings(&tx, attempt, findings)?;
        append_event(
            &tx,
            attempt,
            "review_finding",
            Some("Dependency decision required before gates"),
        )?;
        tx.commit()?;
        Ok(())
    }

    // Without a proposal, retrieve the latest decision for the implementation prompt.
    // With one, only a decision for those exact inputs can authorize the next gate.
    pub(crate) fn dependency_decision(
        &self,
        run: RunId,
        proposal: Option<&[u8]>,
    ) -> Result<Option<Previous>, StoreError> {
        Ok(self.connection.query_row(
            "SELECT prior.id, a.id, f.id, d.disposition, d.reason, f.failure_scenario
             FROM runs current_run
             JOIN run_coordination current_issue ON current_issue.run_id = current_run.id
             JOIN run_coordination prior_issue ON prior_issue.issue_id = current_issue.issue_id
             JOIN runs prior ON prior.id = prior_issue.run_id AND prior.tracker = current_run.tracker
                 AND prior.issue = current_run.issue AND prior.id < current_run.id
             JOIN attempts a ON a.run_id = prior.id AND a.role = 'implement' AND a.status = 'completed'
             JOIN dependency_holds h ON h.attempt_id = a.id
             JOIN finding_decisions d ON d.attempt_id = h.attempt_id
                 AND d.revision = h.revision AND d.policy = h.policy
             JOIN review_findings f ON f.attempt_id = d.attempt_id AND f.id = d.finding_id
             WHERE current_run.id = ?1 AND (?2 IS NULL OR h.proposal = ?2)
             ORDER BY prior.id DESC LIMIT 1",
            params![run.get(), proposal],
            |row| Ok(Previous {
                run: row.get(0)?, attempt: row.get(1)?, finding: row.get(2)?,
                accepted: row.get::<_, String>(3)? == "accepted",
                reason: row.get(4)?, scenario: row.get(5)?,
            }),
        ).optional()?)
    }
}
