//! Integrate with DIT's versioned readiness output and native write commands.

use std::num::NonZeroU32;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

use serde::Deserialize;
use thiserror::Error;

use crate::run::RunId;
#[cfg(unix)]
use crate::{approval::Approval, store::Store};

#[cfg(unix)]
mod product;
#[cfg(unix)]
pub(crate) use product::{Candidate, Search};

pub enum Tracker<'a> {
    Registered(&'a str),
    Checkout(&'a Path),
    #[cfg(unix)]
    Shared(&'a crate::shared_dit::SharedTracker),
}

pub struct Claim {
    pub(crate) issue_id: String,
    pub(crate) actor: String,
}

#[derive(Clone, Copy)]
pub enum Disposition<'a> {
    NeedsInput(&'a str),
    ReadyForReview,
    PlanPending,
    NotReproduced,
    Failed,
    OwnerStopped,
}

impl Disposition<'_> {
    fn evidence(
        self,
        id: RunId,
        tested: Option<&crate::handoff::Revision>,
    ) -> (String, &'static str) {
        let (message, status) = match self {
            Self::ReadyForReview => ("is ready for review", "review"),
            Self::NeedsInput(message) => (message, "todo"),
            Self::NotReproduced => (
                "could not reproduce the fault. Please provide a failing example and exact reproduction steps. See the evidence in the run audit",
                "todo",
            ),
            Self::PlanPending => ("needs owner approval of the technical plan", "todo"),
            Self::OwnerStopped => ("was stopped by the owner", "todo"),
            Self::Failed => ("did not pass its required steps", "todo"),
        };
        let revision = tested.map_or_else(String::new, |value| {
            format!(" at tested revision {}", value.as_str())
        });
        let evidence = format!(
            "Factory run {} {message}{revision}. Inspect the local run history with `metaphor-factory run attempts {}`.",
            id.get(),
            id.get()
        );
        (evidence, status)
    }
}

#[derive(Debug, Error)]
pub enum DitError {
    #[cfg(unix)]
    #[error(transparent)]
    Secret(#[from] crate::secret_scan::ScanError),
    #[error("could not start the DIT CLI: {0}")]
    Execute(#[from] std::io::Error),
    #[error("DIT {command} failed: {status}")]
    Failed {
        command: &'static str,
        status: ExitStatus,
    },
    #[error("could not read DIT readiness metadata: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("DIT readiness metadata is unsupported or its index is not current")]
    Readiness,
    #[error("DIT issue #{0} is not currently available for a new claim")]
    NotReady(NonZeroU32),
    #[error("the requested path is not a standalone DIT checkout")]
    Checkout,
    #[cfg(unix)]
    #[error("DIT issue #{0} must be in review before it can be completed")]
    NotInReview(NonZeroU32),
    #[cfg(unix)]
    #[error("shared DIT Git operation failed: {0}")]
    SharedGit(&'static str),
    #[cfg(unix)]
    #[error("shared DIT remote is temporarily unavailable")]
    SharedUnavailable,
    #[cfg(unix)]
    #[error("DIT claim or result is no longer current")]
    StaleClaim,
    #[cfg(unix)]
    #[error("cannot read or save the local DIT review receipt: {0}")]
    Receipt(#[from] rusqlite::Error),
    #[cfg(unix)]
    #[error("could not lock DIT checkout: {0}")]
    MutationLock(#[from] crate::store::StoreError),
    #[error("DIT resolved a different issue identity")]
    IssueIdentity,
    #[cfg(unix)]
    #[error("cannot verify a unique DIT proposal from the issue marker")]
    Proposal,
    #[cfg(unix)]
    #[error("DIT acceptance criteria are incomplete or unavailable")]
    IncompleteCriteria,
    #[cfg(unix)]
    #[error("DIT acceptance criteria changed since execution. A new review is required.")]
    CriteriaChanged,
    #[cfg(unix)]
    #[error("DIT issue #{0} is already done without this approval receipt")]
    DifferentApproval(NonZeroU32),
    #[cfg(unix)]
    #[error(transparent)]
    Presence(anyhow::Error),
    #[error("could not start claimed issue: {start}. Releasing its claim also failed: {release}")]
    StartAndRelease {
        start: Box<Self>,
        release: Box<Self>,
    },
}

#[derive(Deserialize)]
struct Readiness {
    schema: String,
    version: u32,
    actor: String,
    index: Index,
    ready: Entries,
}

#[derive(Deserialize)]
struct Index {
    state: String,
}

#[derive(Deserialize)]
struct Entries {
    items: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    number: Option<NonZeroU32>,
    pickable: bool,
    status: String,
    locator: Locator,
}

#[derive(Deserialize)]
struct Locator {
    id: String,
}

#[cfg(unix)]
#[derive(Deserialize)]
struct IssueContext {
    schema: String,
    version: u32,
    issue: IssueIdentity,
    #[serde(default)]
    sections: serde_json::Value,
}

#[cfg(unix)]
#[derive(Deserialize)]
pub(crate) struct IssueIdentity {
    pub(crate) id: String,
    pub(crate) number: Option<NonZeroU32>,
    pub(crate) status: String,
    #[serde(default)]
    priority: serde_json::Value,
    #[serde(default)]
    labels: serde_json::Value,
    pub(crate) claim: Option<ClaimMetadata>,
}

#[cfg(unix)]
#[derive(Deserialize)]
pub(crate) struct ClaimMetadata {
    pub(crate) by: Option<String>,
    pub(crate) state: String,
}

impl Claim {
    #[cfg(unix)]
    pub(crate) fn issue_id(&self) -> &str {
        &self.issue_id
    }
}

impl Tracker<'_> {
    /// Read the issue detail produced by the native DIT CLI.
    ///
    /// # Errors
    /// Returns an error if DIT cannot read the issue.
    pub fn describe(&self, issue: NonZeroU32) -> Result<String, DitError> {
        let output = self.invoke(None, "issue", &["show", &format!("#{issue}")])?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// Check prerequisites, acquire a DIT claim and move the issue to `in_progress`.
    ///
    /// # Errors
    /// Returns an error if the issue is blocked, held, or the tracker command fails.
    pub fn begin(&self, issue: NonZeroU32) -> Result<Claim, DitError> {
        self.begin_bound(issue, None)
    }

    pub(crate) fn begin_bound(
        &self,
        issue: NonZeroU32,
        expected_id: Option<&str>,
    ) -> Result<Claim, DitError> {
        #[cfg(unix)]
        if let Self::Shared(shared) = self {
            return shared.begin(issue, expected_id);
        }
        #[cfg(unix)]
        let _mutation = self.lock_mutation()?;
        self.begin_as(issue, expected_id, None)
    }

    pub(crate) fn ready_issue(
        &self,
        issue: NonZeroU32,
        expected_id: Option<&str>,
        actor: Option<&str>,
    ) -> Result<Claim, DitError> {
        let output = self.invoke(actor, "ready", &["--format", "json", "--limit", "500"])?;
        let readiness: Readiness = serde_json::from_slice(&output)?;
        if readiness.schema != "dit.ready"
            || readiness.version != 1
            || readiness.index.state != "current"
            || readiness.actor.is_empty()
        {
            return Err(DitError::Readiness);
        }
        let selected = readiness
            .ready
            .items
            .into_iter()
            .find(|entry| entry.number == Some(issue) && entry.pickable && entry.status == "todo")
            .ok_or(DitError::NotReady(issue))?;
        let issue_id = selected.locator.id;
        if issue_id.len() != 26
            || !issue_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase())
        {
            return Err(DitError::Readiness);
        }
        if expected_id.is_some_and(|expected| expected != issue_id) {
            return Err(DitError::IssueIdentity);
        }
        Ok(Claim {
            issue_id,
            actor: readiness.actor,
        })
    }

    pub(crate) fn begin_as(
        &self,
        issue: NonZeroU32,
        expected_id: Option<&str>,
        actor: Option<&str>,
    ) -> Result<Claim, DitError> {
        let claim = self.ready_issue(issue, expected_id, actor)?;
        self.invoke(Some(&claim.actor), "claim", &[&claim.issue_id])?;
        if let Err(start) = self.status(&claim, "in_progress") {
            #[cfg(unix)]
            if crate::safety::check().is_err() {
                // The claim already exists. Keep the actor so restart can release it.
                return Ok(claim);
            }
            if let Err(release) = self.release(&claim) {
                return Err(DitError::StartAndRelease {
                    start: Box::new(start),
                    release: Box::new(release),
                });
            }
            return Err(start);
        }
        Ok(claim)
    }

    /// Link a run without granting completion or exposing provider output.
    ///
    /// # Errors
    /// Returns an error if evidence, status, or claim could not be recorded.
    pub fn record(
        &self,
        claim: &Claim,
        id: RunId,
        disposition: Disposition<'_>,
    ) -> Result<(), DitError> {
        self.record_with_revision(
            claim,
            id,
            disposition,
            None,
            #[cfg(unix)]
            None,
        )
    }

    pub(crate) fn record_with_revision(
        &self,
        claim: &Claim,
        id: RunId,
        disposition: Disposition<'_>,
        tested: Option<&crate::handoff::Revision>,
        #[cfg(unix)] local: Option<&Store>,
    ) -> Result<(), DitError> {
        #[cfg(unix)]
        let _mutation = self.lock_mutation()?;
        #[cfg(unix)]
        if local.is_some() {
            self.verify_local_claim_locked(claim)?;
        }
        let (evidence, status) = disposition.evidence(id, tested);
        self.invoke(
            Some(&claim.actor),
            "issue",
            &["comment", &claim.issue_id, &evidence],
        )?;
        #[cfg(unix)]
        if let (Some(store), Disposition::NeedsInput(_)) = (local, disposition) {
            Self::mark_question_posted(store, id)?;
        }
        #[cfg(unix)]
        if let (Some(store), Some(tested)) = (local, tested) {
            // A restart between the comment and the status change must not
            // post the comment again.
            self.save_review_receipt(store, &claim.issue_id, id, tested)?;
        }
        let result = self
            .status(claim, status)
            .and_then(|()| self.release(claim));
        #[cfg(unix)]
        if let (Some(store), Some(tested)) = (local, tested) {
            // The status and release can also change the history digest.
            self.save_review_receipt(store, &claim.issue_id, id, tested)?;
        }
        result
    }

    #[cfg(unix)]
    fn mark_question_posted(store: &Store, run: RunId) -> Result<(), DitError> {
        store.connection.execute(
            "UPDATE run_questions SET posted=1 WHERE run_id=?1 AND answer IS NULL",
            [run.get()],
        )?;
        store.connection.execute(
            "UPDATE instruction_reports SET posted=1 WHERE run_id=?1 AND question IS NOT NULL",
            [run.get()],
        )?;
        Ok(())
    }

    #[cfg(unix)]
    fn question_posted(&self, store: &Store, claim: &Claim, run: RunId) -> Result<bool, DitError> {
        let (posted, key): (bool, String) = store.connection.query_row(
            "SELECT posted,digest FROM run_questions WHERE run_id=?1 AND answer IS NULL
             UNION ALL SELECT posted,question FROM instruction_reports WHERE run_id=?1 AND question IS NOT NULL",
            [run.get()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if posted {
            return Ok(true);
        }
        // The runner could have stopped after DIT committed the comment.
        let history = self.invoke(None, "issue", &["show", &claim.issue_id])?;
        Ok(String::from_utf8_lossy(&history).contains(&format!("question {key}")))
    }

    #[cfg(unix)]
    fn history_digest(&self, issue: &str) -> Result<Vec<u8>, DitError> {
        use sha2::{Digest, Sha256};
        let history = self.invoke(None, "issue", &["show", issue])?;
        Ok(Sha256::digest(history).to_vec())
    }

    #[cfg(unix)]
    fn save_review_receipt(
        &self,
        store: &Store,
        issue: &str,
        run: RunId,
        tested: &crate::handoff::Revision,
    ) -> Result<(), DitError> {
        let changed = store.connection.execute(
            "INSERT INTO local_reviews(run_id,issue,revision,digest) VALUES (?1,?2,?3,?4)
             ON CONFLICT(run_id) DO UPDATE SET digest=excluded.digest
             WHERE issue=excluded.issue AND revision=excluded.revision",
            (
                run.get(),
                issue,
                tested.as_str(),
                self.history_digest(issue)?,
            ),
        )?;
        if changed == 0 {
            return Err(DitError::StaleClaim);
        }
        Ok(())
    }

    // DIT issue show has no authenticated event ID. Compare its complete
    // output under the mutation lock. A pasted line changes the digest.
    #[cfg(unix)]
    fn review_published(
        &self,
        store: &Store,
        issue: &str,
        run: RunId,
        tested: &crate::handoff::Revision,
    ) -> Result<bool, DitError> {
        use rusqlite::OptionalExtension;
        let saved: Option<Vec<u8>> = store
            .connection
            .query_row(
                "SELECT digest FROM local_reviews WHERE run_id=?1 AND issue=?2 AND revision=?3",
                (run.get(), issue, tested.as_str()),
                |row| row.get(0),
            )
            .optional()?;
        let Some(saved) = saved else { return Ok(false) };
        if self.history_digest(issue)? != saved {
            return Err(DitError::StaleClaim);
        }
        Ok(true)
    }

    // A stop can fall between comment, status and release. Resume only our own
    // last result and never release a claim belonging to another worker.
    #[cfg(unix)]
    pub(crate) fn resume_local(
        &self,
        store: &Store,
        claim: &Claim,
        run: RunId,
        tested: Option<&crate::handoff::Revision>,
        question: Option<&str>,
    ) -> Result<(), DitError> {
        let _mutation = self.lock_mutation()?;
        let disposition = if tested.is_some() {
            Disposition::ReadyForReview
        } else if let Some(comment) = question {
            Disposition::NeedsInput(comment)
        } else if store.not_reproduced(run)? {
            Disposition::NotReproduced
        } else {
            Disposition::OwnerStopped
        };
        let (evidence, status) = disposition.evidence(run, tested);
        let current = self.issue_context(&claim.issue_id)?;
        if current.id != claim.issue_id {
            return Err(DitError::StaleClaim);
        }
        let published = match tested {
            Some(revision) => self.review_published(store, &claim.issue_id, run, revision)?,
            None if question.is_some() => self.question_posted(store, claim, run)?,
            None => false,
        };
        let result = if current.status == status && (published || tested.is_none()) {
            match current.claim {
                Some(lease) if lease.by.as_deref() == Some(claim.actor.as_str()) => {
                    self.release(claim)
                }
                Some(lease) if lease.state == "live" => return Err(DitError::StaleClaim),
                _ => return Ok(()),
            }
        } else {
            self.verify_local_claim_locked(claim)?;
            if !published {
                self.invoke(
                    Some(&claim.actor),
                    "issue",
                    &["comment", &claim.issue_id, &evidence],
                )?;
                if let Some(revision) = tested {
                    self.save_review_receipt(store, &claim.issue_id, run, revision)?;
                } else if question.is_some() {
                    Self::mark_question_posted(store, run)?;
                }
            }
            self.status(claim, status)
                .and_then(|()| self.release(claim))
        };
        if let Some(revision) = tested {
            self.save_review_receipt(store, &claim.issue_id, run, revision)?;
        }
        result
    }

    #[cfg(unix)]
    pub(crate) fn verify_claim(&self, claim: &Claim) -> Result<(), DitError> {
        if let Self::Shared(shared) = self {
            return shared.verify_claim(claim);
        }
        let _mutation = self.lock_mutation()?;
        self.verify_local_claim_locked(claim)
    }

    #[cfg(unix)]
    fn verify_local_claim_locked(&self, claim: &Claim) -> Result<(), DitError> {
        let state = || {
            let current = self.issue_context(&claim.issue_id)?;
            if current.id != claim.issue_id || current.status != "in_progress" {
                return Err(DitError::StaleClaim);
            }
            current
                .claim
                .filter(|lease| lease.by.as_deref() == Some(claim.actor.as_str()))
                .map(|lease| lease.state)
                .ok_or(DitError::StaleClaim)
        };
        match state()?.as_str() {
            "live" => Ok(()),
            "stale" => {
                // DIT also checks the actor on renewal. A takeover outside the
                // Factory lock must never fall back to acquiring a new claim.
                self.invoke(Some(&claim.actor), "claim", &[&claim.issue_id, "--renew"])?;
                if state()? != "live" {
                    return Err(DitError::StaleClaim);
                }
                Ok(())
            }
            _ => Err(DitError::StaleClaim),
        }
    }

    #[cfg(unix)]
    pub(crate) fn record_result(
        &self,
        store: &Store,
        claim: &Claim,
        id: RunId,
        disposition: Disposition<'_>,
        tested: Option<&crate::handoff::Revision>,
    ) -> Result<(), DitError> {
        crate::history::return_issue(
            store,
            id,
            !matches!(disposition, Disposition::ReadyForReview),
            || match self {
                Self::Shared(shared) => shared.record(claim, id, disposition, tested),
                _ => self.record_with_revision(claim, id, disposition, tested, Some(store)),
            },
        )
    }

    // Completion runs after the claim was released. Only undo our own review.
    #[cfg(unix)]
    pub(crate) fn cancel_review(
        &self,
        store: &Store,
        issue: &str,
        run: RunId,
        tested: &crate::handoff::Revision,
        message: Option<&str>,
    ) -> Result<(), DitError> {
        crate::history::tracker(store, run, "tracker-return", || {
            if let Self::Shared(shared) = self {
                return shared.cancel_review(issue, run, tested, message);
            }
            let _mutation = self.lock_mutation()?;
            if !self.review_published(store, issue, run, tested)? {
                return Err(DitError::StaleClaim);
            }
            self.reset_review(issue, message, Some((store, run, tested)))
        })
    }

    // Caller has verified a local receipt under lock or a shared receipt
    // in the snapshot that will be published by fast-forward.
    #[cfg(unix)]
    pub(crate) fn reset_review(
        &self,
        issue: &str,
        message: Option<&str>,
        local: Option<(&Store, RunId, &crate::handoff::Revision)>,
    ) -> Result<(), DitError> {
        let current = self.issue_context(issue)?;
        if current.id != issue || current.claim.is_some_and(|lease| lease.state == "live") {
            return Err(DitError::StaleClaim);
        }
        if let Some(reason) = message {
            let posted = self.has_return_comment(issue, reason)?;
            if posted && current.status == "todo" {
                return Ok(());
            }
            if current.status != "review" {
                return Err(DitError::StaleClaim);
            }
            if !posted {
                let result = self.invoke(None, "issue", &["comment", issue, reason]);
                // The tracker can commit a comment and then lose the reply.
                if let Some((store, run, tested)) = local
                    && (result.is_ok() || self.has_return_comment(issue, reason)?)
                {
                    self.save_review_receipt(store, issue, run, tested)?;
                }
                result?;
            }
        } else if current.status != "review" {
            return Err(DitError::StaleClaim);
        }
        let result = self.invoke(None, "issue", &["set", issue, "status=todo"]);
        if message.is_some()
            && let Some((store, run, tested)) = local
        {
            self.save_review_receipt(store, issue, run, tested)?;
        }
        result?;
        Ok(())
    }

    #[cfg(unix)]
    fn has_return_comment(&self, issue: &str, reason: &str) -> Result<bool, DitError> {
        let history = self.invoke(None, "issue", &["show", issue])?;
        Ok(String::from_utf8_lossy(&history)
            .lines()
            .any(|line| line.trim() == reason))
    }

    /// Attach a verified human approval and complete a DIT issue in review.
    ///
    /// # Errors
    /// Returns an error if the issue is not in review or DIT cannot record the update.
    #[cfg(unix)]
    pub fn complete(
        &self,
        issue: NonZeroU32,
        approval: &Approval,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        let identity = self.issue_context(&format!("#{issue}"))?;
        self.publish_approval(issue, &identity.id, "legacy", approval, true, check)
    }

    /// Keep the local review receipt current for a possible integration return.
    /// # Errors
    /// Returns an error if ownership or publication cannot be verified.
    #[cfg(unix)]
    pub fn publish_run_approval(
        &self,
        issue: NonZeroU32,
        reference: &str,
        key: &str,
        approval: &Approval,
        complete: bool,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        let store = check.store;
        let recheck: bool = store.connection.query_row(
            r#"SELECT EXISTS(SELECT 1 FROM run_checkpoints WHERE run_id=?1 AND json_extract(inputs,'$."target moved"')=1)"#,
            [approval.run.get()],
            |r|r.get(0),
        )?;
        if !recheck || matches!(self, Self::Shared(_)) {
            return self.publish_approval(issue, reference, key, approval, complete, check);
        }
        let _mutation = self.lock_mutation()?;
        crate::history::publish(store, approval.run, complete, || {
            self.publish_local(issue, reference, key, approval, complete, check)?;
            self.save_review_receipt(store, reference, approval.run, &approval.tested)
        })
    }

    /// Publish one approval receipt to a stable DIT issue. Resume after a partial write.
    /// Without `complete`, the issue stays in review until its pull request is merged.
    ///
    /// # Errors
    /// Returns an error for another issue, an unrelated completion, or a DIT failure.
    #[cfg(unix)]
    pub fn publish_approval(
        &self,
        issue: NonZeroU32,
        reference: &str,
        key: &str,
        approval: &Approval,
        complete: bool,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        crate::history::publish(check.store, check.run, complete, || {
            self.post_approval(issue, reference, key, approval, complete, check)
        })
    }

    #[cfg(unix)]
    pub(crate) fn post_approval(
        &self,
        issue: NonZeroU32,
        reference: &str,
        key: &str,
        approval: &Approval,
        complete: bool,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        if let Self::Shared(shared) = self {
            return shared.publish_approval(issue, reference, key, approval, complete, check);
        }
        let _mutation = self.lock_mutation()?;
        self.publish_local(issue, reference, key, approval, complete, check)
    }

    #[cfg(unix)]
    fn publish_local(
        &self,
        issue: NonZeroU32,
        reference: &str,
        key: &str,
        approval: &Approval,
        complete: bool,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        let current = self.issue_context(reference)?;
        if current.id != reference || current.number != Some(issue) {
            return Err(DitError::IssueIdentity);
        }
        // Shared publication retries on a fresh checkout after a competing push.
        if !approval.criteria.is_empty() && self.criteria(issue, reference)? != approval.criteria {
            return Err(DitError::CriteriaChanged);
        }
        let mut evidence = format!(
            "Human approval by {} for Factory run {} at {}. Policy digest: {}. Factory receipt: {}.",
            approval.operator,
            approval.run.get(),
            approval.tested.as_str(),
            approval.policy,
            key
        );
        if let Some(details) = &approval.proof {
            details.comment(&mut evidence);
        }
        if let Some(reason) = &approval.reason {
            let text = reason.trim();
            let end = text
                .match_indices(['.', '!', '?'])
                .map(|(index, _)| index + 1)
                .find(|&index| text[index..].starts_with(char::is_whitespace))
                .unwrap_or(text.len());
            evidence.push_str(" Reason: ");
            evidence.push_str(&text[..end]);
            if !evidence.ends_with(['.', '!', '?']) {
                evidence.push('.');
            }
        }
        if !approval.skipped_gates.is_empty() {
            evidence.push_str(" Skipped gates — ");
            evidence.push_str(&approval.skipped_gates.join(", "));
            evidence.push('.');
        }
        if let Some(comment) = &approval.bugfix {
            evidence.push(' ');
            evidence.push_str(comment);
        }
        if !approval.accepted_findings.is_empty() {
            use std::fmt::Write as _;
            evidence.push_str(" Accepted findings by severity:");
            for (severity, count) in &approval.accepted_findings {
                // Writing into a String cannot fail.
                write!(evidence, " {severity}={count}").expect("String formatting is infallible");
            }
            evidence.push('.');
        }
        let output = self.invoke(None, "issue", &["show", reference])?;
        crate::history::comment(check.store, &mut evidence)?;
        let already_written = String::from_utf8_lossy(&output)
            .lines()
            .any(|line| crate::history::same_comment(line, &evidence));
        let verify = || check.publication(approval.tested.as_str(), Some(approval), reference);
        verify()?;
        if current.status == "done" {
            return if already_written {
                Ok(())
            } else {
                Err(DitError::DifferentApproval(issue))
            };
        }
        if current.status != "review" {
            return Err(DitError::NotInReview(issue));
        }
        if !already_written {
            self.invoke(None, "issue", &["comment", reference, &evidence])?;
        }
        if complete {
            verify()?;
            self.invoke(None, "issue", &["set", reference, "status=done"])?;
        }
        Ok(())
    }

    /// Publish the remotely verified pull request state to the original DIT issue.
    /// # Errors
    /// Returns an error when the issue identity or state is incompatible or publication fails.
    #[cfg(unix)]
    pub fn publish_integration(
        &self,
        issue: NonZeroU32,
        receipt: &crate::integration::IntegrationReceipt,
        complete: bool,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        crate::history::publish(check.store, check.run, complete, || {
            self.post_integration(issue, receipt, complete, check)
        })
    }

    #[cfg(unix)]
    pub(crate) fn post_integration(
        &self,
        issue: NonZeroU32,
        receipt: &crate::integration::IntegrationReceipt,
        complete: bool,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        if let Self::Shared(shared) = self {
            return shared.publish_integration(issue, receipt, complete, check);
        }
        let Some(pr) = &receipt.pull_request else {
            return Ok(());
        };
        let _mutation = self.lock_mutation()?;
        let current = self.issue_context(&receipt.issue)?;
        if current.id != receipt.issue || current.number != Some(issue) {
            return Err(DitError::IssueIdentity);
        }
        let mut evidence = format!(
            "Factory pull request {} for revision {} is {}.",
            pr.url,
            receipt.revision.as_str(),
            match pr.state {
                crate::integration::PullRequestState::Open => "open",
                crate::integration::PullRequestState::Closed => "closed",
                crate::integration::PullRequestState::Merged => "merged",
            }
        );
        crate::history::comment(check.store, &mut evidence)?;
        let output = self.invoke(None, "issue", &["show", &receipt.issue])?;
        let recorded = String::from_utf8_lossy(&output)
            .lines()
            .any(|line| crate::history::same_comment(line, &evidence));
        // After a recheck the delivered revision differs. The proof names the approved one.
        let verify = || check.publication(receipt.approved().as_str(), None, &receipt.issue);
        verify()?;
        if current.status == "done" && recorded {
            return Ok(());
        }
        if current.status != "review" {
            return Err(DitError::NotInReview(issue));
        }
        if !recorded {
            self.invoke(None, "issue", &["comment", &receipt.issue, &evidence])?;
        }
        if complete {
            verify()?;
            self.invoke(None, "issue", &["set", &receipt.issue, "status=done"])?;
        }
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn issue_context(&self, reference: &str) -> Result<IssueIdentity, DitError> {
        Ok(self.issue_page(reference, "0")?.issue)
    }

    #[cfg(unix)]
    fn issue_page(&self, reference: &str, budget: &str) -> Result<IssueContext, DitError> {
        let output = self.invoke(
            None,
            "ai",
            &["page", reference, "--format", "json", "--budget", budget],
        )?;
        let context: IssueContext = serde_json::from_slice(&output)?;
        if context.schema != "dit.issue-context" || context.version != 1 {
            return Err(DitError::IssueIdentity);
        }
        Ok(context)
    }

    #[cfg(unix)]
    pub(crate) fn criteria(
        &self,
        number: NonZeroU32,
        reference: &str,
    ) -> Result<crate::acceptance::Criteria, DitError> {
        if let Self::Shared(shared) = self {
            shared.refresh()?;
        }
        // Use the largest DIT page budget. A partial body could hide a requirement.
        let page = self.issue_page(reference, "20000")?;
        if page.issue.id != reference || page.issue.number != Some(number) {
            return Err(DitError::IssueIdentity);
        }
        let body = &page.sections["body"];
        let context = &page.sections["ai_context"];
        if body["availability"] != "complete"
            || (!context.is_null() && context["availability"] != "complete")
        {
            return Err(DitError::IncompleteCriteria);
        }
        let acceptance = match context["state"].as_str() {
            None if context.is_null() => Vec::new(),
            Some("absent") => Vec::new(),
            Some("present") => {
                serde_json::from_value::<Vec<String>>(context["content"]["acceptance"].clone())
                    .map_err(|_| DitError::IncompleteCriteria)?
            }
            _ => return Err(DitError::IncompleteCriteria),
        };
        Ok(crate::acceptance::extract(
            body["text"].as_str().ok_or(DitError::IncompleteCriteria)?,
            &acceptance,
        ))
    }

    /// Check a repair label against the bound issue before taking a claim.
    ///
    /// # Errors
    /// Returns an error if the current issue identity or its metadata cannot be read.
    #[cfg(unix)]
    pub fn has_repair_label(
        &self,
        number: NonZeroU32,
        reference: &str,
        label: &str,
    ) -> Result<bool, DitError> {
        if let Self::Shared(shared) = self {
            shared.refresh()?;
        }
        let current = self.issue_context(reference)?;
        if current.id != reference || current.number != Some(number) {
            return Err(DitError::IssueIdentity);
        }
        if current.status != "todo" {
            return Ok(false);
        }
        if let Some(labels) = current.labels.as_array() {
            return Ok(labels.iter().any(|item| item == label));
        }
        // Older pages omit labels. Only read the field in the issue header.
        let output = self.invoke(None, "issue", &["show", reference])?;
        let detail = std::str::from_utf8(&output).map_err(|_| DitError::IssueIdentity)?;
        Ok(detail
            .lines()
            .take_while(|line| !line.trim().is_empty())
            .take(5)
            .find_map(|line| line.trim_start().strip_prefix("labels:"))
            .is_some_and(|labels| labels.split(',').any(|item| item.trim() == label)))
    }

    /// Verify a priority exception against the current tracker snapshot.
    ///
    /// # Errors
    /// Returns an error for a missing or mismatched issue.
    #[cfg(unix)]
    pub fn is_p0(&self, number: NonZeroU32, reference: &str) -> Result<bool, DitError> {
        if let Self::Shared(shared) = self {
            shared.refresh()?;
        }
        let current = self.issue_context(reference)?;
        if current.id != reference || current.number != Some(number) {
            return Err(DitError::IssueIdentity);
        }
        Ok(current.priority == "p0" && current.status == "todo")
    }

    /// Resolve the stable issue identity without changing its status or claim.
    ///
    /// # Errors
    /// Returns an error if DIT cannot verify the issue number and identifier.
    #[cfg(unix)]
    pub fn issue_id(&self, number: NonZeroU32) -> Result<String, DitError> {
        let issue = self.issue_context(&format!("#{number}"))?;
        if issue.number != Some(number)
            || issue.id.len() != 26
            || !issue
                .id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase())
        {
            return Err(DitError::IssueIdentity);
        }
        Ok(issue.id)
    }

    /// Read the effective registered workspace name and checkout path from DIT.
    ///
    /// # Errors
    /// Returns an error if the active DIT workspace cannot be resolved.
    #[cfg(unix)]
    pub fn workspace_location(&self) -> Result<(String, PathBuf), DitError> {
        if let Self::Shared(shared) = self {
            return Ok((shared.name().to_owned(), shared.path().to_owned()));
        }
        let output = self.invoke(None, "workspace", &["current"])?;
        let text = std::str::from_utf8(&output).map_err(|_| DitError::Checkout)?;
        let (name, path) = text
            .trim_end_matches(['\r', '\n'])
            .split_once(' ')
            .ok_or(DitError::Checkout)?;
        let path = PathBuf::from(path.trim_start());
        if !path.is_absolute() || !path.join(".dit/config.yaml").is_file() {
            return Err(DitError::Checkout);
        }
        Ok((name.to_owned(), path))
    }

    // Keep the search and creation under the same checkout lock. If the process
    // stopped after DIT committed, the marker recovers the missing local receipt.
    #[cfg(unix)]
    pub(crate) fn propose(
        &self,
        store: &crate::store::Store,
        marker: &str,
        title: &str,
        body: &str,
    ) -> Result<String, DitError> {
        self.propose_task(store, marker, title, body, &[])
    }

    #[cfg(unix)]
    pub(crate) fn propose_task(
        &self,
        store: &Store,
        marker: &str,
        title: &str,
        body: &str,
        blocked_by: &[String],
    ) -> Result<String, DitError> {
        let scanner = crate::secret_scan::Scanner::default();
        scanner.check("DIT proposal title", title)?;
        scanner.check("DIT proposal body", body)?;
        let _mutation = self.lock_mutation()?;
        let output = self.invoke(None, "list", &[&format!("~ \"{marker}\"")])?;
        let listing = std::str::from_utf8(&output).map_err(|_| DitError::Proposal)?;
        let mut lines = listing.lines();
        let handle = match (lines.next(), lines.next(), lines.next()) {
            (Some("0 issues"), None, None) => {
                let created = self.invoke(
                    None,
                    "issue",
                    &["new", "--status", "backlog", "--body", body, title],
                )?;
                let now = crate::limits::clock(&store.connection)
                    .map_err(crate::store::StoreError::from)?;
                store
                    .created_issue(now)
                    .map_err(crate::store::StoreError::from)?;
                proposal_handle(std::str::from_utf8(&created).map_err(|_| DitError::Proposal)?)
            }
            (Some(hit), Some("1 issue"), None) => {
                let handle = proposal_handle(hit)?;
                let page = self.invoke(None, "issue", &["show", &handle])?;
                if !String::from_utf8_lossy(&page)
                    .lines()
                    .any(|line| line.trim() == marker)
                {
                    return Err(DitError::Proposal);
                }
                Ok(handle)
            }
            _ => Err(DitError::Proposal),
        }?;
        // Recover both writes before the caller saves its receipt.
        if !blocked_by.is_empty() {
            self.invoke(
                None,
                "issue",
                &[
                    "set",
                    &handle,
                    &format!("blocked_by={}", blocked_by.join(",")),
                ],
            )?;
        }
        Ok(handle)
    }

    #[cfg(unix)]
    pub(crate) fn lock_mutation(&self) -> Result<crate::store::LocalLease, DitError> {
        let path = match self {
            Self::Checkout(path) => (*path).to_owned(),
            Self::Registered(_) | Self::Shared(_) => self.workspace_location()?.1,
        };
        let git_dir = crate::worktree::common_directory(&path).map_err(|_| DitError::Checkout)?;
        Ok(crate::store::LocalLease::wait(
            &git_dir.join("metaphor-factory-dit.lock"),
        )?)
    }

    pub(crate) fn status(&self, claim: &Claim, status: &str) -> Result<(), DitError> {
        self.invoke(
            Some(&claim.actor),
            "issue",
            &["set", &claim.issue_id, &format!("status={status}")],
        )?;
        Ok(())
    }

    fn release(&self, claim: &Claim) -> Result<(), DitError> {
        self.invoke(Some(&claim.actor), "claim", &[&claim.issue_id, "--release"])?;
        Ok(())
    }

    pub(crate) fn invoke(
        &self,
        actor: Option<&str>,
        command: &'static str,
        args: &[&str],
    ) -> Result<Vec<u8>, DitError> {
        #[cfg(unix)]
        if command == "claim"
            || (command == "issue"
                && matches!(args.first().copied(), Some("comment" | "new" | "set")))
        {
            crate::safety::check()?;
        }
        #[cfg(unix)]
        if command == "issue"
            && let ["comment", _, body] = args
        {
            crate::secret_scan::Scanner::default().check("DIT comment", body)?;
        }
        let mut child = Command::new("dit");
        child
            .env_remove("DIT_WORKSPACE")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR");
        match self {
            Self::Registered(name) => {
                child.args(["-W", name]);
            }
            #[cfg(unix)]
            Self::Shared(shared) => {
                child.current_dir(shared.path());
            }
            Self::Checkout(path) => {
                if !path.join(".git").exists() || !path.join(".dit/config.yaml").is_file() {
                    return Err(DitError::Checkout);
                }
                child.current_dir(path);
            }
        }
        if let Some(actor) = actor {
            child.arg(format!("--me={actor}"));
        }
        // A tracker mutation is not a supervised process group. If the
        // runner dies in this window the operator must verify it stopped.
        #[cfg(unix)]
        let _mutation = if crate::safety::processes::tracking_run()
            && (command == "claim"
                || command == "issue" && matches!(args.first().copied(), Some("comment" | "set")))
        {
            crate::safety::processes::reserve()?
        } else {
            None
        };
        let output = child.arg(command).args(args).output()?;
        if !output.status.success() {
            return Err(DitError::Failed {
                command,
                status: output.status,
            });
        }
        Ok(output.stdout)
    }
}

#[cfg(unix)]
pub(crate) fn short_reference(id: &str) -> Option<String> {
    // DIT wiki links use the first seven random characters after the timestamp.
    (id.len() == 26
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()))
    .then(|| id[10..17].to_owned())
}

#[cfg(unix)]
pub(crate) fn proposal_handle(line: &str) -> Result<String, DitError> {
    let handle = line.split_whitespace().next().ok_or(DitError::Proposal)?;
    let numbered = handle
        .strip_prefix('#')
        .is_some_and(|n| n.parse::<NonZeroU32>().is_ok());
    let short = handle.len() == 7
        && handle
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase());
    if numbered || short {
        Ok(handle.to_owned())
    } else {
        Err(DitError::Proposal)
    }
}
