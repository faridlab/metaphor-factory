//! Coordinate DIT writes through fast-forward updates from a fresh remote snapshot.

use std::fs;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::approval::Approval;
use crate::dit::{Claim, Disposition, DitError, IssueIdentity, Tracker};
use crate::handoff::Revision;
use crate::run::RunId;
use crate::supervisor::{self, Capture};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SharedConfig {
    pub remote: String,
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renew_interval_seconds: Option<NonZeroU16>,
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    actor: String,
    #[serde(default)]
    run_id: Option<i64>,
    tested: Option<Revision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed_run: Option<i64>,
}

pub struct SharedTracker {
    account: crate::spaces::Account,
    directory: TempDir,
    config: SharedConfig,
    name: String,
    actor: String,
    run_id: RunId,
    interrupt: Arc<AtomicBool>,
}

impl SharedTracker {
    /// Prepare a private, disposable checkout for a queued run.
    ///
    /// # Errors
    /// Returns an error when the checkout or remote configuration is invalid.
    pub fn open(
        account: crate::spaces::Account,
        config: SharedConfig,
        name: String,
        actor: String,
        run_id: RunId,
    ) -> Result<Self, DitError> {
        let checkout = Self {
            account,
            directory: tempfile::tempdir()?,
            config,
            name,
            actor,
            run_id,
            interrupt: Arc::new(AtomicBool::new(false)),
        };
        checkout.git("init", &["init", "--quiet"])?;
        let branch = checkout.branch_ref();
        checkout.git("validate branch", &["check-ref-format", &branch])?;
        Ok(checkout)
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }

    pub(crate) fn begin(
        &self,
        issue: NonZeroU32,
        identity: Option<&str>,
    ) -> Result<Claim, DitError> {
        let reference = identity.ok_or(DitError::IssueIdentity)?;
        for attempt in 0..3 {
            self.refresh().map_err(|error| match error {
                DitError::SharedGit("fetch") if attempt == 0 => DitError::SharedUnavailable,
                other => other,
            })?;
            let snapshot = Tracker::Checkout(self.path());
            let current = snapshot.issue_context(reference)?;
            if current.id != reference || current.number != Some(issue) {
                return Err(DitError::IssueIdentity);
            }
            let claim = Claim {
                issue_id: current.id,
                actor: self.actor.clone(),
            };
            if current.status == "in_progress"
                && let Some(lease) = current.claim
            {
                if lease.state == "live" && lease.by.as_deref() == Some(self.actor.as_str()) {
                    self.require_receipt(reference, false)?;
                    return Ok(claim);
                }
                if lease.state == "stale"
                    && lease.by.is_some_and(|actor| actor.starts_with("factory-"))
                {
                    snapshot.status(&claim, "todo")?;
                }
            }
            let claim = snapshot.begin_as(issue, identity, Some(&self.actor))?;
            self.save_receipt(&claim.issue_id, None, None)?;
            if self.push().is_ok() {
                return Ok(claim);
            }
        }
        Err(DitError::SharedGit("claim publication"))
    }

    pub(crate) fn with_renewal<T>(
        &self,
        claim: &Claim,
        cancel: &AtomicBool,
        run: impl FnOnce(&AtomicBool) -> T,
    ) -> Result<T, DitError> {
        let seconds = self
            .config
            .renew_interval_seconds
            .map_or(30, NonZeroU16::get);
        let interval = Duration::from_secs(u64::from(seconds));
        let (finish, stop) = mpsc::channel::<()>();
        let interrupt = Arc::new(AtomicBool::new(false));
        // A queue pass may share its cancellation flag across several runs.
        let local = AtomicBool::new(cancel.load(Ordering::Relaxed));
        let active = &local;
        let mut lost = false;
        let result = thread::scope(|scope| {
            let (done, wait) = mpsc::channel::<()>();
            scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    wait.recv_timeout(Duration::from_millis(25))
                {
                    if cancel.load(Ordering::Relaxed) {
                        active.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            });
            let lost = &mut lost;
            let control = crate::safety::current();
            let renewal_interrupt = Arc::clone(&interrupt);
            scope.spawn(move || {
                let _scope = crate::safety::install(control);
                let mut renewal = None;
                while matches!(
                    stop.recv_timeout(interval),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    if cancel.load(Ordering::Relaxed) || crate::safety::check().is_err() {
                        break;
                    }
                    if renewal.is_none() {
                        renewal = Self::open(
                            self.account.clone(),
                            self.config.clone(),
                            self.name.clone(),
                            self.actor.clone(),
                            self.run_id,
                        )
                        .ok()
                        .map(|mut tracker| {
                            tracker.interrupt = Arc::clone(&renewal_interrupt);
                            tracker
                        });
                    }
                    if let Some(tracker) = &renewal
                        && matches!(tracker.renew(claim), Err(DitError::StaleClaim))
                    {
                        *lost = true;
                        active.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            });
            let result = run(active);
            drop(done);
            interrupt.store(true, Ordering::Relaxed);
            drop(finish);
            result
        });
        if lost {
            Err(DitError::StaleClaim)
        } else {
            Ok(result)
        }
    }

    pub(crate) fn verify_claim(&self, claim: &Claim) -> Result<(), DitError> {
        self.refresh()?;
        self.require_receipt(&claim.issue_id, false)?;
        self.check_live_claim(&Tracker::Checkout(self.path()).issue_context(&claim.issue_id)?)
    }

    fn renew(&self, claim: &Claim) -> Result<(), DitError> {
        self.update(|snapshot| {
            self.require_receipt(&claim.issue_id, false)?;
            self.check_live_claim(&snapshot.issue_context(&claim.issue_id)?)?;
            snapshot.invoke(Some(&self.actor), "claim", &[&claim.issue_id, "--renew"])?;
            Ok(())
        })
    }

    fn check_live_claim(&self, current: &IssueIdentity) -> Result<(), DitError> {
        if current.status != "in_progress"
            || current.claim.as_ref().is_none_or(|lease| {
                lease.state != "live" || lease.by.as_deref() != Some(self.actor.as_str())
            })
        {
            return Err(DitError::StaleClaim);
        }
        Ok(())
    }

    pub(crate) fn record(
        &self,
        claim: &Claim,
        run: RunId,
        disposition: Disposition<'_>,
        tested: Option<&Revision>,
    ) -> Result<(), DitError> {
        if run.get() != self.run_id.get() {
            return Err(DitError::StaleClaim);
        }
        self.update(|snapshot| {
            let receipt = self.require_receipt(&claim.issue_id, disposition.is_reviewed())?;
            let current = snapshot.issue_context(&claim.issue_id)?;
            let failed_run = (!disposition.is_reviewed()).then_some(run.get());
            if failed_run.is_some() && receipt.failed_run == failed_run && current.status == "todo"
            {
                return Ok(());
            }
            if disposition.is_reviewed()
                && receipt.tested.as_ref() == tested
                && tested.is_some()
                && current.status == "review"
            {
                return Ok(());
            }
            self.check_live_claim(&current)?;
            snapshot.record_with_revision(claim, run, disposition, tested, None)?;
            self.save_receipt(&claim.issue_id, tested, failed_run)
        })
    }

    pub(crate) fn cancel_review(
        &self,
        issue: &str,
        run: RunId,
        tested: &Revision,
        message: Option<&str>,
    ) -> Result<(), DitError> {
        self.update(|snapshot| {
            let receipt = self.require_receipt(issue, false)?;
            if message.is_some()
                && receipt.failed_run == Some(run.get())
                && snapshot.issue_context(issue)?.status == "todo"
            {
                return Ok(());
            }
            if receipt.tested.as_ref() != Some(tested) || self.run_id.get() != run.get() {
                return Err(DitError::StaleClaim);
            }
            snapshot.reset_review(issue, message, None)?;
            self.save_receipt(issue, None, Some(run.get()))
        })
    }

    pub(crate) fn resume_result(
        &self,
        issue: String,
        run: RunId,
        tested: Option<&Revision>,
        disposition: Disposition<'_>,
    ) -> Result<(), DitError> {
        let claim = Claim {
            issue_id: issue,
            actor: self.actor.clone(),
        };
        self.record(&claim, run, disposition, tested)
    }

    /// Check that the exact queued run still owns the remote review before approving it.
    ///
    /// # Errors
    /// Returns an error if DIT cannot confirm the current review.
    pub fn verify_approval(&self, issue: NonZeroU32, revision: &Revision) -> Result<(), DitError> {
        self.refresh()?;
        let snapshot = Tracker::Checkout(self.path());
        let id = snapshot.issue_id(issue)?;
        self.require_review(&snapshot, &id, revision)
    }

    pub(crate) fn publish_approval(
        &self,
        issue: NonZeroU32,
        reference: &str,
        key: &str,
        approval: &Approval,
        complete: bool,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        self.update_checked(
            |snapshot| {
                self.require_review(snapshot, reference, &approval.tested)?;
                snapshot.post_approval(issue, reference, key, approval, complete, check)
            },
            || check.publication(approval.tested.as_str(), Some(approval), reference),
        )
    }

    fn require_review(
        &self,
        snapshot: &Tracker<'_>,
        reference: &str,
        tested: &Revision,
    ) -> Result<(), DitError> {
        let receipt = self.require_receipt(reference, true)?;
        let current = snapshot.issue_context(reference)?;
        if receipt.tested.as_ref() != Some(tested)
            || !matches!(current.status.as_str(), "review" | "done")
        {
            return Err(DitError::StaleClaim);
        }
        Ok(())
    }

    fn require_receipt(&self, issue: &str, allow_legacy_review: bool) -> Result<Receipt, DitError> {
        let file = self.path().join(receipt_path(issue)?);
        let bytes = fs::read(file).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                DitError::StaleClaim
            } else {
                error.into()
            }
        })?;
        let receipt: Receipt = serde_json::from_slice(&bytes)?;
        // Older receipts can still publish a review, but cannot authorize a failure or renewal.
        let same_run = receipt
            .run_id
            .map_or(allow_legacy_review, |id| id == self.run_id.get());
        if receipt.actor != self.actor || !same_run {
            return Err(DitError::StaleClaim);
        }
        Ok(receipt)
    }

    fn save_receipt(
        &self,
        issue: &str,
        tested: Option<&Revision>,
        failed_run: Option<i64>,
    ) -> Result<(), DitError> {
        let relative = receipt_path(issue)?;
        let file = self.path().join(&relative);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let receipt = Receipt {
            actor: self.actor.clone(),
            run_id: Some(self.run_id.get()),
            tested: tested.cloned(),
            failed_run,
        };
        fs::write(&file, serde_json::to_vec(&receipt)?)?;
        let relative = relative.to_str().ok_or(DitError::IssueIdentity)?;
        self.git("stage receipt", &["add", "--", relative])?;
        let diff = self.git("inspect receipt", &["diff", "--cached", "--name-only"])?;
        if !diff.stdout.is_empty() {
            self.git(
                "commit receipt",
                &[
                    "-c",
                    "user.name=Metaphor Factory",
                    "-c",
                    "user.email=factory@metaphor.invalid",
                    "commit",
                    "--quiet",
                    "-m",
                    "Record Factory DIT lease evidence",
                ],
            )?;
        }
        Ok(())
    }

    pub(crate) fn publish_integration(
        &self,
        issue: NonZeroU32,
        receipt: &crate::integration::IntegrationReceipt,
        complete: bool,
        check: crate::presence::Check<'_>,
    ) -> Result<(), DitError> {
        self.update_checked(
            |snapshot| {
                self.require_review(snapshot, &receipt.issue, receipt.approved())?;
                snapshot.post_integration(issue, receipt, complete, check)
            },
            || check.publication(receipt.approved().as_str(), None, &receipt.issue),
        )
    }

    pub(crate) fn update<T>(
        &self,
        operation: impl Fn(&Tracker<'_>) -> Result<T, DitError>,
    ) -> Result<T, DitError> {
        self.update_checked(operation, || Ok(()))
    }

    fn update_checked<T>(
        &self,
        operation: impl Fn(&Tracker<'_>) -> Result<T, DitError>,
        before_push: impl Fn() -> Result<(), DitError>,
    ) -> Result<T, DitError> {
        for _ in 0..3 {
            let previous = self.refresh()?;
            let result = operation(&Tracker::Checkout(self.path()))?;
            if self.git("read revision", &["rev-parse", "HEAD"])?.stdout == previous {
                return Ok(result);
            }
            // Changes to the private checkout are only published by this push.
            before_push()?;
            if self.push().is_ok() {
                return Ok(result);
            }
        }
        Err(DitError::SharedGit("publish"))
    }

    fn branch_ref(&self) -> String {
        format!("refs/heads/{}", self.config.branch)
    }

    pub(crate) fn refresh(&self) -> Result<Vec<u8>, DitError> {
        let reference = self.branch_ref();
        self.git(
            "fetch",
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--",
                &self.config.remote,
                &reference,
            ],
        )?;
        self.git(
            "checkout",
            &["checkout", "--quiet", "--detach", "--force", "FETCH_HEAD"],
        )?;
        Ok(self.git("read revision", &["rev-parse", "HEAD"])?.stdout)
    }

    fn push(&self) -> Result<(), DitError> {
        crate::safety::check()?;
        let refspec = format!("HEAD:{}", self.branch_ref());
        self.git(
            "publish",
            &["push", "--quiet", "--", &self.config.remote, &refspec],
        )?;
        Ok(())
    }

    fn git(&self, action: &'static str, args: &[&str]) -> Result<Capture, DitError> {
        let remote = matches!(args.first().copied(), Some("fetch" | "push"));
        if remote {
            self.account
                .git_remote(self.path(), &self.config.remote)
                .map_err(|_| {
                    DitError::SharedGit(
                        "private remote requires local Git or HTTPS github.com \
                         with private gh file sign-in",
                    )
                })?;
        }
        let command = crate::git::guarded(
            || {
                let mut command = if remote {
                    self.account.git_command(self.path(), &self.config.remote)
                } else {
                    crate::git::command(self.path())
                };
                command.env("GIT_TERMINAL_PROMPT", "0");
                command
            },
            args,
        )
        .map_err(|_| DitError::SharedGit(action))?;
        let output = supervisor::capture(command, Duration::from_secs(25), &self.interrupt)
            .map_err(|_| DitError::SharedGit(action))?;
        if !output.status.success() {
            return Err(DitError::SharedGit(action));
        }
        Ok(output)
    }
}

fn receipt_path(issue: &str) -> Result<PathBuf, DitError> {
    if issue.len() != 26
        || !issue
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase())
    {
        return Err(DitError::IssueIdentity);
    }
    Ok(Path::new(".dit/factory").join(format!("{issue}.json")))
}
