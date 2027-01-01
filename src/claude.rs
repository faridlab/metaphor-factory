//! Claude Code tool-free review adapter.

use std::process::Command;

use serde::Deserialize;
use serde_json::Value;

use crate::provider::{
    Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError, ProviderExecution,
    Request, Role, provider_process,
};

use crate::model_policy::{ModelSelection, Provider};
use crate::review::ReviewOutput;

const EXECUTABLE: &str = "claude";
const REVIEW_SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "summary": {"type": "string"},
        "findings": {
            "type": "array", "items": {
                "type": "object",
                "properties": {
                    "severity": {"enum": ["critical", "major", "minor", "nit"]},
                    "category": {"type": "string"},
                    "file": {"type": ["string", "null"]},
                    "line": {"type": ["integer", "null"], "minimum": 1},
                    "summary": {"type": "string"},
                    "failure_scenario": {"type": "string"},
                    "suggested_fix": {"type": "string"}
                },
                "required": ["severity", "category", "file", "line", "summary", "failure_scenario", "suggested_fix"],
                "additionalProperties": false
            }
        }
    },
    "required": ["summary", "findings"],
    "additionalProperties": false
}"#;

#[derive(Default)]
pub struct Claude {
    execution: ProviderExecution,
}

#[cfg(unix)]
impl Claude {
    #[must_use]
    pub fn isolated(worker: crate::isolation::Worker) -> Self {
        Self {
            execution: ProviderExecution::Isolated(worker),
        }
    }
}

#[derive(Deserialize)]
struct LoginStatus {
    #[serde(rename = "loggedIn")]
    logged_in: bool,
}

impl Adapter for Claude {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        let output = self
            .execution
            .probes(command(), &["--version"], Role::Review)?
            .output()
            .map_err(unavailable)?;
        let label = String::from_utf8_lossy(&output.stdout);
        let version = label
            .trim()
            .strip_suffix(" (Claude Code)")
            .filter(|label| output.status.success() && !label.is_empty())
            .ok_or(ProviderError::ProbeFailed(EXECUTABLE))?;
        let output = self
            .execution
            .probes(command(), &["--help"], Role::Review)?
            .output()
            .map_err(unavailable)?;
        if !output.status.success() {
            return Err(ProviderError::ProbeFailed(EXECUTABLE));
        }
        let help = String::from_utf8_lossy(&output.stdout);
        let available = [
            "--restricted",
            "--safe-mode",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--json-schema",
            "--tools",
            "stream-json",
        ]
        .iter()
        .all(|flag| help.contains(flag));
        let status = self
            .execution
            .probes(command(), &["auth", "status", "--json"], Role::Review)?
            .output()
            .map_err(unavailable)?;
        let authentication = match (
            status.status.code(),
            serde_json::from_slice::<LoginStatus>(&status.stdout),
        ) {
            (Some(0), Ok(LoginStatus { logged_in: true })) => AuthStatus::ReportedAvailable,
            (Some(0 | 1), Ok(LoginStatus { logged_in: false })) => AuthStatus::ReportedUnavailable,
            _ => AuthStatus::Unknown,
        };
        let roles = if available {
            vec![Role::Review]
        } else {
            Vec::new()
        };
        Ok(Capabilities {
            version: version.to_owned(),
            roles,
            authentication,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        self.probe()?.require(request.role)?;
        self.invocation(request, None)
    }

    fn provider(&self) -> Option<Provider> {
        Some(Provider::Claude)
    }

    fn prepare_model(
        &self,
        request: &Request<'_>,
        selection: &ModelSelection,
        _preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        let capabilities = self.probe()?;
        capabilities.require(request.role)?;
        selection.check_version(&capabilities.version)?;
        self.invocation(request, Some(selection))
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        let event: Value = serde_json::from_str(line)?;
        let subtype = event.get("subtype").and_then(Value::as_str);
        let normalized = match event
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProviderError::InvalidField("type"))?
        {
            "system" if subtype == Some("init") => {
                let session = event
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::InvalidField("session_id"))?
                    .to_owned();
                match event.get("model").and_then(Value::as_str) {
                    Some(model) => Event::StartedWithModel {
                        session,
                        model: model.to_owned(),
                    },
                    None => Event::Started { session },
                }
            }
            "assistant" | "stream_event" => Event::Progress,
            "result"
                if subtype == Some("success")
                    && event.get("is_error").and_then(Value::as_bool) == Some(false) =>
            {
                let review = ReviewOutput::deserialize(
                    event
                        .get("structured_output")
                        .ok_or(ProviderError::InvalidField("structured_output"))?,
                )?;
                Event::Completed {
                    output: serde_json::to_string(&review)?,
                }
            }
            "result" => Event::Failed,
            _ => return Ok(None),
        };
        Ok(Some(normalized))
    }
}

impl Claude {
    fn invocation(
        &self,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
    ) -> Result<Invocation, ProviderError> {
        let mut command = command();
        command
            .args([
                "--print",
                "--output-format",
                "stream-json",
                "--verbose",
                "--json-schema",
                REVIEW_SCHEMA,
                "--restricted",
                "--safe-mode",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--tools",
                "",
                "--permission-mode",
                "dontAsk",
                "--no-chrome",
            ])
            .current_dir(request.checkout);
        if let Some(selection) = selection {
            command.args(["--model", &selection.model]);
            if let Some(effort) = &selection.effort {
                command.args(["--effort", effort]);
            }
        }
        Ok(Invocation {
            command: self.execution.command(command, Role::Review)?,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }
}

fn command() -> Command {
    provider_process(
        EXECUTABLE,
        &[
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
        ],
    )
}

fn unavailable(source: std::io::Error) -> ProviderError {
    ProviderError::Unavailable {
        name: EXECUTABLE,
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_has_no_tools_or_external_integrations() -> anyhow::Result<()> {
        let request = Request {
            role: Role::Review,
            checkout: std::path::Path::new("."),
            prompt: "Synthetic review",
        };
        let invocation = Claude::default().invocation(&request, None)?;
        let args: Vec<_> = invocation.command.get_args().collect();
        assert!(args.windows(2).any(|pair| pair == ["--tools", ""]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--permission-mode", "dontAsk"])
        );
        for flag in [
            "--restricted",
            "--safe-mode",
            "--strict-mcp-config",
            "--no-chrome",
            "--no-session-persistence",
        ] {
            assert!(args.iter().any(|arg| *arg == flag));
        }
        Ok(())
    }
}
