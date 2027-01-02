//! Durable local dispatch entries. Review and approval remain properties of runs.
mod policies;
pub use policies::PolicyUse;

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;

use crate::audit::PublicationStatus;
use crate::run::{Run, RunId, RunStatus, TaskRef};
use crate::store::{Store, StoreError, schema_version};

pub struct QueueRequest {
    pub hotfix: bool,
    pub run: RunId,
    pub request: String,
    pub issue: String,
    pub resume_publication: bool,
    pub repair: bool,
}

#[derive(Serialize)]
pub struct QueueItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<crate::stop_reason::Stop>,
    pub run: Run,
    pub dispatched: bool,
    pub current: bool,
    pub pending_failure: bool,
    pub hold_reason: Option<String>,
    pub tested_revision: Option<String>,
    pub dit_publication: Option<PublicationStatus>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueHold {
    RateLimited,
    InputsChanged,
    InputsUnavailable,
    DitClaimLost,
    DitUnavailable,
    RepositoryBusy,
    Overlap,
    IsolationRequired,
    WorkspaceRules,
    OperatorPaused,
}

impl QueueHold {
    fn as_str(self) -> &'static str {
        match self {
            Self::RateLimited => "rate_limited",
            Self::InputsChanged => "inputs_changed",
            Self::InputsUnavailable => "inputs_unavailable",
            Self::DitClaimLost => "dit_claim_lost",
            Self::DitUnavailable => "dit_unavailable",
            Self::RepositoryBusy => "repository_busy",
            Self::Overlap => "overlap",
            Self::WorkspaceRules => "workspace_rules",
            Self::IsolationRequired => "isolation_required",
            Self::OperatorPaused => "operator_paused",
        }
    }
}

/// Owner decision codes. A pending technical plan is a specialized question.
pub const DECISION_REASONS: &[&str] = &[
    "question",
    "technical_plan",
    "exception",
    "approval",
    "changes_required",
    "dependency_review",
    "limit",
    "publication",
    "integration_conflict",
    "gate_failure",
    "architecture_decision",
    "product_plan",
];

#[derive(Serialize)]
pub struct Decision {
    #[serde(flatten)]
    pub item: QueueItem,
    pub project: Option<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub technical_plan: Option<crate::audit::PlanAudit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_size: Option<crate::workflow::change_size::Report>,
    pub reason: &'static str,
    pub risk: &'static str,
    pub waiting_since: Option<String>,
    pub estimated_review_minutes: u32,
}

// Dependency holds are decisions on an implementation, never review receipts.
fn decision_attempts(version: u32) -> &'static str {
    if version < crate::store::DEPENDENCY_VERSION {
        return "(SELECT run_id, attempt_id, NULL AS held_revision FROM reviews)";
    }
    "(SELECT run_id, attempt_id, NULL AS held_revision FROM reviews
      UNION ALL
      SELECT a.run_id, h.attempt_id, h.revision FROM dependency_holds h
      JOIN attempts a ON a.id = h.attempt_id
      JOIN runs r ON r.id = a.run_id AND r.status = 'gate_held'
      WHERE NOT EXISTS (SELECT 1 FROM finding_decisions d WHERE d.attempt_id = a.id)
        AND a.id = (SELECT MAX(id) FROM attempts WHERE run_id = a.run_id))"
}

// The admission check for a new hotfix and the read-only views use the same runs.
pub(crate) fn unfinished(version: u32) -> String {
    let mut filter = String::from("r.status NOT IN ('failed','cancelled','not_reproduced','approved','recovered','report_ready')
        AND NOT EXISTS(SELECT 1 FROM approvals a WHERE a.run_id=r.id
            AND a.attempt_id=(SELECT max(id) FROM attempts WHERE run_id=r.id))
        AND NOT EXISTS(SELECT 1 FROM run_coordination c WHERE c.predecessor=r.id)");
    if version >= crate::store::HOTFIX_VERSION {
        filter.push_str(
            " AND NOT EXISTS(SELECT 1 FROM hotfix_runs x JOIN hotfixes h ON h.run=x.root
            WHERE x.id=r.id AND h.cancelled IS NOT NULL)",
        );
    }
    filter
}

pub(crate) const TARGET_COLUMNS: &str = "CASE WHEN json_valid(q.request) THEN json_extract(q.request, '$.spec.target.workspace') ELSE x.workspace END,
            CASE WHEN json_valid(q.request) THEN json_extract(q.request, '$.spec.target.project') ELSE x.project END";

struct Candidate {
    number: i64,
    dispatched: bool,
    queue_hold: Option<String>,
    conflict: bool,
    project: Option<(String, String)>,
    waiting_since: Option<String>,
    severe: bool,
    held_revision: Option<String>,
}

fn decision_query(version: u32) -> String {
    let controls = if version >= crate::store::CONTROL_VERSION {
        "run_controls"
    } else {
        "(SELECT NULL run_id, NULL workspace, NULL project, NULL conflict_at, NULL waiting_since)"
    };
    let severity = if version >= 7 {
        "EXISTS (SELECT 1 FROM review_findings f WHERE f.attempt_id = v.attempt_id
                AND f.severity IN ('critical','major'))"
    } else {
        "0"
    };
    let attempts = decision_attempts(version);
    format!(
        "SELECT r.id, COALESCE(q.dispatched, 1), q.hold_reason, x.conflict_at IS NOT NULL,
            {TARGET_COLUMNS},
            COALESCE(x.conflict_at, x.waiting_since, a.finished_at, a.started_at),
            {severity}, v.held_revision
         FROM runs r LEFT JOIN queue_entries q ON q.run_id = r.id
         LEFT JOIN run_coordination c ON c.run_id = r.id
         LEFT JOIN {attempts} v ON v.run_id = r.id
         LEFT JOIN attempts a ON a.id = v.attempt_id
         LEFT JOIN {controls} x ON x.run_id = r.id
         LEFT JOIN approvals approved ON approved.run_id = r.id AND approved.attempt_id = v.attempt_id
         WHERE (approved.attempt_id IS NULL AND
            (r.status IN ('awaiting_approval', 'changes_required', 'report_ready')
              OR v.held_revision IS NOT NULL
              OR (r.status = 'registered' AND v.attempt_id IS NOT NULL AND NOT EXISTS
                (SELECT 1 FROM attempt_events e WHERE e.attempt_id=v.attempt_id AND e.name='ci_required'))))
            OR (c.publication_key IS NOT NULL AND c.published_at IS NULL)
            OR q.hold_reason IN ('question','exception') OR x.conflict_at IS NOT NULL
            OR (r.status IN ('gate_held','needs_input') AND x.waiting_since IS NOT NULL)"
    )
}

/// The decision a finished report still needs from the owner, if any.
#[must_use]
pub fn report_action(report: &serde_json::Value) -> Option<&'static str> {
    if !report["decision"].is_null() {
        return None;
    }
    match report["kind"].as_str()? {
        "architecture" => Some("architecture_decision"),
        "product" => Some("product_plan"),
        _ => None,
    }
}

impl Store {
    /// Remember the execution target for a direct run, which has no queue request.
    ///
    /// # Errors
    /// Returns an error if the target cannot be saved.
    pub fn record_target(
        &self,
        id: RunId,
        workspace: &str,
        project: &str,
    ) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO run_controls(run_id, workspace, project)
             SELECT id, ?2, ?3 FROM runs WHERE id = ?1 AND status = 'registered'
             ON CONFLICT(run_id) DO UPDATE SET workspace = excluded.workspace, project = excluded.project",
            params![id.get(), workspace, project])?;
        Ok(())
    }

    /// Record the operator's single-pass exception without granting future dispatches.
    ///
    /// # Errors
    /// Returns an error if the exception cannot be recorded.
    pub fn record_override(&self, id: RunId, operator: &str) -> Result<(), StoreError> {
        let tx = crate::history::immediate(&self.connection)?;
        self.connection.execute(
            "INSERT INTO run_controls(run_id, override_operator, override_at)
             VALUES (?1, ?2, CURRENT_TIMESTAMP)
             ON CONFLICT(run_id) DO UPDATE SET override_operator = excluded.override_operator,
             override_at = excluded.override_at",
            params![id.get(), operator],
        )?;
        crate::history::append(
            &tx,
            &crate::history::Entry::run("priority-override", id)
                .details(serde_json::json!({"operator":operator})),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Keep a delivery conflict open until integration succeeds.
    ///
    /// # Errors
    /// Returns an error if the conflict cannot be recorded.
    pub fn integration_conflict(&self, id: RunId, open: bool) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO run_controls(run_id, conflict_at)
             VALUES (?1, CASE WHEN ?2 THEN CURRENT_TIMESTAMP END)
             ON CONFLICT(run_id) DO UPDATE SET conflict_at =
                CASE WHEN ?2 THEN COALESCE(conflict_at, CURRENT_TIMESTAMP) END",
            params![id.get(), open],
        )?;
        Ok(())
    }

    // Finish the candidate query before auditing runs. In rollback mode a
    // live cursor would keep the writer waiting through every audit.
    fn decision_candidates(&self, version: u32) -> rusqlite::Result<Vec<Candidate>> {
        self.connection
            .prepare(&decision_query(version))?
            .query_map([], |row| {
                Ok(Candidate {
                    number: row.get(0)?,
                    dispatched: row.get(1)?,
                    queue_hold: row.get(2)?,
                    conflict: row.get(3)?,
                    project: row.get::<_, Option<String>>(4)?.zip(row.get(5)?),
                    waiting_since: row.get(6)?,
                    severe: row.get(7)?,
                    held_revision: row.get(8)?,
                })
            })?
            .collect()
    }

    /// Read current owner decisions in risk order, oldest first at each risk.
    ///
    /// # Errors
    /// Returns an error if the queue or review history cannot be read.
    pub fn queue_decisions(&self) -> Result<Vec<Decision>, StoreError> {
        self.queue_decisions_with_presence(None)
    }

    /// Read the queue using the current operator settings for approval audits.
    ///
    /// # Errors
    /// Returns an error if the queue or run evidence cannot be read.
    pub fn queue_decisions_with_presence(
        &self,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<Vec<Decision>, StoreError> {
        let version = schema_version(&self.connection)?;
        if version < 6 {
            return Ok(Vec::new());
        }
        let mut decisions = Vec::new();
        for candidate in self.decision_candidates(version)? {
            let id = RunId::new(candidate.number)?;
            let queue_hold = candidate.queue_hold;
            let held_revision = candidate.held_revision;
            match self.ensure_current(id) {
                Err(StoreError::Superseded(_)) => continue,
                result => result?,
            }
            let audit = self.audit_with_presence(id, settings)?;
            let pending_plan = audit.technical_plan.filter(|plan| {
                plan.decision == "pending" && audit.run.status == RunStatus::GateHeld
            });
            let paused = queue_hold.as_deref() == Some("operator_paused");
            let hold_reason = if pending_plan.is_some()
                || has_question(&audit.questions, audit.instruction_conflicts.as_ref())
            {
                Some("question".into())
            } else {
                audit.limit_hold.clone().or(queue_hold)
            };
            let reason = if held_revision.is_some() {
                "dependency_review"
            } else if candidate.conflict {
                "integration_conflict"
            } else if matches!(audit.dit_publication, Some(PublicationStatus::Pending)) {
                "publication"
            } else {
                match (hold_reason.as_deref(), audit.run.status) {
                    (_, RunStatus::GateHeld) if audit.limit_hold.is_some() => {
                        if (paused && self.automatic_hold(id)?) || self.releasable(id)? {
                            continue;
                        }
                        "limit"
                    }
                    (_, RunStatus::GateHeld) if self.gate_decision_pending(id)? => "gate_failure",
                    (Some("question"), _) => "question",
                    (Some("exception"), _) => "exception",
                    (_, RunStatus::ReportReady) => {
                        match audit.report.as_ref().and_then(report_action) {
                            Some(action) => action,
                            None => continue,
                        }
                    }
                    (_, RunStatus::AwaitingApproval) => "approval",
                    (_, RunStatus::ChangesRequired) => "changes_required",
                    _ => continue,
                }
            };
            debug_assert!(DECISION_REASONS.contains(&reason));
            let risk = decision_risk(candidate.severe, reason);
            let findings = audit
                .review
                .as_ref()
                .map_or(u32::from(held_revision.is_some()), |review| review.findings);
            decisions.push(Decision {
                item: QueueItem {
                    stop: audit.stop,
                    run: audit.run,
                    dispatched: candidate.dispatched,
                    current: true,
                    pending_failure: false,
                    hold_reason,
                    tested_revision: held_revision
                        .or_else(|| audit.review.map(|review| review.revision)),
                    dit_publication: audit.dit_publication,
                },
                project: candidate.project,
                technical_plan: pending_plan,
                change_size: audit.change_size,
                waiting_since: candidate.waiting_since,
                reason,
                risk,
                estimated_review_minutes: 5_u32.saturating_add(findings.saturating_mul(2)),
            });
        }
        sort_decisions(&mut decisions);
        Ok(decisions)
    }
}

fn decision_risk(severe: bool, reason: &str) -> &'static str {
    if severe
        || matches!(
            reason,
            "integration_conflict" | "exception" | "limit" | "gate_failure"
        )
    {
        "high"
    } else if matches!(reason, "changes_required" | "question") {
        "medium"
    } else {
        "low"
    }
}

fn has_question(
    questions: &[crate::workflow::questions::Wait],
    instructions: Option<&crate::context::rules::Report>,
) -> bool {
    instructions.is_some_and(crate::context::rules::Report::pending)
        || questions.last().is_some_and(|q| q.answered_at.is_none())
}

fn sort_decisions(decisions: &mut [Decision]) {
    decisions.sort_by(|a, b| {
        let rank = |decision: &Decision| match decision.risk {
            "high" => 0,
            "medium" => 1,
            _ => 2,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.waiting_since.cmp(&b.waiting_since))
            .then_with(|| a.item.run.id.get().cmp(&b.item.run.id.get()))
    });
}

impl Store {
    /// Whether a workflow or provider command owns this run.
    ///
    /// # Errors
    /// Returns an error if the lease cannot be inspected.
    pub fn active_run(&self, id: RunId) -> Result<bool, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        for kind in ["run", "attempt"] {
            if Self::lease_active(&db.with_extension(format!("{kind}-{}.lock", id.get())))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Ask the worker holding this run to stop its own process group.
    ///
    /// # Errors
    /// Returns an error for inactive runs or unavailable state.
    pub fn request_cancel(&self, id: RunId, operator: &str) -> Result<(), StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let item = self.run(id)?;
        let running = matches!(
            item.status,
            RunStatus::Implementing | RunStatus::Checking | RunStatus::Reviewing
        ) || (item.status == RunStatus::Registered
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE run_id = ?1 AND status = 'running')
                    OR EXISTS(SELECT 1 FROM queue_entries WHERE run_id = ?1 AND dispatched = 1)",
                [id.get()],
                |row| row.get::<_, bool>(0),
            )?);
        if !running && item.status != RunStatus::Interrupted {
            return Err(StoreError::NotRunning(id.get()));
        }
        if !running || !self.active_run(id)? {
            return Err(StoreError::WorkerGone(id.get()));
        }
        let pending = self.cancel_requested(id)?;
        let updated = tx.execute(
            "INSERT INTO run_controls(run_id, cancel_operator, requested_at)
             VALUES (?1, ?2, CURRENT_TIMESTAMP)
             ON CONFLICT(run_id) DO UPDATE SET
               cancel_operator = COALESCE(cancel_operator, excluded.cancel_operator),
               requested_at = COALESCE(requested_at, excluded.requested_at)
             WHERE closed = 0",
            params![id.get(), operator],
        )?;
        if updated == 0 {
            return Err(StoreError::NotRunning(id.get()));
        }
        if !pending {
            crate::history::append(
                &tx,
                &crate::history::Entry::run("cancel", id)
                    .details(serde_json::json!({"operator":operator})),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn cancel_requested(&self, id: RunId) -> Result<bool, StoreError> {
        Ok(self.connection.prepare(
            "SELECT EXISTS(SELECT 1 FROM run_controls WHERE run_id = ?1 AND requested_at IS NOT NULL)"
        )?.query_row([id.get()], |row| row.get(0))?)
    }

    // Serialize the final check with requests from other terminals.
    pub(crate) fn close_cancellation(&self, id: RunId) -> Result<bool, StoreError> {
        Ok(self.connection.query_row(
            "INSERT INTO run_controls(run_id, closed) VALUES (?1, 1)
             ON CONFLICT(run_id) DO UPDATE SET closed = 1 RETURNING requested_at IS NOT NULL",
            [id.get()],
            |row| row.get(0),
        )?)
    }

    /// Stop dispatch across passes. Optionally request cancellation of every live queued run.
    ///
    /// # Errors
    /// Returns an error if the stop or cancellation requests cannot be saved.
    pub fn stop_queue(&self, operator: &str, now: bool) -> Result<Vec<i64>, StoreError> {
        let tx = crate::history::immediate(&self.connection)?;
        self.connection.execute(
            "INSERT OR REPLACE INTO queue_stop(singleton, operator, immediate) VALUES (1, ?1, ?2)",
            params![operator, now],
        )?;
        crate::history::control(
            &tx,
            "queue-stop",
            serde_json::json!({"operator":operator,"immediate":now}),
        )?;
        tx.commit()?;
        let mut missing = Vec::new();
        if now {
            let mut query = self.connection.prepare(
                "SELECT q.run_id FROM queue_entries q JOIN runs r ON r.id = q.run_id
                    WHERE q.dispatched = 1 AND r.status IN
                    ('registered', 'implementing', 'checking', 'reviewing', 'interrupted')",
            )?;
            let runs = query
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in runs {
                match self.request_cancel(RunId::new(id)?, operator) {
                    Ok(()) | Err(StoreError::NotRunning(_)) => {}
                    Err(StoreError::WorkerGone(_)) => missing.push(id),
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(missing)
    }

    /// Allow future worker passes without changing individual pauses.
    ///
    /// # Errors
    /// Returns an error when the stop cannot be cleared.
    pub fn start_queue(&self) -> Result<(), StoreError> {
        let tx = crate::history::immediate(&self.connection)?;
        if tx.execute("DELETE FROM queue_stop", [])? != 0 {
            crate::history::control(&tx, "queue-start", serde_json::Value::Null)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Read the persistent dispatch stop.
    ///
    /// # Errors
    /// Returns an error if worker state cannot be read.
    pub fn queue_stopped(&self) -> Result<bool, StoreError> {
        Ok(
            schema_version(&self.connection)? >= crate::store::CONTROL_VERSION
                && self.connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM queue_stop)",
                    [],
                    |row| row.get(0),
                )?,
        )
    }

    /// Enqueue one registered run with a stable DIT identity and an immutable request.
    ///
    /// # Errors
    /// Returns an error for a changed request, a started run, or an invalid issue binding.
    pub fn enqueue_run(&self, run: RunId, issue: &str, request: &str) -> Result<bool, StoreError> {
        let _lease = self.lock_workflow(run)?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let item = self.run(run)?;
        let existing = tx
            .query_row(
                "SELECT issue_id, request FROM queue_entries WHERE run_id = ?1",
                [run.get()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((existing_issue, existing_request)) = existing {
            if existing_request != request || existing_issue != issue {
                return Err(StoreError::QueueMismatch(run.get()));
            }
            return Ok(false);
        }
        if item.status != RunStatus::Registered {
            return Err(StoreError::QueueStarted(run.get()));
        }
        self.ensure_current(run)?;
        if self.issue_binding(run)?.is_some_and(|bound| bound != issue) {
            return Err(StoreError::IssueBinding);
        }
        tx.execute(
            "INSERT INTO queue_entries (run_id, issue_id, request) VALUES (?1, ?2, ?3)",
            params![run.get(), issue, request],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Atomically register and enqueue an approved issue if it has no local run.
    ///
    /// # Errors
    /// Returns an error if the queue transaction cannot be committed.
    pub fn import_run(
        &self,
        task: TaskRef,
        issue: &str,
        request: &str,
    ) -> Result<(RunId, bool), StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        if let Some(id) = self.existing_intake_run(&task, issue)? {
            return Ok((id, false));
        }
        let run = self.register(task)?.id;
        tx.execute(
            "INSERT INTO queue_entries (run_id, issue_id, request) VALUES (?1, ?2, ?3)",
            params![run.get(), issue, request],
        )?;
        tx.commit()?;
        Ok((run, true))
    }

    /// Find a run with an already verified tracker, number, and DIT identity.
    ///
    /// # Errors
    /// Returns an error if run history cannot be read.
    pub fn known_intake_run(
        &self,
        task: &TaskRef,
        issue: &str,
    ) -> Result<Option<RunId>, StoreError> {
        let id: Option<i64> = self
            .connection
            .query_row(
                "SELECT r.id
             FROM runs r
             LEFT JOIN queue_entries q ON q.run_id = r.id
             LEFT JOIN run_coordination c ON c.run_id = r.id
             WHERE r.tracker = ?2 AND r.issue = ?3 AND (q.issue_id = ?1 OR c.issue_id = ?1)
             ORDER BY r.id DESC LIMIT 1",
                params![issue, task.tracker(), task.issue().get()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id.map(RunId::new).transpose()?)
    }

    fn existing_intake_run(
        &self,
        task: &TaskRef,
        issue: &str,
    ) -> Result<Option<RunId>, StoreError> {
        let existing: Option<i64> = self
            .connection
            .query_row(
                "SELECT r.id
             FROM runs r
             LEFT JOIN queue_entries q ON q.run_id = r.id
             LEFT JOIN run_coordination c ON c.run_id = r.id
             WHERE q.issue_id = ?1 OR c.issue_id = ?1
                OR (r.tracker = ?2 AND r.issue = ?3 AND q.issue_id IS NULL AND c.issue_id IS NULL)
             ORDER BY r.id DESC LIMIT 1",
                params![issue, task.tracker(), task.issue().get()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(existing.map(RunId::new).transpose()?)
    }

    /// Read the persisted execution request for a queued run.
    ///
    /// # Errors
    /// Returns an error if the queue cannot be read.
    pub fn queue_request(&self, id: RunId) -> Result<Option<String>, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT request FROM queue_entries WHERE run_id = ?1",
                [id.get()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Read the queued requests for this worker pass, hotfixes first.
    ///
    /// # Errors
    /// Returns an error if the queue cannot be read.
    pub fn queued_requests(&self) -> Result<Vec<QueueRequest>, StoreError> {
        let version = schema_version(&self.connection)?;
        if version < 6 {
            return Ok(Vec::new());
        }
        let held = if version >= crate::store::SAFETY_VERSION {
            "EXISTS (SELECT 1 FROM held_results h WHERE h.run_id=q.run_id)"
        } else {
            "0"
        };
        let mut query = self.connection.prepare(&format!(
            "SELECT q.run_id, q.request, q.dispatched, q.issue_id
             FROM queue_entries q JOIN runs r ON r.id = q.run_id
             WHERE (q.dispatched = 0 AND r.status = 'registered' AND COALESCE(q.hold_reason, '') NOT IN ('operator_paused','question','exception')) OR (
                q.dispatched = 1 AND r.status IN ('reviewing', 'checking', 'tracker_held','cancelled')
                AND q.hold_reason IS NOT 'dit_claim_lost'
                AND ({held} OR (
                  r.status!='cancelled' AND json_valid(q.request) AND json_type(q.request, '$.shared') = 'object'
                  AND (r.status = 'tracker_held' OR EXISTS (SELECT 1 FROM reviews WHERE run_id = q.run_id))))
             ) ORDER BY q.run_id",
        ))?;
        let rows = query.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        let urgent = self.hotfix_queue()?;
        let mut requests = Vec::new();
        for row in rows {
            let (id, request, resume_publication, issue) = row?;
            let run = RunId::new(id)?;
            match self.ensure_current(run) {
                Ok(()) => requests.push(QueueRequest {
                    hotfix: urgent.contains(&id),
                    run,
                    request,
                    issue,
                    resume_publication,
                    repair: self.predecessor(run)?.is_some(),
                }),
                Err(StoreError::Superseded(_)) => {}
                Err(error) => return Err(error),
            }
        }
        requests.sort_by_key(|entry| !entry.hotfix);
        Ok(requests)
    }

    /// Check whether publication was deferred by a Factory stop.
    ///
    /// # Errors
    /// Returns an error if the local record cannot be read.
    pub fn held_result(&self, id: RunId) -> Result<bool, StoreError> {
        Ok(
            schema_version(&self.connection)? >= crate::store::SAFETY_VERSION
                && self.connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM held_results WHERE run_id=?1)",
                    [id.get()],
                    |row| row.get(0),
                )?,
        )
    }

    pub(crate) fn hold_result(
        &self,
        id: RunId,
        claim: &crate::dit::Claim,
        status: RunStatus,
    ) -> Result<(), StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO held_results(run_id,actor,status) VALUES(?1,?2,?3)",
            params![id.get(), claim.actor, status.as_str()],
        )?;
        if status == RunStatus::Cancelled {
            tx.execute("INSERT INTO run_controls(run_id,cancel_operator,requested_at,closed) VALUES(?1,'owner',CURRENT_TIMESTAMP,1)
                ON CONFLICT(run_id) DO UPDATE SET cancel_operator='owner',requested_at=CURRENT_TIMESTAMP,closed=1",[id.get()])?;
        }
        self.stop_cancelled(id, status)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn finish_result(&self, id: RunId, status: RunStatus) -> Result<(), StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        if status == RunStatus::Cancelled {
            self.stop_cancelled(id, status)?;
        } else {
            // A published failure keeps its reason. Successful publication clears it.
            self.set_status(id, status)?;
        }
        tx.execute("DELETE FROM held_results WHERE run_id=?1", [id.get()])?;
        tx.commit()?;
        Ok(())
    }

    /// A dispatch held without a review can only publish its failure or cancellation.
    ///
    /// # Errors
    /// Returns an error if the queue or the run cannot be read.
    pub fn pending_failure(&self, id: RunId) -> Result<bool, StoreError> {
        if self.held_result(id)? {
            return Ok(self.connection.query_row(
                "SELECT status IN ('cancelled','needs_input','failed','gate_held','not_reproduced')
                 AND NOT EXISTS (SELECT 1 FROM queue_entries WHERE run_id=?1 AND hold_reason='dit_claim_lost')
                 FROM held_results WHERE run_id=?1",
                [id.get()],
                |row| row.get(0),
            )?);
        }
        Ok(self.connection.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM queue_entries q JOIN runs r ON r.id = q.run_id
                WHERE q.run_id = ?1 AND q.dispatched = 1 AND r.status = 'tracker_held'
                AND q.hold_reason IS NOT 'dit_claim_lost'
                AND json_valid(q.request) AND json_type(q.request, '$.shared') = 'object'
                AND NOT EXISTS (SELECT 1 FROM reviews WHERE run_id = q.run_id)
            )",
            [id.get()],
            |row| row.get(0),
        )?)
    }

    /// Record a shared publication hold on a dispatched run.
    ///
    /// # Errors
    /// Returns an error if queue state cannot be updated.
    pub fn record_review_hold(
        &self,
        id: RunId,
        reason: Option<QueueHold>,
    ) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE queue_entries SET hold_reason = ?2 WHERE run_id = ?1 AND dispatched = 1",
            params![id.get(), reason.map(QueueHold::as_str)],
        )?;
        Ok(())
    }

    /// List queue entries with current review and approval state.
    ///
    /// # Errors
    /// Returns an error if the queue or run evidence cannot be read.
    pub fn queue_items(&self) -> Result<Vec<QueueItem>, StoreError> {
        self.queue_items_with_presence(None)
    }

    /// Read the queue using the current operator settings for approval audits.
    ///
    /// # Errors
    /// Returns an error if the queue or run evidence cannot be read.
    pub fn queue_items_with_presence(
        &self,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<Vec<QueueItem>, StoreError> {
        if schema_version(&self.connection)? < 6 {
            return Ok(Vec::new());
        }
        let mut query = self
            .connection
            .prepare("SELECT run_id, dispatched, hold_reason FROM queue_entries ORDER BY run_id")?;
        let rows: Vec<(i64, bool, Option<String>)> = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(id, dispatched, hold_reason)| {
                let audit = self.audit_with_presence(RunId::new(id)?, settings)?;
                let current = match self.ensure_current(audit.run.id) {
                    Ok(()) => true,
                    Err(StoreError::Superseded(_)) => false,
                    Err(error) => return Err(error),
                };
                let pending_failure = current
                    && dispatched
                    && audit.run.status == RunStatus::TrackerHeld
                    && self.pending_failure(audit.run.id)?;
                Ok(QueueItem {
                    stop: audit.stop,
                    run: audit.run,
                    dispatched,
                    current,
                    pending_failure,
                    hold_reason: if hold_reason.as_deref() == Some("operator_paused") {
                        hold_reason
                    } else {
                        audit.limit_hold.or(hold_reason)
                    },
                    tested_revision: audit.review.map(|review| review.revision),
                    dit_publication: audit.dit_publication,
                })
            })
            .collect()
    }

    /// Record why a worker skipped a queued request before dispatch.
    ///
    /// # Errors
    /// Returns an error if queue history cannot be updated.
    pub fn hold_queued(&self, run: RunId, reason: QueueHold) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE queue_entries SET hold_reason = ?2
             WHERE run_id = ?1 AND dispatched = 0 AND COALESCE(hold_reason, '') NOT IN ('operator_paused','question','exception')",
            params![run.get(), reason.as_str()],
        )?;
        Ok(())
    }

    /// Pause or resume a queued run before dispatch reserves it.
    ///
    /// # Errors
    /// Returns an error if the run is already dispatched or another operation owns its lease.
    pub fn set_queue_paused(&self, run: RunId, paused: bool) -> Result<(), StoreError> {
        self.set_hold(run, paused.then_some("operator_paused"))
    }

    /// Hold a queued run for an owner response until explicitly resumed.
    ///
    /// # Errors
    /// Returns an error if this run cannot be paused.
    pub fn wait_for_owner(&self, run: RunId, exception: bool) -> Result<(), StoreError> {
        self.set_hold(run, Some(if exception { "exception" } else { "question" }))
    }

    /// Check the recorded queue state before resuming a manual pause.
    ///
    /// # Errors
    /// Refuses replaced runs or entries already dispatched without an automatic wait.
    pub fn check_queue_resume(&self, run: RunId) -> Result<(), StoreError> {
        self.check_hold(run, None)
    }

    fn check_hold(&self, run: RunId, reason: Option<&str>) -> Result<(), StoreError> {
        self.ensure_current(run)?;
        let waiting = if schema_version(&self.connection)? >= crate::store::WAIT_VERSION {
            "EXISTS(SELECT 1 FROM limit_waits w JOIN runs r ON r.id=w.run_id
                WHERE w.run_id=?1 AND w.reason IS NOT NULL AND r.status='gate_held')"
        } else {
            "0"
        };
        let possible: bool = self.connection.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM queue_entries WHERE run_id=?1 AND (dispatched=0 OR
              ((?2 IS NULL OR ?2='operator_paused') AND (hold_reason IS NULL OR hold_reason='operator_paused')
               AND {waiting})))"),
            params![run.get(),reason],
            |row|row.get(0))?;
        if !possible {
            return Err(StoreError::QueuePauseUnavailable(run.get()));
        }
        Ok(())
    }

    fn set_hold(&self, run: RunId, reason: Option<&str>) -> Result<(), StoreError> {
        let _lease = self.lock_workflow(run)?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        self.check_hold(run, reason)?;
        crate::history::pause(&tx, run, reason)?;
        tx.execute(
            "UPDATE queue_entries SET hold_reason = CASE
                WHEN ?2 IS NOT NULL THEN ?2
                WHEN hold_reason IN ('operator_paused','question','exception') THEN NULL
                ELSE hold_reason END WHERE run_id = ?1",
            params![run.get(), reason],
        )?;
        if !self.automatic_hold(run)? {
            self.record_wait(run, reason)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn record_wait(&self, run: RunId, reason: Option<&str>) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO run_controls(run_id, waiting_since)
             VALUES (?1, CASE WHEN ?2 IN ('question','exception') THEN CURRENT_TIMESTAMP END)
             ON CONFLICT(run_id) DO UPDATE SET waiting_since = excluded.waiting_since",
            params![run.get(), reason],
        )?;
        Ok(())
    }

    pub(crate) fn require_direct_run(&self, run: RunId) -> Result<(), StoreError> {
        let exists: bool = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM queue_entries WHERE run_id = ?1)",
            [run.get()],
            |row| row.get(0),
        )?;
        if exists {
            return Err(StoreError::QueueManaged(run.get()));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn dispatch_queued(&self, run: RunId) -> Result<String, StoreError> {
        self.dispatch_queued_for(run, [(None, ""); 2])
    }

    pub(crate) fn dispatch_queued_for(
        &self,
        run: RunId,
        providers: [(Option<crate::model_policy::Provider>, &str); 2],
    ) -> Result<String, StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        // Another job can hit a limit while this one prepares its checkout.
        self.check_account_limits(providers, &self.run_limits(run)?)?;
        let reserved = tx
            .query_row(
                "UPDATE queue_entries SET dispatched = 1, hold_reason = NULL
             WHERE run_id = ?1 AND dispatched = 0 AND COALESCE(hold_reason, '') NOT IN ('operator_paused','question','exception')
             AND NOT EXISTS (SELECT 1 FROM queue_stop)
             RETURNING issue_id",
                [run.get()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(issue) = reserved {
            tx.execute("DELETE FROM limit_waits WHERE run_id=?1", [run.get()])?;
            tx.commit()?;
            return Ok(issue);
        }
        if self.queue_stopped()? {
            return Err(StoreError::QueueStopped);
        }
        let paused: bool = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM queue_entries
             WHERE run_id = ?1 AND dispatched = 0 AND hold_reason IN ('operator_paused','question','exception'))",
            [run.get()],
            |row| row.get(0),
        )?;
        Err(if paused {
            StoreError::QueuePaused(run.get())
        } else {
            StoreError::QueueUnavailable(run.get())
        })
    }

    pub(crate) fn defer_unclaimed(&self, run: RunId, reason: &str) -> Result<(), StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        if self.cancel_requested(run)? {
            self.stop_cancelled(run, RunStatus::Cancelled)?;
        } else {
            tx.execute(
                "UPDATE queue_entries SET dispatched = 0, hold_reason = ?2 WHERE run_id = ?1",
                params![run.get(), reason],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::TaskRef;

    #[test]
    fn repeated_submission_and_restart_preserve_one_dispatch() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("factory.sqlite3");
        let store = Store::open_for_write(&path)?;
        let run = store
            .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
            .id;
        let issue = "00000000000000000000000001";
        assert!(store.enqueue_run(run, issue, "request")?);
        assert!(!store.enqueue_run(run, issue, "request")?);
        assert!(matches!(
            store.enqueue_run(run, issue, "other"),
            Err(StoreError::QueueMismatch(_))
        ));
        assert!(matches!(
            store.require_direct_run(run),
            Err(StoreError::QueueManaged(_))
        ));
        store.hold_queued(run, QueueHold::InputsChanged)?;
        assert_eq!(
            store.queue_items()?[0].hold_reason.as_deref(),
            Some("inputs_changed")
        );
        store.set_queue_paused(run, true)?;
        store.hold_queued(run, QueueHold::InputsChanged)?;
        assert_eq!(
            store.queue_items()?[0].hold_reason.as_deref(),
            Some("operator_paused")
        );
        assert!(store.queued_requests()?.is_empty());
        assert!(matches!(
            store.dispatch_queued(run),
            Err(StoreError::QueuePaused(_))
        ));
        store.set_queue_paused(run, false)?;
        assert_eq!(store.queued_requests()?.len(), 1);
        let worker = store.lock_queue()?;
        assert!(matches!(store.lock_queue(), Err(StoreError::Lock(_))));
        assert_eq!(store.dispatch_queued(run)?, issue);
        assert!(matches!(
            store.set_queue_paused(run, true),
            Err(StoreError::QueuePauseUnavailable(_))
        ));
        assert!(matches!(
            store.dispatch_queued(run),
            Err(StoreError::QueueUnavailable(_))
        ));
        drop(worker);
        drop(store);

        let reopened = Store::open_for_write(&path)?;
        assert!(reopened.queued_requests()?.is_empty());
        assert_eq!(reopened.confirm_stopped(run)?, 1);
        let entries = reopened.queue_items()?;
        assert!(entries[0].dispatched);
        assert!(entries[0].hold_reason.is_none());
        assert_eq!(entries[0].run.status.as_str(), "recovered");
        assert!(reopened.queued_requests()?.is_empty());
        Ok(())
    }

    #[test]
    fn a_superseded_run_does_not_reenter_the_queue() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("factory.sqlite3");
        let store = Store::open_for_write(&path)?;
        let issue_number = 1.try_into()?;
        let task = || TaskRef::new("fixture".to_owned(), issue_number);
        let old = store.register(task()?)?.id;
        let issue = "00000000000000000000000001";
        store.enqueue_run(old, issue, "{}")?;
        store.bind_issue(old, issue)?;
        let successor = store.register(task()?)?.id;
        store.bind_issue(successor, issue)?;
        store.enqueue_run(successor, issue, "{}")?;
        let entries = store.queued_requests()?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].run.get(), successor.get());
        assert!(!store.queue_items()?[0].current);
        Ok(())
    }
}
