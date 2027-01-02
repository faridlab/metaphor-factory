//! Store a review receipt and accept human approval only for its exact tested revision.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use thiserror::Error;

use crate::{
    acceptance::{GroupEvidence, combine_evidence},
    check_changes::{self, Assessment, CheckChangesError},
    coordination::Publication,
    explanation::{Choice, Reading},
    finding_decisions,
    gates::GateRecord,
    git::{self, GitError},
    handoff::{EvidenceSource, GateOutcome, Handoff, Revision},
    presence::{Check, Details, Helper, Proof as PresenceProof, Settings, Signer},
    review::{Finding, Proof, RecordedFinding, ReviewOutput, Severity},
    run::RunId,
    secret_scan::{ScanError, Scanner},
    store::{RecordedAttempt, Store, StoreError},
};

pub use crate::review::Findings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReviewStage {
    Only,
    Intermediate,
    Last,
}

#[derive(Clone, Copy)]
pub(crate) struct ReviewOptions<'a> {
    pub outcomes: &'a crate::outcomes::Ledger,
    pub requires_pull_request: bool,
    pub stage: ReviewStage,
    pub close_passes: bool,
    pub reading: Option<&'a Reading>,
}

pub struct ReviewInput<'a> {
    pub checkout: &'a Path,
    pub policy: &'a str,
    pub handoff: &'a Handoff,
    pub gates: &'a [GateRecord],
    pub result: &'a RecordedAttempt,
    pub blocking_severity: Severity,
    pub reviewed_context: &'a [crate::context::InstructionSource],
}

#[derive(Clone, Copy)]
pub(crate) enum Verification<'a> {
    Records,
    Live(Option<&'a Settings>),
}

struct Reviewed<'a> {
    attempt: i64,
    revision: String,
    policy: String,
    checkout: String,
    operator: &'a str,
    criteria: crate::acceptance::Criteria,
    bugfix: Option<String>,
}

pub(crate) struct Request<'a> {
    pub run: RunId,
    pub tested: Revision,
    pub operator: &'a str,
    pub shared: Option<&'a crate::shared_dit::SharedTracker>,
    pub reading: Option<Choice>,
}

#[derive(Serialize)]
pub struct Approval {
    #[serde(skip)]
    pub(crate) attempt: i64,
    #[serde(flatten)]
    pub(crate) proof: Option<Details>,
    pub run: RunId,
    pub tested: Revision,
    pub policy: String,
    pub operator: String,
    pub recorded_at: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub accepted_findings: BTreeMap<String, u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_gates: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bugfix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reading: Option<Choice>,
    #[serde(skip)]
    pub(crate) reason: Option<String>,
    #[serde(skip)]
    pub(crate) criteria: crate::acceptance::Criteria,
}

#[derive(Debug, Error)]
pub enum ApprovalError {
    #[error(transparent)]
    Presence(#[from] anyhow::Error),
    #[error(transparent)]
    Secret(#[from] ScanError),
    #[error("the revision or clean worktree no longer matches the review")]
    Stale,
    #[error("the review policy, handoff, or mandatory gate evidence does not match this run")]
    Evidence,
    #[error("fault not proven: missing or mismatched regression evidence")]
    Unproven,
    #[error("review criteria must cover every ID exactly once with valid evidence")]
    CriteriaOutput,
    #[error("an unproven criterion requires explicit acceptance with a reason")]
    CriterionDecision,
    #[error("a change above the size limit requires explicit acceptance with a reason")]
    SizeDecision,
    #[error("a public interface change requires explicit acceptance with a reason")]
    InterfaceDecision,
    #[error(transparent)]
    Tracker(#[from] crate::dit::DitError),
    #[error("the latest attempt is not a successful review")]
    ReviewAttempt,
    #[error("the run lacks a recorded review receipt")]
    MissingReview,
    #[error("the review has {0} unresolved finding(s)")]
    Unresolved(u32),
    #[error("a finding decision requires a reason")]
    MissingReason,
    #[error("the finding is unavailable in the current unapproved review for this revision")]
    FindingUnavailable,
    #[error("repeat the critical finding summary verbatim with --confirm-finding")]
    FindingConfirmation,
    #[error("the finding already has a different recorded decision")]
    FindingDecided,
    #[error("the recorded review exceeds the 256 KiB limit for review details")]
    FindingsSize,
    #[error("too many review findings to record")]
    FindingsCount,
    #[error(transparent)]
    CheckChanges(#[from] CheckChangesError),
    #[error("a newer review is already recorded")]
    ReviewReplaced,
    #[error("no pending technical plan matches this run, base and digest")]
    PlanMismatch,
    #[error("approval requires a named human operator")]
    MissingOperator,
    #[error("This review has no reading questions")]
    NoReading,
    #[error("A different reading choice or operator is already recorded")]
    ReadingDecided,
    #[error(
        "Review these questions (untrusted claims) and repeat with --reading answered, explanation-requested or skipped.\n{0}"
    )]
    ReadingRequired(String),
    #[error("the tested revision requires a passing Metaphor completion check")]
    CompletionRequired,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("review worktree path cannot be recorded: {0}")]
    Worktree(#[source] std::io::Error),
    #[error("review worktree has a non-UTF-8 path")]
    Path,
    #[error("the reviewer returned an invalid findings document: {0}")]
    Findings(#[from] serde_json::Error),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error("approval state: {0}")]
    Database(#[from] rusqlite::Error),
}

impl Findings {
    pub(crate) fn count_blocking(&mut self, threshold: Severity) -> Result<(), ApprovalError> {
        let count = self
            .structured()
            .filter(|row| row.blocks(threshold))
            .count();
        self.blocking_findings =
            Some(u32::try_from(count).map_err(|_| ApprovalError::FindingsCount)?);
        // The full list remains in the check assessment. Optional notes must
        // never displace required findings or turn a valid receipt into a hold.
        if self.structured().any(RecordedFinding::is_reuse)
            && serde_json::to_vec_pretty(self)?.len() > crate::workflow::MAX_INPUT_BYTES
        {
            self.findings
                .retain(|row| !matches!(row, Finding::Structured(f) if f.is_reuse()));
        }
        Ok(())
    }
}

impl Store {
    /// Record a review receipt from a successful review attempt and independently run gates.
    ///
    /// # Errors
    /// Returns an error for stale checkouts, absent or failed gate evidence, or a missing review attempt.
    pub fn record_review(
        &self,
        run: RunId,
        input: &ReviewInput<'_>,
    ) -> Result<Findings, ApprovalError> {
        let handoff = input.handoff.details();
        let revisions = [handoff.base.as_str(), handoff.tested.as_str()];
        if git::invalid_link(input.checkout, &revisions, &[])?.is_some() {
            return Err(ApprovalError::Stale);
        }
        let checks =
            check_changes::assess_reuse(input.checkout, &handoff.base, &handoff.tested, &[], &[])?;
        let scanner = Scanner::default();
        let report = checked_review(scanner, input.result.output(), None)?;
        if report.resolutions.is_some() {
            return Err(ApprovalError::Evidence);
        }
        let mut review =
            self.evaluate_review(run, input, checks, scanner, GroupEvidence::new(), report)?;
        let mut outcomes = crate::outcomes::Ledger::load(&self.connection, run)?;
        crate::workflow::settle::classify(input, &mut review, &[], &mut outcomes);
        review.count_blocking(input.blocking_severity)?;
        self.save_review(
            run,
            input,
            &review,
            ReviewOptions {
                outcomes: &outcomes,
                requires_pull_request: false,
                stage: ReviewStage::Only,
                close_passes: false,
                reading: None,
            },
            |_| Ok(()),
        )?;
        Ok(review)
    }

    pub(crate) fn evaluate_review(
        &self,
        run: RunId,
        input: &ReviewInput<'_>,
        mut checks: Assessment,
        scanner: Scanner<'_>,
        groups: GroupEvidence,
        report: ReviewOutput,
    ) -> Result<Findings, ApprovalError> {
        let handoff = input.handoff.details();
        let actual = validate_handoff(run, input)?;
        let final_rows =
            self.check_evidence(run, input, report.criteria, &actual, scanner, None)?;
        let criteria = combine_evidence(groups, final_rows)?;
        let mut identities = BTreeMap::new();
        let mut findings = Vec::new();
        for (id, criterion) in &criteria {
            if matches!(criterion.evidence, Proof::NotProven {}) {
                findings.push(Finding::Structured(crate::acceptance::blocker(
                    id,
                    &criterion.text,
                )));
            } else if criterion.unchecked_gate() {
                checks.findings.push(crate::review::ReportedFinding {
                    severity: Severity::Minor,
                    category: "gate_relevance".into(),
                    file: None,
                    line: None,
                    summary: format!("{id}: {}", criterion.evidence_label()),
                    failure_scenario: "A passing check may exercise a different requirement."
                        .into(),
                    suggested_fix:
                        "Verify the gate covers this criterion or provide a reviewed code location."
                            .into(),
                });
            }
        }
        // Only runner evidence gets a reserved prefix. Reviewer categories
        // cannot change the blocking or acceptance rules.
        for (prefix, items) in [("reuse-", checks.reuse), ("interface-", checks.interface)] {
            for item in items {
                let mut row = RecordedFinding::from_report(item, |file| {
                    handoff.changed_files.iter().any(|p| p == file)
                });
                row.id.insert_str(0, prefix);
                row.distinguish(&mut identities);
                findings.push(Finding::Structured(row));
            }
        }
        for finding in checks.findings.into_iter().chain(report.findings) {
            let mut finding = RecordedFinding::from_report(finding, |file| {
                handoff.changed_files.iter().any(|changed| changed == file)
                    || input
                        .reviewed_context
                        .iter()
                        .any(|document| document.path == file)
            });
            finding.distinguish(&mut identities);
            findings.push(Finding::Structured(finding));
        }
        let mut review = Findings {
            dismissed: Vec::new(),
            owner_choices: std::collections::BTreeMap::new(),
            same_adapter_review: crate::audit::same_adapter_review(
                &self.connection,
                input.result.id,
            )?,
            criteria,
            summary: report.summary,
            findings,
            blocking_findings: None,
        };
        review.count_blocking(input.blocking_severity)?;
        Ok(review)
    }

    pub(crate) fn save_review(
        &self,
        run: RunId,
        input: &ReviewInput<'_>,
        review: &Findings,
        options: ReviewOptions<'_>,
        write_details: impl FnOnce(&[u8]) -> Result<(), ApprovalError>,
    ) -> Result<(), ApprovalError> {
        let ReviewOptions {
            outcomes,
            requires_pull_request,
            stage,
            close_passes,
            reading,
        } = options;
        let handoff = input.handoff.details();
        let checkout = input
            .checkout
            .canonicalize()
            .map_err(ApprovalError::Worktree)?;
        verify_checkout(&checkout, handoff.tested.as_str())?;
        let checkout = checkout.to_str().ok_or(ApprovalError::Path)?;
        let attempt = self.review_attempt(run, input.result)?;

        let count =
            u32::try_from(review.findings.len()).map_err(|_| ApprovalError::FindingsCount)?;
        let blocking = review.blocking_findings.ok_or(ApprovalError::Evidence)?;
        // Check the exact bytes both readers will see, including generated IDs and indentation.
        let details = serde_json::to_vec_pretty(review)?;
        if details.len() > crate::workflow::MAX_INPUT_BYTES {
            return Err(ApprovalError::FindingsSize);
        }
        // A committed review must already have its complete evidence on disk.
        write_details(&details)?;
        let tx = self.connection.unchecked_transaction()?;
        if stage != ReviewStage::Only {
            let summary =
                serde_json::json!({"revision":handoff.tested, "blocking":blocking}).to_string();
            crate::store::append_event(&tx, attempt, "round_reviewed", Some(&summary))?;
        }
        // Only the last complete review can be resumed, decided or approved.
        if stage != ReviewStage::Intermediate {
            let changed = tx.execute(
                "INSERT INTO reviews (run_id, attempt_id, revision, environment, policy, worktree, findings, blocking_findings)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(run_id) DO UPDATE SET attempt_id=excluded.attempt_id,
                       revision=excluded.revision, environment=excluded.environment, policy=excluded.policy,
                       worktree=excluded.worktree, findings=excluded.findings, blocking_findings=excluded.blocking_findings
                 WHERE excluded.attempt_id >= reviews.attempt_id
                    AND excluded.attempt_id = (SELECT MAX(id) FROM attempts WHERE run_id = ?1)",
                params![run.get(), attempt, handoff.tested.as_str(), handoff.environment, input.policy, checkout, count, blocking],
            )?;
            if changed == 0 {
                return Err(ApprovalError::ReviewReplaced);
            }
            tx.execute(
                "UPDATE run_checkpoints SET review_digest=?2 WHERE run_id=?1",
                params![run.get(), crate::workflow::digest(&details)],
            )?;
            if !review.criteria.is_empty() {
                tx.execute(
                    "UPDATE run_acceptance SET attempt_id=?2, evidence=?3 WHERE run_id=?1",
                    params![run.get(), attempt, serde_json::to_string(&review.criteria)?],
                )?;
            }
            self.seal_rewrite_gates(run, input)?;
            self.bind_proof(run, attempt)?;
            // A crash can leave a review whose CI result still needs refreshing.
            if input.gates.iter().any(|gate| gate.ci.is_some()) {
                tx.execute(
                    "INSERT INTO attempt_events (attempt_id, name) VALUES (?1, 'ci_required')",
                    [attempt],
                )?;
            }
            if let Some(record) = reading {
                record.save(&tx, input)?;
            }
            if requires_pull_request {
                tx.execute(
                    "INSERT INTO attempt_events (attempt_id, name) VALUES (?1, ?2)",
                    params![attempt, crate::integration::PULL_REQUEST_REQUIRED],
                )?;
            }
        }
        if count > 0 {
            let summary = format!("{count} findings, {blocking} blocking");
            crate::store::append_event(&tx, attempt, "review_finding", Some(&summary))?;
        }
        record_findings(&tx, attempt, review)?;
        outcomes.save(&tx, run, input, review)?;
        if close_passes {
            crate::workflow::review_saved::close(&tx, run, attempt)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn review_attempt(&self, run: RunId, result: &RecordedAttempt) -> Result<i64, ApprovalError> {
        let attempt: Option<(i64, String, Option<String>)> = self
            .connection
            .query_row(
                "SELECT id, status, role FROM attempts WHERE run_id = ?1 ORDER BY id DESC LIMIT 1",
                [run.get()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (attempt, status, role) = attempt.ok_or(ApprovalError::ReviewAttempt)?;
        if attempt != result.id || status != "completed" || role.as_deref() != Some("review") {
            return Err(ApprovalError::ReviewAttempt);
        }
        Ok(attempt)
    }

    // The database receipt can be written before the workflow publishes its
    // result. A crash in that window must leave no actionable review.
    pub(crate) fn require_final_review(
        &self,
        run: RunId,
        attempt: i64,
    ) -> Result<(), ApprovalError> {
        let pending: bool = self.connection.query_row(
            "SELECT status NOT IN ('awaiting_approval','changes_required','approved')
                AND EXISTS (SELECT 1 FROM attempt_events WHERE attempt_id=?2
                    AND name IN ('round_reviewed','ci_required'))
             FROM runs WHERE id=?1",
            params![run.get(), attempt],
            |row| row.get(0),
        )?;
        if pending {
            return Err(ApprovalError::MissingReview);
        }
        Ok(())
    }

    /// Record explicit human approval of the current reviewed revision.
    /// This wrapper applies no presence requirement. The command line uses
    /// `approve_with_reading` with the operator settings.
    ///
    /// # Errors
    /// Returns an error for stale revisions, unresolved findings, or missing review/approval data.
    pub fn approve(
        &self,
        run: RunId,
        tested: Revision,
        operator: &str,
    ) -> Result<Approval, ApprovalError> {
        self.approve_with_reading(run, tested, operator, None, None)
    }

    /// Approve locally with the operator's choice for any reading questions.
    ///
    /// # Errors
    /// Rejects invalid approvals and missing or conflicting choices.
    pub fn approve_with_reading(
        &self,
        run: RunId,
        tested: Revision,
        operator: &str,
        reading: Option<Choice>,
        settings: Option<&Settings>,
    ) -> Result<Approval, ApprovalError> {
        let request = Request {
            run,
            tested,
            operator,
            reading,
            shared: None,
        };
        Ok(self.approve_request(&request, settings, false)?.0)
    }

    pub(crate) fn approval_operator<'a>(
        &self,
        operator: &'a str,
    ) -> Result<&'a str, ApprovalError> {
        let operator = operator.trim();
        Scanner::new(self.state_dir()?, &[]).check("approval operator", operator)?;
        if operator.is_empty() || operator.chars().any(char::is_control) {
            return Err(ApprovalError::MissingOperator);
        }
        Ok(operator)
    }

    /// Check only the stored checkout directory. Git verification still happens on approval.
    ///
    /// # Errors
    /// Returns an error when the checkout record cannot be read.
    pub fn approval_checkout_present(
        &self,
        run: RunId,
        status: crate::run::RunStatus,
    ) -> rusqlite::Result<bool> {
        let sql = if status == crate::run::RunStatus::GateHeld {
            "SELECT worktree FROM run_retention WHERE run_id=?1"
        } else {
            "SELECT worktree FROM reviews WHERE run_id=?1"
        };
        let path: String = self.connection.query_row(sql, [run.get()], |r| r.get(0))?;
        Ok(Path::new(&path).is_dir())
    }

    /// Check the recorded evidence for a local approval without a reading choice.
    ///
    /// # Errors
    /// Returns the first recorded obstacle to approval.
    pub fn check_approval(&self, run: RunId, tested: Revision) -> Result<(), ApprovalError> {
        let request = Request {
            run,
            tested,
            operator: "",
            shared: None,
            reading: None,
        };
        let review = self.reviewed(&request, Verification::Records)?;
        self.record_reading(false, review.attempt, None, "")
            .map(|_| ())
    }

    fn reviewed<'a>(
        &self,
        request: &Request<'a>,
        verification: Verification<'_>,
    ) -> Result<Reviewed<'a>, ApprovalError> {
        let Request {
            run,
            ref tested,
            operator,
            shared,
            ..
        } = *request;
        self.ensure_current(run)?;
        self.ensure_resources_released(run)?;
        let operator = match verification {
            Verification::Live(_) => self.approval_operator(operator)?,
            Verification::Records => operator,
        };
        let review: Option<(i64, String, String, String, u32)> = self.connection.query_row(
            "SELECT r.attempt_id, r.revision, r.policy, r.worktree, COALESCE(r.blocking_findings, r.findings) FROM reviews r
             WHERE r.run_id = ?1 AND r.attempt_id = (SELECT MAX(id) FROM attempts WHERE run_id = ?1)",
            [run.get()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        ).optional()?;
        let (attempt, revision, policy, checkout, findings) =
            review.ok_or(ApprovalError::MissingReview)?;
        self.require_final_review(run, attempt)?;
        if revision != tested.as_str() {
            return Err(ApprovalError::Stale);
        }
        let findings =
            finding_decisions::unresolved(&self.connection, attempt, &revision, &policy, findings)?;
        if findings > 0 {
            return Err(ApprovalError::Unresolved(findings));
        }
        if !self.completion_satisfied(run, &revision)? {
            return Err(ApprovalError::CompletionRequired);
        }
        let criteria = self.verify_criteria(run, attempt, shared, verification)?;
        let bugfix = self.approved_proof(run, attempt, tested, &policy, verification)?;
        Ok(Reviewed {
            attempt,
            revision,
            policy,
            checkout,
            operator,
            criteria,
            bugfix,
        })
    }

    fn approve_current(
        &self,
        request: &Request<'_>,
        save: bool,
        settings: Option<&Settings>,
    ) -> Result<Approval, ApprovalError> {
        let Request {
            run,
            ref tested,
            reading,
            ..
        } = *request;
        let Reviewed {
            attempt,
            revision,
            policy,
            checkout,
            operator,
            criteria,
            bugfix,
        } = self.reviewed(request, Verification::Live(settings))?;
        verify_checkout(Path::new(&checkout), &revision)?;
        let reason = self.record_reading(save, attempt, reading, operator)?;
        let mut accepted_findings = BTreeMap::new();
        for decision in finding_decisions::history(&self.connection, run)? {
            if decision.attempt == attempt
                && decision.revision == revision
                && decision.policy == policy
                && decision.disposition == "accepted"
            {
                *accepted_findings.entry(decision.severity).or_default() += 1;
            }
        }
        let skipped_gates = crate::presence::skipped(&self.connection, run.get(), &revision)?;
        Ok(Approval {
            run,
            attempt,
            proof: None,
            tested: tested.clone(),
            policy,
            operator: operator.to_owned(),
            recorded_at: String::new(),
            accepted_findings,
            skipped_gates,
            bugfix,
            reading,
            reason,
            criteria,
        })
    }

    /// Record local approval and reserve DIT publication in one transaction.
    /// This wrapper applies no presence requirement. The command line uses
    /// `approve_for_tracker_with_reading` with the operator settings.
    ///
    /// # Errors
    /// Returns an error if approval is stale or the run cannot be published.
    pub fn approve_for_publication(
        &self,
        run: RunId,
        tested: Revision,
        operator: &str,
    ) -> Result<(Approval, Publication), ApprovalError> {
        self.approve_for_tracker_with_reading(run, tested, operator, None, None, None)
    }

    /// Approve for publication, using the queued remote for a shared issue.
    /// This wrapper applies no presence requirement. The command line uses
    /// `approve_for_tracker_with_reading` with the operator settings.
    ///
    /// # Errors
    /// Returns an error for stale reviews or unavailable issue evidence.
    pub fn approve_for_tracker(
        &self,
        run: RunId,
        tested: Revision,
        operator: &str,
        shared: Option<&crate::shared_dit::SharedTracker>,
    ) -> Result<(Approval, Publication), ApprovalError> {
        self.approve_for_tracker_with_reading(run, tested, operator, shared, None, None)
    }

    /// Approve with the reading choice and reserve publication atomically.
    ///
    /// # Errors
    /// Rejects stale approvals, unavailable evidence or invalid choices.
    pub fn approve_for_tracker_with_reading(
        &self,
        run: RunId,
        tested: Revision,
        operator: &str,
        shared: Option<&crate::shared_dit::SharedTracker>,
        reading: Option<Choice>,
        settings: Option<&Settings>,
    ) -> Result<(Approval, Publication), ApprovalError> {
        let request = Request {
            run,
            tested,
            operator,
            shared,
            reading,
        };
        let (approval, publication) = self.approve_request(&request, settings, true)?;
        Ok((approval, publication.ok_or(StoreError::IssueBinding)?))
    }

    fn approve_request(
        &self,
        request: &Request<'_>,
        settings: Option<&Settings>,
        publish: bool,
    ) -> Result<(Approval, Option<Publication>), ApprovalError> {
        if let Some(config) = settings {
            config.require_operator()?;
            let helper = Helper::new(config)?;
            self.record_approval(request, Some((config, &helper)), publish)
        } else {
            self.record_approval(request, None, publish)
        }
    }

    pub(crate) fn record_approval(
        &self,
        request: &Request<'_>,
        presence: Option<(&Settings, &dyn Signer)>,
        publish: bool,
    ) -> Result<(Approval, Option<Publication>), ApprovalError> {
        let run = request.run;
        let verify_remote = || -> Result<(), ApprovalError> {
            if let Some(remote) = request.shared {
                remote.verify_approval(self.run(run)?.task.issue(), &request.tested)?;
            }
            Ok(())
        };
        verify_remote()?;
        // Release the read snapshot before the prompt. Compare the signed fields
        // with a fresh snapshot before committing either row.
        let proof = if let Some((config, signer)) = presence {
            let snapshot = self.connection.unchecked_transaction()?;
            let approval = self.approve_current(request, false, Some(config))?;
            if publish && self.issue_binding(run)?.is_none() {
                return Err(StoreError::IssueBinding.into());
            }
            let mut proof = PresenceProof::prepare(&snapshot, &approval, config)?;
            snapshot.commit()?;
            proof.confirm(&approval, signer)?;
            verify_remote()?;
            Some((proof, config))
        } else {
            None
        };
        // A monitor may write between the reads and the insert. Waiting for the
        // write lock first avoids an immediate "database is locked" refusal.
        let tx = crate::history::immediate(&self.connection)?;
        let settings = presence.map(|(config, _)| config);
        let mut approval = self.approve_current(request, true, settings)?;
        let attempt = approval.attempt;
        let changed = tx.execute(
            "INSERT INTO approvals(run_id,attempt_id,revision,policy,operator) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(run_id,attempt_id) DO UPDATE SET revision=excluded.revision,
                policy=excluded.policy,operator=excluded.operator,recorded_at=CURRENT_TIMESTAMP WHERE ?6",
            params![run.get(),attempt,approval.tested.as_str(),approval.policy,approval.operator,proof.is_some()],
        )?;
        (approval.operator, approval.recorded_at) = tx.query_row(
            "SELECT operator,recorded_at FROM approvals WHERE run_id=?1 AND attempt_id=?2",
            (run.get(), attempt),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if let Some((row, config)) = proof {
            approval.proof = Some(row.save(&tx, &approval, config)?);
            tx.execute(
                "UPDATE run_coordination SET published_at=NULL WHERE run_id=?1",
                [run.get()],
            )?;
        } else {
            Check {
                store: self,
                run,
                settings,
            }
            .attach(&mut approval)?;
        }
        let publication = publish.then(|| self.prepare_publication(run)).transpose()?;
        crate::history::approval(&tx, &approval, changed)?;
        tx.commit()?;
        self.end_preview(run);
        Ok((approval, publication))
    }
}

pub(crate) fn validate_handoff<'a>(
    run: RunId,
    input: &'a ReviewInput<'_>,
) -> Result<BTreeSet<&'a str>, ApprovalError> {
    let handoff = input.handoff.details();
    if handoff.run_id != run.get() || input.policy.trim().is_empty() || input.gates.is_empty() {
        return Err(ApprovalError::Evidence);
    }
    verified_gates(handoff, input.gates)
}

pub(crate) fn verified_gates<'a>(
    handoff: &crate::handoff::Draft,
    gates: &'a [GateRecord],
) -> Result<BTreeSet<&'a str>, ApprovalError> {
    let expected: BTreeSet<_> = handoff
        .evidence
        .iter()
        .filter(|item| item.source == EvidenceSource::Runner)
        .map(|item| item.gate.as_str())
        .collect();
    let actual: BTreeSet<_> = gates.iter().map(|gate| gate.name.as_str()).collect();
    if expected != actual
        || actual.len() != gates.len()
        || !gates.iter().any(|gate| gate.outcome == GateOutcome::Passed)
        || handoff.evidence.iter().any(|item| {
            item.source == EvidenceSource::Runner
                && !gates
                    .iter()
                    .any(|gate| gate.name == item.gate && gate.outcome == item.outcome)
        })
        || gates.iter().any(|gate| {
            !matches!(gate.outcome, GateOutcome::Passed | GateOutcome::Skipped)
                || (gate.outcome == GateOutcome::Skipped) != gate.skipped.is_some()
                || gate.environment != handoff.environment
                || gate.revision != handoff.tested
        })
    {
        return Err(ApprovalError::Evidence);
    }

    Ok(gates
        .iter()
        .filter(|gate| gate.outcome == GateOutcome::Passed)
        .map(|gate| gate.name.as_str())
        .collect())
}

pub(crate) fn checked_review(
    scanner: Scanner<'_>,
    text: &str,
    decisions: Option<&[crate::context::Decision]>,
) -> Result<ReviewOutput, ApprovalError> {
    // Check decoded strings too. JSON escapes can split a credential in the wire format.
    scanner.check("review-details.json", text)?;
    let mut report: ReviewOutput = serde_json::from_str(text)?;
    if report.verdicts.is_some() {
        return Err(ApprovalError::Evidence);
    }
    scanner.check("review-details.json", &report.summary)?;
    for row in report.resolutions.iter().flatten() {
        scanner.check("review-details.json", &row.id)?;
    }
    for item in &mut report.findings {
        for field in [
            &item.category,
            &item.summary,
            &item.failure_scenario,
            &item.suggested_fix,
        ] {
            scanner.check("review-details.json", field)?;
        }
        if let Some(file) = &item.file {
            scanner.check("review-details.json", &file.to_string_lossy())?;
        }
        if let Some(selected) = decisions {
            item.check_citations(selected);
        }
    }
    Ok(report)
}

pub(crate) fn verify_checkout(checkout: &Path, revision: &str) -> Result<(), ApprovalError> {
    // Review receipts store only the tested revision. A Factory commit's parent is its base.
    let head = git::text(checkout, &["rev-list", "-1", "--parents", "HEAD"])?;
    let revisions: Vec<_> = head.split_ascii_whitespace().collect();
    if revisions.first() != Some(&revision) || !git::is_clean(checkout, &revisions)? {
        return Err(ApprovalError::Stale);
    }
    Ok(())
}

pub(crate) fn record_findings(
    tx: &rusqlite::Connection,
    attempt: i64,
    review: &Findings,
) -> rusqlite::Result<()> {
    for finding in &review.findings {
        if let Finding::Structured(finding) = finding {
            let details = &finding.details;
            tx.execute(
                "INSERT INTO review_findings
                 (attempt_id, id, severity, category, file, line, anchored, summary, failure_scenario, suggested_fix)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(attempt_id, id) DO NOTHING",
                params![attempt, finding.id, details.severity.as_str(), details.category,
                    details.file.as_deref().and_then(Path::to_str), details.line, finding.anchored,
                    details.summary, details.failure_scenario, details.suggested_fix],
            )?;
        }
    }
    Ok(())
}
