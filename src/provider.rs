//! Interface between the runner and provider-specific CLI processes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[cfg(unix)]
use crate::supervisor::{self, Capture, ExecutionError};
#[cfg(not(unix))]
use std::process::Output as Capture;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model_policy::{ModelSelection, Provider};

pub(crate) fn host_environment_key(key: &str) -> bool {
    const HOST_KEYS: &[&str] = &[
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TERM",
        "TMP",
        "TEMP",
        "TMPDIR",
        "LANG",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "SYSTEMROOT",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "PATHEXT",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "NODE_EXTRA_CA_CERTS",
    ];
    HOST_KEYS.contains(&key) || key.starts_with("LC_")
}

pub(crate) fn provider_process(program: &str, provider_keys: &[&str]) -> Command {
    const PROXY_KEYS: &[&str] = &[
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ];
    let allowed = std::env::vars_os().filter(|(key, _)| {
        key.to_str().is_some_and(|key| {
            host_environment_key(key) || provider_keys.contains(&key) || PROXY_KEYS.contains(&key)
        })
    });
    let mut command = Command::new(program);
    command.env_clear().envs(allowed);
    command
}

#[derive(Clone, Default)]
pub(crate) enum ProviderExecution {
    #[default]
    Host,
    #[cfg(unix)]
    Isolated(crate::isolation::Worker),
}

impl ProviderExecution {
    pub(crate) fn command(&self, command: Command, role: Role) -> Result<Command, ProviderError> {
        match self {
            Self::Host => Ok(command),
            #[cfg(unix)]
            Self::Isolated(worker) => {
                use crate::isolation::MountAccess;
                let access = if role == Role::Implement {
                    MountAccess::ReadWrite
                } else {
                    MountAccess::ReadOnly
                };
                Ok(worker.command(&command, command.get_current_dir(), access)?)
            }
        }
    }

    pub(crate) fn probe(
        &self,
        mut command: Command,
        args: &[&str],
        role: Role,
        name: &'static str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Capture, ProviderError> {
        command.args(args);
        let command = self.command(command, role)?;
        #[cfg(unix)]
        {
            supervisor::capture(command, timeout.min(Duration::from_secs(30)), cancel).map_err(
                |error| match error {
                    ExecutionError::Io(source) => ProviderError::Unavailable { name, source },
                    other => ProviderError::ProbeExecution(Box::new(other)),
                },
            )
        }
        #[cfg(not(unix))]
        {
            let _ = (timeout, cancel);
            let mut command = command;
            command
                .output()
                .map_err(|source| ProviderError::Unavailable { name, source })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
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

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Supported,
    Unsupported,
    #[default]
    Unknown,
}

#[derive(Debug, Default, Serialize)]
pub struct Features {
    pub structured_output: Support,
    pub resume: Support,
    pub usage: Support,
    pub model_selection: Support,
}

#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub version: String,
    pub roles: Vec<Role>,
    pub authentication: AuthStatus,
    #[serde(flatten)]
    pub features: Features,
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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TechnicalPlan {
    pub(crate) approach: String,
    pub(crate) files: Vec<PathBuf>,
    pub(crate) reused_code: Vec<String>,
    pub(crate) risks: Vec<String>,
    pub(crate) test_plan: Vec<String>,
    pub(crate) open_questions: Vec<String>,
    pub(crate) estimated_lines: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) slices: Vec<PlanSlice>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) topics: Option<Vec<Claim>>,
}

// Omitting the field is different from explicitly supplying null.
pub(crate) fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Topic {
    Database,
    Money,
    SignIn,
    PersonalData,
    Contract,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Claim {
    pub(crate) topic: Topic,
    pub(crate) files: Vec<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanSlice {
    pub(crate) title: String,
    pub(crate) criteria: Vec<String>,
    pub(crate) files: Vec<PathBuf>,
    pub(crate) estimated_lines: u32,
    pub(crate) behaviour: String,
    pub(crate) test_plan: Vec<String>,
    pub(crate) after: Option<usize>,
}

impl TechnicalPlan {
    // Serde also accepts positional arrays for structs. Require named claims.
    pub(crate) fn topic_shape(&self, plan: &serde_json::Value) -> serde_json::Result<bool> {
        Ok(self.topics.is_none() || serde_json::to_value(&self.topics)? == plan["topics"])
    }

    // Only diagnose failed decodes. Never print untrusted values or keys, or
    // replace the original strict decoder (which also catches duplicate keys).
    pub(crate) fn slice_error(plan: &serde_json::Value) -> Option<String> {
        let slices = plan.get("slices")?;
        let Some(items) = slices.as_array() else {
            return Some("slices must be an array".into());
        };
        for (index, item) in items.iter().enumerate() {
            if PlanSlice::deserialize(item).is_ok() {
                continue;
            }
            let strings = |field: &str| {
                item[field]
                    .as_array()
                    .is_some_and(|list| list.iter().all(serde_json::Value::is_string))
            };
            let rule = if !item.is_object() {
                "expected an object"
            } else if !item["title"].is_string() {
                "title must be a string"
            } else if !strings("criteria") {
                "criteria must be an array of IDs"
            } else if !strings("files") {
                "files must be an array of paths"
            } else if u32::deserialize(&item["estimated_lines"]).is_err() {
                "estimated_lines must be a nonnegative 32-bit integer"
            } else if !item["behaviour"].is_string() {
                "behaviour must be a string"
            } else if !strings("test_plan") {
                "test_plan must be an array of checks"
            } else if Option::<usize>::deserialize(&item["after"]).is_err() {
                "after must be null or a slice number"
            } else {
                "unexpected field"
            };
            return Some(format!("slice {}: {rule}", index + 1));
        }
        None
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

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Reading,
    Editing,
    RunningCommand,
    Thinking,
    Waiting,
}

impl Activity {
    pub(crate) fn event(self, path: Option<&str>) -> Event {
        Event::Activity {
            kind: self,
            path: path.map(String::from),
        }
    }

    #[cfg(unix)]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Reading => "reading",
            Self::Editing => "editing",
            Self::RunningCommand => "running_command",
            Self::Thinking => "thinking",
            Self::Waiting => "waiting",
        }
    }
}

/// Only counters and prices supplied by the provider. A reported zero is meaningful.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Usage {
    /// Total input, including cache reads and cache writes exactly once.
    pub input_tokens: Option<u64>,
    /// Cache reads, already included in the input total.
    pub cached_input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
}

impl Usage {
    pub(crate) fn counter(value: &serde_json::Value) -> Option<u64> {
        value.as_u64().filter(|count| i64::try_from(*count).is_ok())
    }

    pub(crate) fn reported(self) -> Option<Self> {
        (self != Self::default()).then_some(self)
    }

    pub(crate) fn complete(
        self,
        output: Result<String, ProviderError>,
    ) -> Result<Event, ProviderError> {
        match (output, self.reported()) {
            (Ok(output), usage) => Ok(Event::Completed { output, usage }),
            (Err(error), None) => Err(error),
            (Err(error), Some(usage)) => Err(ProviderError::InvalidCompletion {
                usage: Box::new(usage),
                error: Box::new(error),
            }),
        }
    }

    pub(crate) fn failed(self) -> Event {
        Event::Failed {
            usage: self.reported(),
        }
    }
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Started {
        session: String,
    },
    StartedWithModel {
        session: String,
        model: String,
    },
    Progress,
    #[serde(skip)]
    Reconnecting,
    Activity {
        kind: Activity,
        path: Option<String>,
    },
    Completed {
        output: String,
        #[serde(default)]
        usage: Option<Usage>,
    },
    #[serde(skip)]
    RateLimited {
        usage: Option<Usage>,
        terminal: bool,
        at_least: u32,
    },
    Failed {
        #[serde(default)]
        usage: Option<Usage>,
    },
    #[serde(skip)]
    Disconnected {
        usage: Option<Usage>,
    },
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[cfg(unix)]
    #[error(transparent)]
    Isolation(#[from] crate::isolation::IsolationError),
    #[error("provider executable {name} is unavailable: {source}")]
    Unavailable {
        name: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[cfg(unix)]
    #[error(transparent)]
    ProbeExecution(Box<ExecutionError>),
    #[error("could not identify the installed {0} provider")]
    ProbeFailed(&'static str),
    #[error("the provider cannot enforce read-only context review")]
    ReviewContext,
    #[error("the reviewer attempted a forbidden operation")]
    ReviewOperation,
    #[error("the provider started with tools, servers or settings outside the approved profile")]
    ToolBoundary,
    #[error("provider does not support role {0:?}")]
    UnsupportedRole(Role),
    #[error("provider reports that authentication is unavailable")]
    AuthenticationUnavailable,
    #[error("malformed provider event: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("missing or invalid provider event field: {0}")]
    InvalidField(&'static str),
    #[error("invalid technical plan, {0}")]
    InvalidSlice(String),
    #[error("{error}")]
    InvalidCompletion {
        usage: Box<Usage>,
        #[source]
        error: Box<Self>,
    },
    #[error("provider output did not follow the expected event order")]
    EventOrder,
    #[error("provider process failed or reported failure")]
    Failed,
    #[error("the connection to the model service was lost and the provider could not restore it")]
    ConnectionLost,
    #[error("provider exited without a completion event")]
    Incomplete,
    #[error(
        "{provider} CLI version changed from {accepted} to {current}; validate the new version before running"
    )]
    VersionChanged {
        provider: String,
        accepted: String,
        current: String,
    },
    #[error("{provider} reported an unknown model: {model}")]
    ModelUnavailable { provider: String, model: String },
    #[error("{provider} model {model}: {reason}")]
    Compatibility {
        provider: String,
        model: String,
        reason: &'static str,
    },
    #[error("this adapter does not support explicit model selection")]
    ModelSelection,
}

/// Temporary resources held until the supervised process group exits.
#[cfg(unix)]
#[derive(Default)]
pub struct AttemptFiles {
    pub(crate) _prompt: Option<tempfile::NamedTempFile>,
    pub(crate) _lock: Option<crate::store::LocalLease>,
    pub(crate) _review_dir: Option<tempfile::TempDir>,
}

pub trait Adapter {
    /// Check an account only when a validated report follow-up needs it.
    ///
    /// # Errors
    /// Returns an error if the check cannot be recorded or supervised.
    #[cfg(unix)]
    fn check_report_limit(
        &self,
        _store: &crate::store::Store,
        _run: crate::run::RunId,
        _selection: Option<&ModelSelection>,
        _role: Role,
    ) -> std::io::Result<()> {
        Ok(())
    }

    fn outage(&self) -> Option<crate::outage::Outage> {
        None
    }

    fn clear_outage(&self) {}

    /// Check resources immediately before spawn and transfer private input files.
    ///
    /// # Errors
    /// Refuses an unavailable local model slot or insufficient memory.
    #[cfg(unix)]
    fn begin_call(&mut self) -> Result<AttemptFiles, ProviderError> {
        Ok(AttemptFiles::default())
    }

    fn local_model(&self) -> bool {
        false
    }

    /// Decode a single bounded UTF-8 document at EOF instead of JSON lines.
    fn final_output(&self) -> bool {
        false
    }

    /// Only a host adapter able to select a single stdio broker may opt in.
    fn supports_broker(&self) -> bool {
        false
    }

    /// Create a separate adapter for a filtered, read-only review directory.
    ///
    /// # Errors
    /// Returns an error when the adapter cannot enforce the required restrictions.
    fn context_reviewer(&self) -> Result<Self, ProviderError>
    where
        Self: Sized,
    {
        Err(ProviderError::ReviewContext)
    }

    /// Supply independent event state for a concurrent read-only pass.
    /// The original adapter still authorizes and prepares each invocation.
    fn review_decoder(&self) -> Option<Box<dyn Adapter + Send>> {
        None
    }

    /// Drain confirmed file reads from the last review attempt.
    fn take_review_reads(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Perform a deferred sandbox probe before any model calls.
    ///
    /// # Errors
    /// Returns an error if the implementation adapter cannot verify isolation.
    #[cfg(unix)]
    fn verify_worker_host(
        &mut self,
        _state: &Path,
        _tracker: &crate::dit::Tracker<'_>,
        _cancel: &AtomicBool,
        _approval: Option<&crate::presence::Settings>,
    ) -> Result<(), crate::isolation::IsolationError> {
        Ok(())
    }

    /// Verify both host profiles deny access to the owner's scenarios.
    ///
    /// # Errors
    /// Refuse providers without a verified boundary.
    #[cfg(unix)]
    fn verify_hidden(
        &mut self,
        _state: &Path,
        _tracker: &crate::dit::Tracker<'_>,
        _cancel: &AtomicBool,
        _file: &Path,
        _approval: Option<&crate::presence::Settings>,
    ) -> Result<(), crate::isolation::IsolationError> {
        Err(crate::isolation::IsolationError::Sandbox(
            "cannot protect hidden scenarios".into(),
        ))
    }

    /// Select a tools-disabled local report with its own output contract.
    fn require_report(&mut self, _enabled: bool) {}

    /// Select technical plan output on the tools-disabled review profile.
    fn require_plan(&mut self, _enabled: bool) {}

    /// Include the topic declaration in technical plan output.
    fn require_plan_topics(&mut self, _enabled: bool) {}

    /// Select the output schema for an independent review.
    fn require_criteria(&mut self, _enabled: bool) {}

    /// Require a disposition for each finding from the preceding review.
    fn require_resolutions(&mut self, _enabled: bool) {}

    /// Request an independent judgment of the supplied findings.
    fn require_verdicts(&mut self, _enabled: bool) {}

    /// Report installation capabilities and any available authentication status.
    ///
    /// # Errors
    /// Returns an error if the provider is unavailable or its probe cannot be read.
    fn probe(&self) -> Result<Capabilities, ProviderError>;

    /// Probe the installation under the current workflow's limits.
    ///
    /// # Errors
    /// Returns an error if the probe fails or is stopped.
    fn probe_with_limits(
        &self,
        _timeout: Duration,
        _cancel: &AtomicBool,
    ) -> Result<Capabilities, ProviderError> {
        self.probe()
    }

    /// Build an invocation confined to the capabilities and requested role.
    ///
    /// # Errors
    /// Returns an error if this installation cannot perform the requested role.
    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError>;

    fn provider(&self) -> Option<Provider> {
        None
    }

    /// Check the permission profiles without starting any provider processes.
    fn supports_role(&self, role: Role) -> bool {
        self.provider()
            .is_none_or(|kind| kind.roles().contains(&role))
    }

    fn adapter_name(&self) -> &'static str {
        self.provider().map_or("unknown", Provider::as_str)
    }

    fn account(&self) -> &str {
        self.adapter_name()
    }
    #[cfg(unix)]
    fn availability(&self) -> (Option<Provider>, &str) {
        (self.provider(), self.account())
    }

    fn provider_id(&self) -> &str {
        self.adapter_name()
    }

    fn permission_profile(&self, _preflight: bool) -> &'static str {
        "unknown"
    }

    #[cfg(unix)]
    fn extra_limits(&self) -> Option<&crate::limits::Limits> {
        None
    }

    /// Prepare the selected model, with read-only behavior for a compatibility check.
    ///
    /// # Errors
    /// Returns an error if the adapter cannot use the selected model.
    fn prepare_model(
        &self,
        _request: &Request<'_>,
        _selection: &ModelSelection,
        _preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        Err(ProviderError::ModelSelection)
    }

    /// Build an invocation after the runner validated the role and tool version.
    ///
    /// # Errors
    /// Returns an error when the adapter cannot prepare the invocation.
    fn prepare_probed(
        &self,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
        preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        match selection {
            Some(selection) => self.prepare_model(request, selection, preflight),
            None => self.prepare(request),
        }
    }

    /// Normalize a provider event. Unknown event types can be returned as `None`.
    ///
    /// # Errors
    /// Returns an error for malformed events or invalid required event fields.
    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError>;
}

#[cfg(unix)]
pub(crate) fn probe_for_run(
    adapter: &dyn Adapter,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Capabilities, ExecutionError> {
    crate::safety::begin_provider(adapter).map_err(|_| ExecutionError::Cancelled)?;
    adapter
        .probe_with_limits(timeout, cancel)
        .map_err(|error| match error {
            ProviderError::ProbeExecution(error) => *error,
            other => other.into(),
        })
}

#[derive(Debug, Default)]
pub enum Stream {
    #[default]
    Waiting,
    Running {
        session: String,
        reconnecting: bool,
    },
    Completed {
        session: String,
        output: String,
        usage: Option<Usage>,
    },
    Failed {
        usage: Option<Usage>,
        disconnected: bool,
    },
}

#[derive(Debug)]
pub struct Completion {
    pub session: String,
    pub output: String,
    pub usage: Option<Usage>,
}

impl Stream {
    /// Apply a normalized event to the current stream.
    ///
    /// # Errors
    /// Returns an error for empty session IDs or transitions out of order.
    pub fn apply(&mut self, event: Event) -> Result<(), ProviderError> {
        match (&mut *self, event) {
            (
                Self::Waiting,
                Event::Started { session } | Event::StartedWithModel { session, .. },
            ) if !session.trim().is_empty() => {
                *self = Self::Running {
                    session,
                    reconnecting: false,
                };
            }
            (Self::Running { reconnecting, .. }, Event::Reconnecting) => {
                *reconnecting = true;
            }
            (
                Self::Running { reconnecting, .. },
                Event::Progress
                | Event::Activity { .. }
                | Event::RateLimited {
                    terminal: false, ..
                },
            ) => {
                *reconnecting = false;
            }
            (
                _,
                Event::RateLimited {
                    terminal: false, ..
                },
            ) => {}
            (Self::Running { session, .. }, Event::Completed { output, usage }) => {
                *self = Self::Completed {
                    session: std::mem::take(session),
                    output,
                    usage,
                };
            }
            (
                Self::Waiting | Self::Running { .. },
                Event::Failed { usage }
                | Event::RateLimited {
                    usage,
                    terminal: true,
                    ..
                },
            ) => {
                *self = Self::Failed {
                    usage,
                    disconnected: false,
                };
            }
            (Self::Waiting | Self::Running { .. }, Event::Disconnected { usage }) => {
                *self = Self::Failed {
                    usage,
                    disconnected: true,
                };
            }
            _ => return Err(ProviderError::EventOrder),
        }
        Ok(())
    }

    /// Accept completion only when the provider event and child exit both succeeded.
    ///
    /// # Errors
    /// Returns an error for a failed process, lost connection, or missing completion event.
    pub fn finish(self, exit_success: bool) -> Result<Completion, ProviderError> {
        match self {
            Self::Failed { .. }
            | Self::Running {
                reconnecting: true, ..
            } => Err(self.failure()),
            _ if !exit_success => Err(ProviderError::Failed),
            Self::Completed {
                session,
                output,
                usage,
            } => Ok(Completion {
                session,
                output,
                usage,
            }),
            Self::Waiting | Self::Running { .. } => Err(ProviderError::Incomplete),
        }
    }

    pub(crate) fn failure(&self) -> ProviderError {
        if matches!(
            self,
            Self::Failed {
                disconnected: true,
                ..
            } | Self::Running {
                reconnecting: true,
                ..
            }
        ) {
            ProviderError::ConnectionLost
        } else {
            ProviderError::Failed
        }
    }
}
