//! Codex CLI implementation and opt-in patch review profiles.

#[path = "codex_reconnect.rs"]
mod reconnect;

#[path = "codex_review.rs"]
mod review;

use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::Value;

use crate::provider::{
    Activity, Adapter, AuthStatus, Capabilities, Event, Features, Invocation, ProviderError,
    ProviderExecution, Request, Role, Support, Usage, provider_process,
};

use crate::model_policy::{ModelSelection, Provider};

#[cfg(unix)]
#[path = "codex_sandbox.rs"]
mod sandbox;

const EXECUTABLE: &str = "codex";
pub(crate) const PROVIDER_ENV: &[&str] = &["CODEX_HOME", "CODEX_API_KEY", "OPENAI_API_KEY"];

/// Construct a fresh adapter for each provider run.
#[derive(Default)]
pub struct Codex {
    #[cfg(unix)]
    pub(crate) account: crate::spaces::Account,
    #[cfg(unix)]
    pub(crate) probe_root: Option<std::path::PathBuf>,
    executable: Option<String>,
    last_message: Option<String>,
    reconnect_detail: Option<String>,
    report: bool,
    review: Option<review::Profile>,
    execution: ProviderExecution,
    verified: Option<VerifiedHost>,
}

struct VerifiedHost {
    executable: String,
    fixture: tempfile::TempDir,
}

impl Codex {
    // The capture lacks reasoning items, a thread model and costs.
    // Never include the command, output, reasoning text or patch in progress.
    fn activity(&self, item: &Value) -> Event {
        match (item["type"].as_str(), item["tool"].as_str()) {
            (Some("file_change"), _) => {
                let mut path = item["changes"][0]["path"].as_str();
                if !matches!(self.execution, ProviderExecution::Host) {
                    path = path.map(|value| value.strip_prefix("/work/").unwrap_or(value));
                }
                Activity::Editing.event(path)
            }
            (Some("command_execution"), _) | (Some("tool_call"), Some("exec")) => {
                Activity::RunningCommand.event(None)
            }
            (Some("reasoning"), _) => Activity::Thinking.event(None),
            _ => Event::Progress,
        }
    }

    fn role(&self) -> Role {
        if self.review.is_some() {
            Role::Review
        } else {
            Role::Implement
        }
    }

    fn command(&self) -> Result<Command, ProviderError> {
        let executable = self
            .verified
            .as_ref()
            .map(|host| host.executable.as_str())
            .or(self.executable.as_deref())
            .unwrap_or(EXECUTABLE);
        #[cfg(unix)]
        if self.account.folder().is_some() {
            let mut command = provider_process(executable, &[]);
            command
                .env(
                    "CODEX_HOME",
                    self.account
                        .directory("codex")
                        .map_err(|_| ProviderError::AuthenticationUnavailable)?,
                )
                .args(["-c", r#"cli_auth_credentials_store="file""#]);
            return Ok(command);
        }
        Ok(provider_process(executable, PROVIDER_ENV))
    }
}

#[cfg(unix)]
impl Codex {
    #[must_use]
    pub fn isolated(worker: crate::isolation::Worker) -> Self {
        Self {
            execution: ProviderExecution::Isolated(worker),
            ..Self::default()
        }
    }
}

impl Codex {
    #[cfg(unix)]
    pub(crate) fn new(executable: Option<String>, role: Role) -> Self {
        Self {
            review: (role == Role::Review).then(review::Profile::default),
            executable,
            ..Self::default()
        }
    }
}

impl Adapter for Codex {
    #[cfg(unix)]
    fn account(&self) -> &str {
        self.account.key(EXECUTABLE)
    }
    fn supports_role(&self, role: Role) -> bool {
        role == self.role()
    }

    #[cfg(unix)]
    fn begin_call(&mut self) -> Result<crate::provider::AttemptFiles, ProviderError> {
        self.reconnect_detail = None;
        let Some(profile) = &self.review else {
            return Ok(crate::provider::AttemptFiles::default());
        };
        self.last_message = None;
        Ok(crate::provider::AttemptFiles {
            _review_dir: profile.directory.take(),
            ..crate::provider::AttemptFiles::default()
        })
    }

    fn require_criteria(&mut self, enabled: bool) {
        if let Some(profile) = &mut self.review {
            profile.criteria = enabled;
        }
    }

    fn require_resolutions(&mut self, enabled: bool) {
        if let Some(profile) = &mut self.review {
            profile.resolutions = enabled;
        }
    }

    fn require_verdicts(&mut self, enabled: bool) {
        if let Some(profile) = &mut self.review {
            profile.verdicts = enabled;
        }
    }

    fn supports_broker(&self) -> bool {
        self.review.is_none() && !self.report && matches!(self.execution, ProviderExecution::Host)
    }

    fn permission_profile(&self, preflight: bool) -> &'static str {
        if self.review.is_some() {
            return "read-only-sandbox";
        }
        if self.report {
            return "tools-disabled";
        }
        match (self.verified.is_some(), preflight) {
            (true, true) => "factory-read-only",
            (true, false) => "factory-workspace-write",
            (false, true) => "read-only",
            (false, false) => "workspace-write",
        }
    }

    #[cfg(unix)]
    fn verify_worker_host(
        &mut self,
        state: &std::path::Path,
        tracker: &crate::dit::Tracker<'_>,
        cancel: &AtomicBool,
        approval: Option<&crate::presence::Settings>,
    ) -> Result<(), crate::isolation::IsolationError> {
        if matches!(self.execution, ProviderExecution::Host) {
            self.verify_executable(state, tracker, cancel, None, approval)?;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn verify_hidden(
        &mut self,
        state: &std::path::Path,
        tracker: &crate::dit::Tracker<'_>,
        cancel: &AtomicBool,
        file: &std::path::Path,
        approval: Option<&crate::presence::Settings>,
    ) -> Result<(), crate::isolation::IsolationError> {
        if matches!(self.execution, ProviderExecution::Host) {
            self.verify_executable(state, tracker, cancel, Some(file), approval)?;
        }
        Ok(())
    }

    fn require_report(&mut self, enabled: bool) {
        self.report = enabled;
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        self.probe_with_limits(Duration::from_secs(30), &AtomicBool::new(false))
    }

    fn probe_with_limits(
        &self,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Capabilities, ProviderError> {
        let role = self.role();
        let probe = |args: &[&str]| {
            self.execution
                .probe(self.command()?, args, role, EXECUTABLE, timeout, cancel)
        };
        let version = probe(&["--version"])?;
        let label = String::from_utf8_lossy(&version.stdout);
        let version = label
            .trim()
            .strip_prefix("codex-cli ")
            .filter(|value| version.status.success() && !value.is_empty())
            .ok_or(ProviderError::ProbeFailed(EXECUTABLE))?;
        let roles = if self.review.is_some() {
            let help = probe(&["exec", "--help"])?;
            if help.status.success() && review::supported(&String::from_utf8_lossy(&help.stdout)) {
                vec![role]
            } else {
                Vec::new()
            }
        } else {
            vec![role]
        };
        let status = probe(&["login", "status"]);
        #[cfg(unix)]
        if self.account.folder().is_some() && status.is_err() {
            return Err(ProviderError::AuthenticationUnavailable);
        }
        let status = status?;
        let authentication = if status.status.success() {
            AuthStatus::ReportedAvailable
        } else {
            AuthStatus::Unknown
        };
        #[cfg(unix)]
        if self.account.folder().is_some() && authentication != AuthStatus::ReportedAvailable {
            return Err(ProviderError::AuthenticationUnavailable);
        }
        Ok(Capabilities {
            version: version.to_owned(),
            roles,
            authentication,
            features: Features {
                structured_output: if self.review.is_some() {
                    Support::Supported
                } else {
                    Support::Unsupported
                },
                resume: Support::Unsupported,
                usage: Support::Supported,
                model_selection: Support::Supported,
            },
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        self.probe()?.require(request.role)?;
        invocation(self, request, None, false)
    }

    fn provider(&self) -> Option<Provider> {
        Some(Provider::Codex)
    }

    fn prepare_model(
        &self,
        request: &Request<'_>,
        selection: &ModelSelection,
        preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        let capabilities = self.probe()?;
        capabilities.require(request.role)?;
        selection.check_version(&capabilities.version)?;
        invocation(self, request, Some(selection), preflight)
    }

    fn prepare_probed(
        &self,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
        preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        invocation(self, request, selection, preflight)
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        let previous_notice = self.reconnect_detail.take();
        let event: Value = serde_json::from_str(line)?;
        if self.review.is_some() {
            review::check(&event)?;
        }
        if self.report
            && matches!(
                event["item"]["type"].as_str(),
                Some(
                    "command_execution"
                        | "file_change"
                        | "tool_call"
                        | "mcp_tool_call"
                        | "web_search"
                )
            )
        {
            return Err(ProviderError::ReviewOperation);
        }
        let kind = field(&event, "type")?;
        let normalized = match kind {
            "thread.started" => {
                let session = field(&event, "thread_id")?.to_owned();
                match event.get("model").and_then(Value::as_str) {
                    Some(model) => Event::StartedWithModel {
                        session,
                        model: model.to_owned(),
                    },
                    None => Event::Started { session },
                }
            }
            "turn.started" => Activity::Waiting.event(None),
            "item.started" | "item.updated" => self.activity(&event["item"]),
            "item.completed" => {
                let item = event
                    .get("item")
                    .ok_or(ProviderError::InvalidField("item"))?;
                if field(item, "type")? == "agent_message" {
                    self.last_message = Some(field(item, "text")?.to_owned());
                }
                self.activity(item)
            }
            "turn.completed" => {
                let output = self
                    .last_message
                    .take()
                    .ok_or(ProviderError::InvalidField("item.text"));
                let output = match &self.review {
                    Some(profile) => output.and_then(|text| profile.output(&text)),
                    None => output,
                };
                usage(&event).complete(output)?
            }
            "turn.failed" | "error" => {
                if let (crate::outage::Outage::RateLimited { .. }, at_least) =
                    crate::outage::codex(&event)
                {
                    Event::RateLimited {
                        usage: usage(&event).reported(),
                        terminal: true,
                        at_least,
                    }
                } else if let Some(detail) = reconnect::notice(&event) {
                    self.reconnect_detail = Some(detail.to_owned());
                    Event::Reconnecting
                } else {
                    let message = if kind == "error" {
                        &event["message"]
                    } else {
                        &event["error"]["message"]
                    };
                    if previous_notice
                        .as_deref()
                        .is_some_and(|detail| message.as_str() == Some(detail))
                    {
                        Event::Disconnected {
                            usage: usage(&event).reported(),
                        }
                    } else {
                        usage(&event).failed()
                    }
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(normalized))
    }
}

fn usage(event: &Value) -> Usage {
    let counters = &event["usage"];
    Usage {
        // Treat Codex input as inclusive. The capture has zero cache_write_input_tokens.
        input_tokens: Usage::counter(&counters["input_tokens"]),
        cached_input_tokens: Usage::counter(&counters["cached_input_tokens"]),
        output_tokens: Usage::counter(&counters["output_tokens"]),
        reasoning_tokens: Usage::counter(&counters["reasoning_output_tokens"]),
        cost_usd: None,
    }
}

fn invocation(
    adapter: &Codex,
    request: &Request<'_>,
    selection: Option<&ModelSelection>,
    preflight: bool,
) -> Result<Invocation, ProviderError> {
    if !adapter.supports_role(request.role) {
        return Err(ProviderError::UnsupportedRole(request.role));
    }
    if let Some(profile) = &adapter.review {
        return profile.invocation(adapter, request, selection);
    }
    let preflight = preflight || adapter.report;
    let mut command = adapter.command()?;
    if adapter.report {
        command.args([
            "-c",
            "features.shell_tool=false",
            "-c",
            "features.unified_exec=false",
        ]);
    }
    command.current_dir(request.checkout);
    command.args(["--ask-for-approval", "never", "exec"]);
    if let Some(host) = &adapter.verified {
        command.args(["--strict-config", "--ignore-rules"]);
        host.permission_profile(&mut command, preflight);
        if preflight {
            // The system temp directory may be /tmp, which both profiles deny.
            command.current_dir(host.fixture.path());
        }
    } else {
        command.args([
            "--sandbox",
            if preflight {
                "read-only"
            } else {
                "workspace-write"
            },
            "-c",
            "sandbox_workspace_write.exclude_slash_tmp=true",
            "-c",
            "sandbox_workspace_write.exclude_tmpdir_env_var=true",
            "-c",
            "sandbox_workspace_write.writable_roots=[]",
            "-c",
            "sandbox_workspace_write.network_access=false",
        ]);
    }
    command.args([
        "--json",
        "--ephemeral",
        "--no-read-memories",
        "--no-subagents",
        "--ignore-user-config",
        "--web-search",
        "disabled",
    ]);
    select_model(&mut command, selection);
    if preflight || !matches!(adapter.execution, ProviderExecution::Host) {
        command.arg("--skip-git-repo-check");
    }
    command.arg("-");
    Ok(Invocation {
        command: adapter.execution.command(
            command,
            if preflight {
                Role::Review
            } else {
                request.role
            },
        )?,
        stdin: request.prompt.as_bytes().to_vec(),
    })
}

fn select_model(command: &mut Command, selection: Option<&ModelSelection>) {
    if let Some(selection) = selection {
        command.args(["--model", &selection.model]);
        if let Some(effort) = &selection.effort {
            command.args(["-c", &format!("model_reasoning_effort={effort}")]);
        }
    }
}

fn field<'a>(value: &'a Value, name: &'static str) -> Result<&'a str, ProviderError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or(ProviderError::InvalidField(name))
}

impl VerifiedHost {
    // Keep sandbox and exec on the same profile. A legacy --sandbox flag
    // would override the filesystem restrictions.
    fn permission_profile(&self, command: &mut Command, preflight: bool) {
        let project = if preflight {
            r#""read""#
        } else {
            r#"{"."="write",".git"="read",".codex"="read",".agents"="read"}"#
        };
        let executable = &self.executable;
        let filesystem = format!(
            r#"permissions.factory.filesystem={{":minimal"="read",":slash_tmp"="deny",":project_roots"={project},"{executable}"="read"}}"#
        );
        command.args([
            "-c",
            r#"default_permissions="factory""#,
            "-c",
            &filesystem,
            "-c",
            "permissions.factory.network.enabled=false",
        ]);
    }
}

// Replace the entire server map. Never persist trust or merge user settings.
#[cfg(unix)]
pub(crate) fn add_broker(
    command: &mut Command,
    socket: &std::path::Path,
    tools: &[String],
) -> std::io::Result<()> {
    use std::io;
    let checkout = command
        .get_current_dir()
        .ok_or_else(|| io::Error::other("missing checkout"))?;
    let local = checkout.join(".codex").symlink_metadata();
    if !matches!(local, Err(err) if err.kind() == io::ErrorKind::NotFound) {
        return Err(io::Error::other(
            "MCP requires a checkout without project Codex configuration",
        ));
    }
    let encode = |path: &std::path::Path| {
        path.to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .map(|s| serde_json::Value::from(s).to_string())
            .ok_or_else(|| io::Error::other("invalid MCP bridge path"))
    };
    let executable = encode(&std::env::current_exe()?)?;
    let endpoint = encode(socket)?;
    let tools = serde_json::to_string(tools).map_err(io::Error::other)?;
    let servers = format!(
        r#"mcp_servers={{factory={{command={executable},args=["agent","bridge",{endpoint}],enabled_tools={tools},required=true}}}}"#
    );
    if !command.get_args().any(|arg| arg == "--strict-config") {
        command.args(["--strict-config", "--ignore-rules"]);
    }
    command.args(["-c", "features.apps=false", "-c", &servers]);
    Ok(())
}
