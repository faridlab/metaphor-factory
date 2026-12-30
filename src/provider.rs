//! Interface between the runner and provider-specific CLI processes.

use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Implement,
    Review,
}

impl Role {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Implement => "implement",
            Self::Review => "review",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthStatus {
    ReportedAvailable,
    ReportedUnavailable,
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub version: String,
    pub roles: Vec<Role>,
    pub authentication: AuthStatus,
}

impl Capabilities {
    /// Check whether this installation supports the requested role.
    ///
    /// # Errors
    /// Returns an error for unsupported roles or reported missing authentication.
    pub fn require(&self, role: Role) -> Result<(), ProviderError> {
        if !self.roles.contains(&role) {
            return Err(ProviderError::UnsupportedRole(role));
        }
        if self.authentication == AuthStatus::ReportedUnavailable {
            return Err(ProviderError::AuthenticationUnavailable);
        }
        Ok(())
    }
}

pub struct Request<'a> {
    pub role: Role,
    pub checkout: &'a Path,
    pub prompt: &'a str,
}

pub struct Invocation {
    pub command: Command,
    pub stdin: Vec<u8>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Started { session: String },
    Progress,
    Completed { output: String },
    Failed,
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("provider executable {name} is unavailable: {source}")]
    Unavailable {
        name: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("could not identify the installed {0} provider")]
    ProbeFailed(&'static str),
    #[error("provider does not support role {0:?}")]
    UnsupportedRole(Role),
    #[error("provider reports that authentication is unavailable")]
    AuthenticationUnavailable,
    #[error("malformed provider event: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("missing or invalid provider event field: {0}")]
    InvalidField(&'static str),
    #[error("provider output did not follow the expected event order")]
    EventOrder,
    #[error("provider process failed or reported failure")]
    Failed,
    #[error("provider exited without a completion event")]
    Incomplete,
}

pub trait Adapter {
    /// Report installation capabilities and any available authentication status.
    ///
    /// # Errors
    /// Returns an error if the provider is unavailable or its probe cannot be read.
    fn probe(&self) -> Result<Capabilities, ProviderError>;

    /// Build an invocation confined to the capabilities and requested role.
    ///
    /// # Errors
    /// Returns an error if this installation cannot perform the requested role.
    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError>;

    /// Normalize a provider event. Unknown event types can be returned as `None`.
    ///
    /// # Errors
    /// Returns an error for malformed events or invalid required event fields.
    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError>;
}

#[derive(Debug, Default)]
pub enum Stream {
    #[default]
    Waiting,
    Running {
        session: String,
    },
    Completed {
        session: String,
        output: String,
    },
    Failed,
}

pub struct Completion {
    pub session: String,
    pub output: String,
}

impl Stream {
    /// Apply a normalized event to the current stream.
    ///
    /// # Errors
    /// Returns an error for empty session IDs or transitions out of order.
    pub fn apply(&mut self, event: Event) -> Result<(), ProviderError> {
        match (&*self, event) {
            (Self::Waiting, Event::Started { session }) if !session.trim().is_empty() => {
                *self = Self::Running { session };
            }
            (Self::Running { .. }, Event::Progress) => {}
            (Self::Running { .. }, Event::Completed { output }) => {
                let Self::Running { session } = std::mem::take(self) else {
                    return Err(ProviderError::EventOrder);
                };
                *self = Self::Completed { session, output };
            }
            (Self::Waiting | Self::Running { .. }, Event::Failed) => *self = Self::Failed,
            _ => return Err(ProviderError::EventOrder),
        }
        Ok(())
    }

    /// Accept completion only when the provider event and child exit both succeeded.
    ///
    /// # Errors
    /// Returns an error for a failed process or missing completion event.
    pub fn finish(self, exit_success: bool) -> Result<Completion, ProviderError> {
        if !exit_success {
            return Err(ProviderError::Failed);
        }
        match self {
            Self::Completed { session, output } => Ok(Completion { session, output }),
            Self::Failed => Err(ProviderError::Failed),
            Self::Waiting | Self::Running { .. } => Err(ProviderError::Incomplete),
        }
    }
}
