//! Codex CLI implementation adapter.

use std::process::Command;

use serde_json::Value;

use crate::provider::{
    Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError, ProviderExecution,
    Request, Role, provider_process,
};

use crate::model_policy::{ModelSelection, Provider};

const EXECUTABLE: &str = "codex";
const PROVIDER_ENV: &[&str] = &["CODEX_HOME", "CODEX_API_KEY", "OPENAI_API_KEY"];

/// Construct a fresh adapter for each provider run.
#[derive(Default)]
pub struct Codex {
    last_message: Option<String>,
    execution: ProviderExecution,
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

impl Adapter for Codex {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        let version = self
            .execution
            .probes(command(), &["--version"], Role::Implement)?
            .output()
            .map_err(unavailable)?;
        let label = String::from_utf8_lossy(&version.stdout);
        let version = label
            .trim()
            .strip_prefix("codex-cli ")
            .filter(|value| version.status.success() && !value.is_empty())
            .ok_or(ProviderError::ProbeFailed(EXECUTABLE))?;
        let status = self
            .execution
            .probes(command(), &["login", "status"], Role::Implement)?
            .output()
            .map_err(unavailable)?;
        let authentication = if status.status.success() {
            AuthStatus::ReportedAvailable
        } else {
            AuthStatus::Unknown
        };
        Ok(Capabilities {
            version: version.to_owned(),
            roles: vec![Role::Implement],
            authentication,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        self.probe()?.require(request.role)?;
        invocation(&self.execution, request, None, false)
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
        invocation(&self.execution, request, Some(selection), preflight)
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        let event: Value = serde_json::from_str(line)?;
        let normalized = match field(&event, "type")? {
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
            "turn.started" | "item.started" | "item.updated" => Event::Progress,
            "item.completed" => {
                let item = event
                    .get("item")
                    .ok_or(ProviderError::InvalidField("item"))?;
                if field(item, "type")? == "agent_message" {
                    self.last_message = Some(field(item, "text")?.to_owned());
                }
                Event::Progress
            }
            "turn.completed" => Event::Completed {
                output: self
                    .last_message
                    .take()
                    .ok_or(ProviderError::InvalidField("item.text"))?,
            },
            "turn.failed" | "error" => Event::Failed,
            _ => return Ok(None),
        };
        Ok(Some(normalized))
    }
}

fn invocation(
    execution: &ProviderExecution,
    request: &Request<'_>,
    selection: Option<&ModelSelection>,
    preflight: bool,
) -> Result<Invocation, ProviderError> {
    let mut command = command();
    command
        .args([
            "--ask-for-approval",
            "never",
            "exec",
            "--sandbox",
            if preflight {
                "read-only"
            } else {
                "workspace-write"
            },
            "--json",
            "--ephemeral",
            "--no-read-memories",
            "--no-subagents",
            "--ignore-user-config",
            "-c",
            "sandbox_workspace_write.exclude_slash_tmp=true",
            "-c",
            "sandbox_workspace_write.exclude_tmpdir_env_var=true",
            "-c",
            "sandbox_workspace_write.writable_roots=[]",
            "-c",
            "sandbox_workspace_write.network_access=false",
            "--web-search",
            "disabled",
        ])
        .current_dir(request.checkout);
    if let Some(selection) = selection {
        command.args(["--model", &selection.model]);
        if let Some(effort) = &selection.effort {
            command.args(["-c", &format!("model_reasoning_effort={effort}")]);
        }
    }
    if preflight || !matches!(execution, ProviderExecution::Host) {
        command.arg("--skip-git-repo-check");
    }
    command.arg("-");
    Ok(Invocation {
        command: execution.command(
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

fn command() -> Command {
    provider_process(EXECUTABLE, PROVIDER_ENV)
}

fn field<'a>(value: &'a Value, name: &'static str) -> Result<&'a str, ProviderError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or(ProviderError::InvalidField(name))
}

fn unavailable(source: std::io::Error) -> ProviderError {
    ProviderError::Unavailable {
        name: EXECUTABLE,
        source,
    }
}
