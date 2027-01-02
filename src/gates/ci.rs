//! Read-only GitHub Actions evidence. Never include server messages in a gate log.
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{ExecutionError, Gate, GateError, GateFailure, GateRecord, Revision, verify_revision};
use crate::{git, integration::valid_repository, workflow::digest};

mod client;
mod github;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(skip)]
    pub(crate) account: crate::spaces::Account,
    provider: String,
    repository: String,
    pub(super) workflow: String,
    #[serde(default)]
    event: Event,
    job: String,
    required_conclusion: String,
    workflow_sha256: String,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    #[default]
    Push,
    WorkflowDispatch,
    PullRequest,
}

impl Event {
    fn name(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::WorkflowDispatch => "workflow_dispatch",
            Self::PullRequest => "pull_request",
        }
    }

    fn scope(self) -> Option<&'static str> {
        match self {
            Self::Push | Self::WorkflowDispatch => None,
            Self::PullRequest => Some(
                "A pull request result covers the merge with the base branch at the time of the run. It cannot establish that the exact head commit passed on its own. The workflow hash covers only the file at the tested commit.",
            ),
        }
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Waiting,
    Failed,
    Unavailable,
    Outdated,
    Passed,
}

#[derive(Deserialize, Serialize)]
pub struct Receipt {
    state: State,
    waited: bool,
    provider: String,
    repository: String,
    commit: String,
    workflow: String,
    event: Event,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    workflow_sha256: Option<String>,
    expected_sha256: String,
    job: String,
    required_conclusion: String,
    selection: String,
    run_id: Option<u64>,
    attempt: Option<u32>,
    job_id: Option<u64>,
    url: Option<String>,
    conclusion: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
}

impl Receipt {
    fn select(&mut self, id: u64, attempt: u32) {
        self.run_id = Some(id);
        self.attempt = Some(attempt);
        self.job_id = None;
        self.url = None;
        self.conclusion = None;
        self.started_at = None;
        self.completed_at = None;
    }

    fn expected_url(&self) -> Option<String> {
        let (run, job) = (self.run_id?, self.job_id?);
        (valid_repository(&self.repository) && run > 0 && job > 0).then(|| {
            format!(
                "https://github.com/{}/actions/runs/{run}/job/{job}",
                self.repository
            )
        })
    }

    /// Validate the link again when displaying a saved receipt.
    #[must_use]
    pub fn job_url(&self) -> Option<&str> {
        let url = self.url.as_deref()?;
        (self.expected_url().as_deref() == Some(url)).then_some(url)
    }

    #[must_use]
    pub fn scope(&self) -> Option<&'static str> {
        self.event.scope()
    }

    #[must_use]
    pub fn state(&self) -> &'static str {
        match self.state {
            State::Waiting => "waiting",
            State::Failed => "failed",
            State::Unavailable => "unavailable",
            State::Outdated => "outdated",
            State::Passed => "passed",
        }
    }
}

enum Problem {
    Execution(ExecutionError),
    Connection,
    Missing,
    UnknownCommit,
    Invalid,
    Mismatch,
}

impl From<ExecutionError> for Problem {
    fn from(error: ExecutionError) -> Self {
        Self::Execution(error)
    }
}

impl Policy {
    pub(super) fn scan(&self, scanner: super::Scanner<'_>) -> Result<(), GateError> {
        for value in [&self.repository, &self.workflow, &self.job] {
            scanner.check("ci gate", value)?;
        }
        Ok(())
    }

    pub(super) fn validate(&self) -> Result<(), GateError> {
        let file = self
            .workflow
            .strip_prefix(".github/workflows/")
            .unwrap_or_default();
        if self.provider != "github"
            || !valid_repository(&self.repository)
            || file.contains(['/', '\\'])
            || file.chars().any(char::is_control)
            || !matches!(
                Path::new(file).extension().and_then(|s| s.to_str()),
                Some("yml" | "yaml")
            )
            || self.job.trim().is_empty()
            || self.job.chars().any(char::is_control)
            || self.required_conclusion != "success"
            || self.workflow_sha256.len() != 64
            || !self
                .workflow_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(GateError::CiPolicy);
        }
        Ok(())
    }

    // Pin the head's blob without checkout filters, replacement refs or symlinks.
    // A pull request's merge can contain a different workflow.
    fn hash(&self, root: &Path, revision: &Revision) -> Result<Option<String>, GateError> {
        let entry = git::text(
            root,
            &[
                "--no-replace-objects",
                "ls-tree",
                "-l",
                revision.as_str(),
                "--",
                &self.workflow,
            ],
        )?;
        let mut fields = entry.split_ascii_whitespace();
        if !matches!(fields.next(), Some("100644" | "100755")) || fields.next() != Some("blob") {
            return Ok(None);
        }
        let Some(id) = fields.next() else {
            return Ok(None);
        };
        if fields
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .is_none_or(|n| n > 1024 * 1024)
        {
            return Ok(None);
        }
        let bytes = git::output(root, &["--no-replace-objects", "cat-file", "blob", id])?;
        Ok(Some(digest(&bytes)))
    }

    fn receipt(&self, revision: &Revision, hash: Option<String>) -> Receipt {
        Receipt {
            state: State::Waiting,
            waited: false,
            provider: self.provider.clone(),
            repository: self.repository.clone(),
            commit: revision.as_str().to_owned(),
            workflow: self.workflow.clone(),
            event: self.event,
            scope: self.event.scope().map(str::to_owned),
            workflow_sha256: hash,
            expected_sha256: self.workflow_sha256.clone(),
            job: self.job.clone(),
            required_conclusion: self.required_conclusion.clone(),
            selection: "newest_attempt".into(),
            run_id: None,
            attempt: None,
            job_id: None,
            url: None,
            conclusion: None,
            started_at: None,
            completed_at: None,
        }
    }

    pub(super) fn run(
        &self,
        gate: &Gate,
        root: &Path,
        revision: &Revision,
        environment: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<GateRecord, GateError> {
        gate.validate_definition()?;
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let started = millis(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        );
        let mut client = client::Client::new(timeout, cancel, &self.account);
        let mut receipt = self.receipt(revision, self.hash(root, revision)?);
        let (mut state, mut failure, mut message) = if receipt.workflow_sha256.as_ref()
            == Some(&self.workflow_sha256)
        {
            outcome(self.poll(&mut client, &mut receipt))?
        } else {
            (
                State::Outdated,
                Some(GateFailure::StaleRevision),
                "Workflow missing or changed. Have the owner review the committed file and approve its SHA-256 in the policy.",
            )
        };
        if failure != Some(GateFailure::Cancelled) {
            match verify_revision(root, revision) {
                Err(GateError::StaleRevision) => {
                    state = State::Outdated;
                    failure = Some(GateFailure::StaleRevision);
                    message = "The local revision changed while checking GitHub.";
                }
                result => result?,
            }
        }
        receipt.state = state;
        let mut record = GateRecord::built_in(
            gate.name(),
            revision,
            environment,
            started,
            millis(client.start.elapsed()),
            failure,
            if failure == Some(GateFailure::TimedOut) {
                format!("{message} Expected event {}.", self.event.name())
            } else {
                message.into()
            },
        );
        record.ci = Some(Box::new(receipt));
        Ok(record)
    }
}

fn outcome(
    result: Result<State, Problem>,
) -> Result<(State, Option<GateFailure>, &'static str), GateError> {
    let unavailable = |reason, message| (State::Unavailable, Some(reason), message);
    Ok(match result {
        Ok(State::Passed) => (State::Passed, None, "GitHub job passed."),
        Ok(State::Failed) => (
            State::Failed,
            Some(GateFailure::Ci),
            "GitHub job did not meet the required conclusion.",
        ),
        Err(Problem::Mismatch) => (
            State::Outdated,
            Some(GateFailure::StaleRevision),
            "GitHub evidence does not match the repository, commit, workflow or job.",
        ),
        Err(Problem::UnknownCommit) => unavailable(
            GateFailure::RequiredCheckMissing,
            "GitHub cannot find the tested commit. Check repository access and publish the exact commit through your approved process before retrying.",
        ),
        Err(Problem::Missing) => unavailable(
            GateFailure::RequiredCheckMissing,
            "GitHub did not return the required job.",
        ),
        Err(Problem::Execution(error @ ExecutionError::Cleanup { .. })) => return Err(error.into()),
        Err(Problem::Execution(ExecutionError::Cancelled)) => {
            unavailable(GateFailure::Cancelled, "GitHub check cancelled.")
        }
        Err(Problem::Execution(ExecutionError::TimedOut)) => {
            unavailable(GateFailure::TimedOut, "Timed out waiting for GitHub.")
        }
        Err(Problem::Connection | Problem::Execution(_)) => unavailable(
            GateFailure::Execution,
            "GitHub unavailable. Check gh sign-in, repository access and network connectivity.",
        ),
        Err(Problem::Invalid) | Ok(_) => unavailable(
            GateFailure::InvalidReport,
            "Invalid GitHub Actions response.",
        ),
    })
}
