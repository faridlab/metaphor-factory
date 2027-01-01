use std::num::{NonZeroI64, NonZeroU32};
use std::str::FromStr;

use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RunError {
    #[error("run ID must be a positive integer")]
    Id,
    #[error(
        "tracker must contain 1–64 letters, digits, hyphens, underscores, or periods and start with a letter or digit"
    )]
    Tracker,
    #[error("unknown stored run status: {0}")]
    Status(String),
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(transparent)]
pub struct RunId(NonZeroI64);

impl RunId {
    pub(crate) fn new(value: i64) -> Result<Self, RunError> {
        NonZeroI64::new(value)
            .filter(|id| id.get().is_positive())
            .map(Self)
            .ok_or(RunError::Id)
    }

    #[must_use]
    pub fn get(self) -> i64 {
        self.0.get()
    }
}

impl FromStr for RunId {
    type Err = RunError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value.parse().map_err(|_| RunError::Id)?)
    }
}

#[derive(Debug, Serialize)]
pub struct TaskRef {
    tracker: String,
    issue: NonZeroU32,
}

impl TaskRef {
    /// Validate a tracker name and issue number.
    ///
    /// # Errors
    /// Returns an error if the tracker name is invalid.
    pub fn new(tracker: String, issue: NonZeroU32) -> Result<Self, RunError> {
        let mut chars = tracker.bytes();
        if tracker.len() > 64
            || !chars
                .next()
                .is_some_and(|first| first.is_ascii_alphanumeric())
            || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        {
            return Err(RunError::Tracker);
        }
        Ok(Self { tracker, issue })
    }

    #[must_use]
    pub fn tracker(&self) -> &str {
        &self.tracker
    }

    #[must_use]
    pub fn issue(&self) -> NonZeroU32 {
        self.issue
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Registered,
    Implementing,
    Checking,
    Reviewing,
    AwaitingApproval,
    ChangesRequired,
    Approved,
    Cancelling,
    Cancelled,
    Failed,
    ReportReady,
    NotReproduced,
    GateHeld,
    NeedsInput,
    TrackerHeld,
    Interrupted,
    Recovered,
}

impl RunStatus {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::Implementing => "implementing",
            Self::Checking => "checking",
            Self::Reviewing => "reviewing",
            Self::AwaitingApproval => "awaiting_approval",
            Self::ChangesRequired => "changes_required",
            Self::Approved => "approved",
            Self::Cancelling => "cancelling",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::NeedsInput => "needs_input",
            Self::ReportReady => "report_ready",
            Self::NotReproduced => "not_reproduced",
            Self::GateHeld => "gate_held",
            Self::TrackerHeld => "tracker_held",
            Self::Interrupted => "interrupted",
            Self::Recovered => "recovered",
        }
    }
}

impl FromStr for RunStatus {
    type Err = RunError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "registered" => Ok(Self::Registered),
            "implementing" => Ok(Self::Implementing),
            "checking" => Ok(Self::Checking),
            "reviewing" => Ok(Self::Reviewing),
            "awaiting_approval" => Ok(Self::AwaitingApproval),
            "changes_required" => Ok(Self::ChangesRequired),
            "approved" => Ok(Self::Approved),
            "cancelling" => Ok(Self::Cancelling),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            "needs_input" => Ok(Self::NeedsInput),
            "report_ready" => Ok(Self::ReportReady),
            "not_reproduced" => Ok(Self::NotReproduced),
            "gate_held" => Ok(Self::GateHeld),
            "tracker_held" => Ok(Self::TrackerHeld),
            "interrupted" => Ok(Self::Interrupted),
            "recovered" => Ok(Self::Recovered),
            other => Err(RunError::Status(other.to_owned())),
        }
    }
}

#[derive(Serialize)]
pub struct Run {
    pub id: RunId,
    pub task: TaskRef,
    pub status: RunStatus,
}
