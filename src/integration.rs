//! Publish a single approved revision through an operator-selected integration policy.
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    approval::{ApprovalError, verify_checkout},
    git::{self, GitError},
    handoff::{Handoff, Revision},
    run::RunId,
    secret_scan::{ScanError, Scanner},
    spaces::contracts,
    store::{Store, StoreError},
};

pub(crate) mod moved;
pub use moved::{Options, TargetMoved};

pub(crate) const PULL_REQUEST_REQUIRED: &str = "pull_request_required";

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    LocalBranch,
    Push,
    PullRequest,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationPolicy {
    pub mode: Mode,
    pub target: String,
    pub branch_prefix: String,
    pub remote: Option<String>,
    pub approved_push_url: Option<String>,
    pub repository: Option<String>,
    #[serde(default)]
    pub complete_on_merge: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_moved: Option<TargetMoved>,
}

#[derive(Debug, Error)]
pub enum IntegrationError {
    #[error("{0}")]
    Recheck(String),
    #[error("{message}")]
    Retry {
        message: String,
        error: anyhow::Error,
    },
    #[error(transparent)]
    Secret(#[from] ScanError),
    #[error("run has no current approval for its integration policy")]
    Approval,
    #[error(
        "DIT approval publication is incomplete. Repeat run approve without --complete-issue, then retry run integrate"
    )]
    Unpublished,
    #[error(
        "integration-required.json does not match the reviewed policy. Restore the original marker before approving"
    )]
    InvalidMarker,
    #[error("cannot read integration-required.json: {0}")]
    ReadMarker(#[source] std::io::Error),
    #[error("run has no matching integration policy")]
    Policy,
    #[error("integration target or generated branch is invalid")]
    Branch,
    #[error("the integration remote does not match the approved push URL")]
    Remote,
    #[error("the integration branch or pull request points to a different revision")]
    Conflict,
    #[error(
        "GitHub did not return one matching pull request; retry to reconcile before creating another"
    )]
    PullRequest,
    #[error("GitHub CLI operation failed; retry the integration")]
    GitHub,
    #[error("integration evidence is missing or does not match the approved revision")]
    Evidence,
    #[error(transparent)]
    ApprovalState(#[from] ApprovalError),
    #[error(transparent)]
    SharedReview(#[from] crate::dit::DitError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error("integration files or subprocesses: {0}")]
    Io(#[from] std::io::Error),
    #[error("integration JSON: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Deserialize, Serialize)]
pub struct IntegrationReceipt {
    pub branch: String,
    pub revision: Revision,
    pub pull_request: Option<PullRequest>,
    pub issue: String,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub(crate) recheck: Option<moved::Proof>,
}

impl IntegrationReceipt {
    pub(crate) fn approved(&self) -> &Revision {
        self.recheck
            .as_ref()
            .map_or(&self.revision, |p| &p.approved_revision)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub number: u64,
    pub url: String,
    pub state: PullRequestState,
    head_ref_oid: String,
    head_ref_name: String,
    base_ref_name: String,
    is_cross_repository: bool,
    #[serde(skip_serializing)]
    merge_commit: Option<MergeCommit>,
    #[serde(skip_serializing)]
    merged_at: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}

#[derive(Deserialize)]
struct MergeCommit {
    oid: Revision,
}

#[derive(Clone)]
struct ApprovedRun {
    contracts: Option<contracts::Prepared>,
    account: crate::spaces::Account,
    explain: bool,
    attempt: i64,
    revision: Revision,
    worktree: PathBuf,
    issue: String,
}

impl Store {
    /// Check the approval route against the review while holding the workflow lock.
    ///
    /// # Errors
    /// Returns an error when the review is missing or its pull request marker cannot be verified.
    pub fn integration_required(
        &self,
        run: RunId,
        artifacts: &Path,
    ) -> Result<bool, IntegrationError> {
        let (digest, required): (String, bool) = self
            .connection
            .query_row(
                "SELECT r.policy, EXISTS (
                 SELECT 1 FROM attempt_events e WHERE e.attempt_id = r.attempt_id AND e.name = ?2
             ) FROM reviews r WHERE r.run_id = ?1",
                params![run.get(), PULL_REQUEST_REQUIRED],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(ApprovalError::MissingReview)?;
        // Older pull request reviews have the marker but no corresponding attempt event.
        let path = artifacts.join("integration-required.json");
        // A dangling symlink is an unreadable marker, not an absent one.
        match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(required),
            Err(error) => return Err(IntegrationError::ReadMarker(error)),
        }
        let bytes = fs::read(path).map_err(IntegrationError::ReadMarker)?;
        let marker: String =
            serde_json::from_slice(&bytes).map_err(|_| IntegrationError::InvalidMarker)?;
        if marker != digest {
            return Err(IntegrationError::InvalidMarker);
        }
        Ok(true)
    }

    fn approved_integration(
        &self,
        run: RunId,
        policy_digest: &str,
        policy: &IntegrationPolicy,
    ) -> Result<ApprovedRun, IntegrationError> {
        self.ensure_current(run)?;
        let (revision, worktree, issue, published, attempt): (String, PathBuf, String, bool, i64) =
            self.connection
                .query_row(
                    "SELECT r.revision, r.worktree, c.issue_id,
                    c.publication_key IS NOT NULL AND c.published_at IS NOT NULL, r.attempt_id
             FROM reviews r
             JOIN approvals a ON a.run_id = r.run_id AND a.attempt_id = r.attempt_id
                AND a.revision = r.revision AND a.policy = r.policy
             JOIN run_coordination c ON c.run_id = r.run_id
             WHERE r.run_id = ?1 AND r.policy = ?2 AND c.issue_id IS NOT NULL
               AND r.attempt_id = (SELECT MAX(id) FROM attempts WHERE run_id = ?1)",
                    params![run.get(), policy_digest],
                    |row| {
                        Ok((
                            row.get(0)?,
                            PathBuf::from(row.get::<_, String>(1)?),
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()?
                .ok_or(IntegrationError::Approval)?;
        if (policy.mode == Mode::PullRequest || policy.target_moved.is_some()) && !published {
            return Err(IntegrationError::Unpublished);
        }
        verify_checkout(&worktree, &revision)?;
        let account = crate::spaces::Account::for_run(self, run).map_err(moved::retry)?;
        let revision = revision
            .try_into()
            .map_err(|_| IntegrationError::Evidence)?;
        Ok(ApprovedRun {
            account,
            explain: self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM run_explanations WHERE attempt_id=?1)",
                [attempt],
                |row| row.get(0),
            )?,
            attempt,
            contracts: contracts::prepare(self, run, attempt, &worktree, &revision).map_err(|error| {
                moved::retry(error.context(
                    "Cannot check contracts. Check the approved base and revision, then repeat run integrate or changeset integrate for a change set",
                ))
            })?,
            revision,
            worktree,
            issue,
        })
    }

    /// Publish the exact current approval. The caller serializes integration with the workflow lock.
    /// This wrapper applies no presence requirement. The command line uses
    /// `integrate_with_options` with the operator settings.
    /// # Errors
    /// Returns an error for stale approvals, unsafe refs, mismatched destinations or failed publication.
    pub fn integrate(
        &self,
        run: RunId,
        execution_policy: &crate::workflow::Policy,
        artifacts: &Path,
    ) -> Result<IntegrationReceipt, IntegrationError> {
        self.integrate_with_tracker(run, execution_policy, artifacts, None, None)
    }

    /// Verify shared review ownership against the exact approval used for delivery.
    /// The caller holds the workflow lock until publication finishes.
    ///
    /// # Errors
    /// Returns an error if the review is stale or delivery fails.
    pub fn integrate_with_tracker(
        &self,
        run: RunId,
        execution_policy: &crate::workflow::Policy,
        artifacts: &Path,
        shared: Option<&crate::shared_dit::SharedTracker>,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<IntegrationReceipt, IntegrationError> {
        let tracker = shared.map(crate::dit::Tracker::Shared);
        self.integrate_with_options(
            run,
            execution_policy,
            artifacts,
            Options {
                tracker: tracker.as_ref(),
                ..Options::default()
            },
            settings,
        )
    }

    /// Check that the approval for this revision still carries the proof the operator requires.
    pub(crate) fn approval_proof(
        &self,
        run: RunId,
        approved: &Revision,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<(), IntegrationError> {
        self.check_presence(run, approved.as_str(), settings)
            .map_err(ApprovalError::Presence)?;
        Ok(())
    }

    fn deliver(
        &self,
        run: RunId,
        execution_policy: &crate::workflow::Policy,
        artifacts: &Path,
        approved: ApprovedRun,
        mut proof: Option<moved::Proof>,
        (settings, step): (
            Option<&crate::presence::Settings>,
            Option<&crate::change_set::Delivery<'_>>,
        ),
    ) -> Result<IntegrationReceipt, IntegrationError> {
        let (policy, digest) = execution_policy
            .integration()
            .ok_or(IntegrationError::Policy)?;
        // The delivered revision can differ from the approved one after a recheck.
        // The proof always belongs to the approved revision.
        let reviewed = approved.revision.clone();
        let verify = || self.approval_proof(run, &reviewed, settings);
        let delivery = proof.as_ref().map(|record| record.delivery(&approved));
        let branch = policy.branch(run, delivery.as_ref().unwrap_or(&approved))?;
        let scanner = execution_policy.scanner(self.state_dir()?);
        if policy.mode != Mode::LocalBranch {
            self.scan_revisions(run, &approved, delivery.as_ref(), scanner, artifacts)?;
        }
        let body = if policy.mode == Mode::PullRequest {
            let mut body = pull_request_body(
                artifacts,
                run,
                &approved,
                digest,
                &self.review_criteria(run)?,
            )?;
            self.disclose_review(run, approved.attempt, &mut body)?;
            if let Some(record) = &proof {
                record.append(&mut body);
            }
            scanner.check("pull request", &body)?;
            Some(body)
        } else {
            None
        };
        let approved = delivery.unwrap_or(approved);
        // Scans, remote lookups and pushes can each take a long time.
        verify()?;
        if let Some(record) = &mut proof {
            record.merge(self, run, policy, &approved, step.is_some(), verify)?;
        }
        let destination = if policy.mode == Mode::LocalBranch {
            None
        } else {
            Some(policy.destination(&approved.worktree, &approved.account)?)
        };
        let reference = format!("refs/heads/{branch}");
        let existing = if policy.mode == Mode::PullRequest {
            policy.lookup(&approved, &branch)?
        } else {
            None
        };
        if step.is_some_and(|delivery| delivery.reconcile) && existing.is_none() {
            return Err(IntegrationError::PullRequest);
        }
        if proof.as_ref().is_some_and(|p| {
            p.published_pr.is_some() && p.published_pr != existing.as_ref().map(|pr| pr.number)
        }) {
            return Err(IntegrationError::PullRequest);
        }
        verify()?;
        let delivery = crate::history::Delivery::new(self, run, approved.revision.as_str());
        delivery.record("local-branch", || {
            create_local_branch(&approved, &reference)
        })?;
        let pull_request = if existing.is_some() {
            existing
        } else {
            if let Some(destination) = destination {
                crate::safety::check()?;
                delivery.record("branch-push", || {
                    push_branch(&approved, destination, &reference, verify)
                })?;
            }
            body.map(|body| {
                delivery.record("pull-request", || {
                    policy.create_pull_request(&approved, &branch, &body, verify)
                })
            })
            .transpose()?
        };
        if let Some(pr) = pull_request
            .as_ref()
            .filter(|pr| matches!(pr.state, PullRequestState::Merged))
        {
            self.record_merged_pr(&approved, pr, proof.as_mut())?;
        }
        let receipt = IntegrationReceipt {
            branch,
            revision: approved.revision,
            issue: approved.issue,
            pull_request,
            recheck: proof,
        };
        receipt.save(
            artifacts,
            self,
            approved.contracts.as_ref(),
            policy.mode,
            step,
        )
    }

    fn scan_revisions(
        &self,
        run: RunId,
        approved: &ApprovedRun,
        delivery: Option<&ApprovedRun>,
        scanner: Scanner<'_>,
        artifacts: &Path,
    ) -> Result<(), IntegrationError> {
        let rounds = self
            .attempts(run)?
            .last()
            .and_then(|attempt| attempt.round)
            .unwrap_or(1);
        scan_delivery(approved, rounds, scanner, artifacts)?;
        if let Some(final_run) = delivery
            && final_run.revision != approved.revision
        {
            scan_delivery(final_run, rounds, scanner, artifacts)?;
        }
        Ok(())
    }

    fn disclose_review(
        &self,
        run: RunId,
        attempt: i64,
        body: &mut String,
    ) -> Result<(), IntegrationError> {
        if let Some(notice) = crate::audit::same_adapter_review(&self.connection, attempt)? {
            body.push_str("\n\n");
            body.push_str(&safe_markdown(&notice));
        }
        for change in crate::workflow::fallback::switches(&self.connection, run)? {
            body.push_str("\n\n");
            body.push_str(&safe_markdown(&format!(
                "Provider switch for {}",
                change.summary()
            )));
        }
        Ok(())
    }

    fn record_merged_pr(
        &self,
        approved: &ApprovedRun,
        pr: &PullRequest,
        proof: Option<&mut moved::Proof>,
    ) -> Result<(), IntegrationError> {
        if let Some(record) = proof {
            record.record_pull_request(self, approved.attempt)?;
        }
        if approved.explain {
            self.connection.execute(
                "UPDATE run_explanations SET merged_at=coalesce(unixepoch(?2),unixepoch()),merge_revision=?3
                 WHERE attempt_id=?1 AND merged_at IS NULL",
                params![
                    approved.attempt,
                    pr.merged_at,
                    pr.merge_commit.as_ref().map(|commit| commit.oid.as_str())
                ],
            )?;
        }
        Ok(())
    }
}

impl IntegrationReceipt {
    fn delivery(&self, mode: Mode) -> Option<&'static str> {
        if let Some(pr) = &self.pull_request {
            return (!matches!(pr.state, PullRequestState::Closed)).then_some("pull_request");
        }
        Some(
            if self.branch.is_empty() || self.recheck.as_ref().is_some_and(|proof| proof.merged) {
                "target"
            } else if mode == Mode::LocalBranch {
                "local_branch"
            } else {
                "branch"
            },
        )
    }

    fn save(
        self,
        artifacts: &Path,
        store: &Store,
        check: Option<&contracts::Prepared>,
        mode: Mode,
        step: Option<&crate::change_set::Delivery<'_>>,
    ) -> Result<Self, IntegrationError> {
        if let Some(check) = check
            && let Some(kind) = self.delivery(mode)
        {
            check.record(store, kind).map_err(|error| {
                let retry = step.map_or_else(
                    || "repeat run integrate".to_owned(),
                    |part| format!("repeat changeset integrate {}", part.name),
                );
                let message = format!(
                    "Delivery succeeded but Factory could not record contract checks. Resolve the database error and {retry}: {error:#}"
                );
                IntegrationError::Retry { message, error }
            })?;
        }
        let mut file = tempfile::NamedTempFile::new_in(artifacts)?;
        serde_json::to_writer_pretty(file.as_file_mut(), &self)?;
        file.as_file().sync_all()?;
        file.persist(artifacts.join("integration.json"))
            .map_err(|error| error.error)?;
        Ok(self)
    }
}

pub(crate) fn valid_repository(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, name)| {
        [owner, name].iter().all(|part| {
            !part.is_empty()
                && !part.starts_with(['-', '.'])
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
    })
}

impl IntegrationPolicy {
    /// Reject settings that could never publish, before a run spends work on this policy.
    pub(crate) fn validate(&self, gates: &[crate::gates::Gate]) -> Result<(), IntegrationError> {
        if let Some(settings) = &self.target_moved {
            settings.validate(self.mode, gates)?;
        }
        if !self.branch_prefix.starts_with("factory/")
            || self.target.is_empty()
            || self.target.starts_with('-')
            || self.target.starts_with("factory/")
        {
            return Err(IntegrationError::Branch);
        }
        // A prefix may end in a slash. Check it with the same kind of suffix as a real branch.
        let branch = format!("{}1-0", self.branch_prefix);
        for name in [&self.target, &branch] {
            let checked = git::output(Path::new("."), &["check-ref-format", "--branch", name])
                .map_err(|_| IntegrationError::Branch)?;
            // Git can expand a previous checkout shorthand. Only accept literal names.
            if checked.strip_suffix(b"\n") != Some(name.as_bytes()) {
                return Err(IntegrationError::Branch);
            }
        }
        if self.mode != Mode::LocalBranch {
            self.approved_destination()?;
        }
        Ok(())
    }

    fn branch(&self, run: RunId, approved: &ApprovedRun) -> Result<String, IntegrationError> {
        let branch = format!(
            "{}{}-{}",
            self.branch_prefix,
            run.get(),
            approved.revision.as_str()
        );
        for name in [&self.target, &branch] {
            git::output(
                &approved.worktree,
                &["check-ref-format", &format!("refs/heads/{name}")],
            )?;
        }
        Ok(branch)
    }

    fn approved_destination(&self) -> Result<(&str, &str), IntegrationError> {
        let remote = self
            .remote
            .as_deref()
            .filter(|name| !name.is_empty() && !name.starts_with('-'))
            .ok_or(IntegrationError::Remote)?;
        let expected = self
            .approved_push_url
            .as_deref()
            .filter(|url| {
                url.starts_with('/')
                    || url.starts_with("https://github.com/")
                    || url.starts_with("git@github.com:")
            })
            .ok_or(IntegrationError::Remote)?;
        if self.mode == Mode::PullRequest {
            let repository = self.repository()?;
            if !expected.starts_with('/')
                && [
                    format!("https://github.com/{repository}"),
                    format!("https://github.com/{repository}.git"),
                    format!("git@github.com:{repository}.git"),
                ]
                .iter()
                .all(|url| url != expected)
            {
                return Err(IntegrationError::Remote);
            }
        }
        Ok((remote, expected))
    }

    pub(crate) fn destination(
        &self,
        cwd: &Path,
        account: &crate::spaces::Account,
    ) -> Result<&str, IntegrationError> {
        let (remote, expected) = self.approved_destination()?;
        let actual = account
            .remote_text(
                cwd,
                expected,
                &["remote", "get-url", "--push", "--all", remote],
            )
            .map_err(remote_error)?;
        if actual.trim_end_matches(['\r', '\n']) != expected {
            return Err(IntegrationError::Remote);
        }
        Ok(expected)
    }

    fn repository(&self) -> Result<&str, IntegrationError> {
        self.repository
            .as_deref()
            .filter(|repo| valid_repository(repo))
            .ok_or(IntegrationError::Policy)
    }

    fn create_pull_request(
        &self,
        approved: &ApprovedRun,
        branch: &str,
        body: &str,
        verify: impl FnOnce() -> Result<(), IntegrationError>,
    ) -> Result<PullRequest, IntegrationError> {
        let title = git::text(
            &approved.worktree,
            &["show", "-s", "--format=%s", approved.revision.as_str()],
        )?;
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(body.as_bytes())?;
        let body_path = file.path().to_str().ok_or(IntegrationError::Evidence)?;
        verify()?;
        let created = gh(
            &approved.account,
            &approved.worktree,
            &[
                "pr",
                "create",
                "--repo",
                self.repository()?,
                "--base",
                &self.target,
                "--head",
                branch,
                "--title",
                title.trim(),
                "--body-file",
                body_path,
            ],
        );
        // A failed response may have followed a successful create. Always reconcile the exact head.
        if let Some(existing) = self.lookup(approved, branch)? {
            return Ok(existing);
        }
        created?;
        Err(IntegrationError::PullRequest)
    }

    fn lookup(
        &self,
        approved: &ApprovedRun,
        branch: &str,
    ) -> Result<Option<PullRequest>, IntegrationError> {
        let repository = self.repository()?;
        let bytes = gh(
            &approved.account,
            &approved.worktree,
            &[
                "pr",
                "list",
                "--repo",
                repository,
                "--head",
                branch,
                "--base",
                &self.target,
                "--state",
                "all",
                "--json",
                if approved.explain {
                    "number,url,state,headRefOid,headRefName,baseRefName,isCrossRepository,mergeCommit,mergedAt"
                } else {
                    "number,url,state,headRefOid,headRefName,baseRefName,isCrossRepository"
                },
            ],
        )?;
        let mut results: Vec<PullRequest> = serde_json::from_slice(&bytes)?;
        if results.len() > 1 {
            return Err(IntegrationError::PullRequest);
        }
        let Some(pr) = results.pop() else {
            return Ok(None);
        };
        if pr.is_cross_repository
            || pr.head_ref_name != branch
            || pr.base_ref_name != self.target
            || pr.head_ref_oid != approved.revision.as_str()
            || pr.url != format!("https://github.com/{repository}/pull/{}", pr.number)
            || pr.number == 0
        {
            return Err(IntegrationError::Conflict);
        }
        Ok(Some(pr))
    }
}

fn create_local_branch(approved: &ApprovedRun, reference: &str) -> Result<(), IntegrationError> {
    let current = git::text(
        &approved.worktree,
        &["for-each-ref", "--format=%(objectname)", reference],
    )?;
    if current.trim_end() == approved.revision.as_str() {
        return Ok(());
    }
    if !current.is_empty() {
        return Err(IntegrationError::Conflict);
    }
    let zero = "0".repeat(approved.revision.as_str().len());
    git::output(
        &approved.worktree,
        &["update-ref", reference, approved.revision.as_str(), &zero],
    )?;
    Ok(())
}

// Every implementation round makes one commit, even for a no-op repair.
// Scan each one because Git also sends changes undone in a later round.
fn scan_delivery(
    approved: &ApprovedRun,
    rounds: u8,
    scanner: Scanner<'_>,
    artifacts: &Path,
) -> Result<(), IntegrationError> {
    let patch = git::output(
        &approved.worktree,
        &[
            "log",
            "--first-parent",
            &format!("--max-count={rounds}"),
            "--format=%B",
            "-p",
            "--text",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            approved.revision.as_str(),
            "--",
        ],
    )?;
    if let Err(error) = scanner.patch(&String::from_utf8_lossy(&patch)) {
        error.incident(artifacts, approved.revision.as_str())?;
        return Err(error.into());
    }
    Ok(())
}

fn remote_error(error: anyhow::Error) -> IntegrationError {
    error
        .downcast::<GitError>()
        .map_or_else(moved::retry, IntegrationError::Git)
}

fn push_branch(
    approved: &ApprovedRun,
    destination: &str,
    reference: &str,
    verify: impl FnOnce() -> Result<(), IntegrationError>,
) -> Result<(), IntegrationError> {
    let cwd = &approved.worktree;
    let remote = approved
        .account
        .remote_text(
            cwd,
            destination,
            &["ls-remote", "--refs", "--", destination, reference],
        )
        .map_err(remote_error)?;
    let expected = format!("{}\t{reference}", approved.revision.as_str());
    if remote.trim_end() == expected {
        return Ok(());
    }
    if !remote.is_empty() {
        return Err(IntegrationError::Conflict);
    }
    let refspec = format!("{}:{reference}", approved.revision.as_str());
    verify()?;
    crate::safety::check()?;
    approved
        .account
        .remote_text(
            cwd,
            destination,
            &[
                "push",
                "--no-follow-tags",
                "--no-recurse-submodules",
                "--",
                destination,
                &refspec,
            ],
        )
        .map_err(remote_error)?;
    Ok(())
}

fn gh(
    account: &crate::spaces::Account,
    cwd: &Path,
    args: &[&str],
) -> Result<Vec<u8>, IntegrationError> {
    crate::safety::check()?;
    let mut command = Command::new("gh");
    account.gh(&mut command).map_err(remote_error)?;
    let output = command
        .current_dir(cwd)
        .env("GH_PROMPT_DISABLED", "1")
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(IntegrationError::GitHub);
    }
    Ok(output.stdout)
}

#[derive(Deserialize)]
struct CheckAssessment {
    changed_existing_tests: Vec<PathBuf>,
}

fn pull_request_body(
    artifacts: &Path,
    run: RunId,
    approved: &ApprovedRun,
    digest: &str,
    criteria: &std::collections::BTreeMap<String, crate::review::Criterion>,
) -> Result<String, IntegrationError> {
    let validated = Handoff::decode(&fs::read(artifacts.join("handoff.json"))?)
        .map_err(|_| IntegrationError::Evidence)?;
    let handoff = validated.details();
    if handoff.run_id != run.get() || handoff.tested != approved.revision {
        return Err(IntegrationError::Evidence);
    }
    let assessment: CheckAssessment =
        serde_json::from_slice(&fs::read(artifacts.join("check-assessment.json"))?)?;
    let mut lines = vec![
        format!("DIT task {} · Factory run {}", approved.issue, run.get()),
        format!(
            "Reviewed and approved revision `{}`.",
            approved.revision.as_str()
        ),
        format!("Policy digest `{digest}`."),
        String::from("## Gate evidence"),
    ];
    for gate in &handoff.evidence {
        if gate.outcome == crate::handoff::GateOutcome::Passed {
            lines.push(format!("- {} passed", safe_markdown(&gate.gate)));
        } else if gate.outcome == crate::handoff::GateOutcome::Skipped {
            lines.push(format!("- {} skipped", safe_markdown(&gate.gate)));
        }
    }
    if !criteria.is_empty() {
        let mut table = vec![
            String::from("| Criterion ID | Acceptance criterion | Evidence |"),
            String::from("| --- | --- | --- |"),
        ];
        for (id, criterion) in criteria {
            // Delivery requires approval, so every unproven row has an owner decision.
            let suffix = if matches!(criterion.evidence, crate::review::Proof::NotProven {}) {
                " (accepted)"
            } else {
                ""
            };
            table.push(format!(
                "| {} | {} | {}{suffix} |",
                safe_markdown(id),
                safe_markdown(&criterion.text),
                safe_markdown(&criterion.evidence_label())
            ));
        }
        lines.push(String::from("## Acceptance criteria"));
        lines.push(table.join("\n"));
    }
    lines.push(String::from("## Changed existing tests"));
    if assessment.changed_existing_tests.is_empty() {
        lines.push(String::from("None recorded by the check assessment."));
    }
    for path in assessment.changed_existing_tests {
        lines.push(format!("- {}", safe_markdown(&path.to_string_lossy())));
    }
    Ok(lines.join("\n\n"))
}

fn safe_markdown(text: &str) -> String {
    text.chars()
        .flat_map(|ch| {
            if ch.is_control() {
                [Some(' '), None]
            } else if matches!(
                ch,
                '<' | '>' | '@' | '[' | ']' | '\\' | '`' | '*' | '_' | '|'
            ) {
                [Some('\\'), Some(ch)]
            } else {
                [Some(ch), None]
            }
        })
        .flatten()
        .collect()
}
