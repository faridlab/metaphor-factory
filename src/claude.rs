//! Claude Code tool-free review adapter.

use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::provider::{
    Activity, Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError,
    ProviderExecution, Request, Role, Usage, provider_process,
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
        self.probe_with_limits(Duration::from_secs(30), &AtomicBool::new(false))
    }

    fn probe_with_limits(
        &self,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Capabilities, ProviderError> {
        let probe = |args: &[&str]| {
            self.execution
                .probe(command(), args, Role::Review, EXECUTABLE, timeout, cancel)
        };
        let output = probe(&["--version"])?;
        let label = String::from_utf8_lossy(&output.stdout);
        let version = label
            .trim()
            .strip_suffix(" (Claude Code)")
            .filter(|label| output.status.success() && !label.is_empty())
            .ok_or(ProviderError::ProbeFailed(EXECUTABLE))?;
        let output = probe(&["--help"])?;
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
        let status = probe(&["auth", "status", "--json"])?;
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

    fn prepare_probed(
        &self,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
        _preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        self.invocation(request, selection)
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
            "system" if subtype == Some("thinking_tokens") => Activity::Thinking.event(None),
            "assistant" => event["message"]["content"]
                .as_array()
                .and_then(|blocks| blocks.iter().find_map(activity))
                .unwrap_or(Event::Progress),
            "stream_event" => activity(&event["event"]["content_block"]).unwrap_or(Event::Progress),
            "result"
                if subtype == Some("success")
                    && event.get("is_error").and_then(Value::as_bool) == Some(false) =>
            {
                usage(&event).complete(review_output(&event))?
            }
            "result" => usage(&event).failed(),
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

fn review_output(event: &Value) -> Result<String, ProviderError> {
    let review = ReviewOutput::deserialize(
        event
            .get("structured_output")
            .ok_or(ProviderError::InvalidField("structured_output"))?,
    )?;
    Ok(serde_json::to_string(&review)?)
}

// Use result.usage once. Assistant snapshots and modelUsage overlap it.
fn usage(event: &Value) -> Usage {
    let counters = &event["usage"];
    let reads = Usage::counter(&counters["cache_read_input_tokens"]);
    let writes = Usage::counter(&counters["cache_creation_input_tokens"]);
    let input_tokens = Usage::counter(&counters["input_tokens"])
        .and_then(|base| base.checked_add(reads?))
        .and_then(|subtotal| subtotal.checked_add(writes?))
        .filter(|total| i64::try_from(*total).is_ok());
    Usage {
        input_tokens,
        cached_input_tokens: reads,
        output_tokens: Usage::counter(&counters["output_tokens"]),
        reasoning_tokens: Usage::counter(&counters["output_tokens_details"]["thinking_tokens"]),
        cost_usd: event["total_cost_usd"]
            .as_f64()
            .filter(|cost| cost.is_finite() && *cost >= 0.0),
    }
}

// The capture lacks stream_event, tool_use, structured_output and error results.
fn activity(block: &Value) -> Option<Event> {
    match block["type"].as_str()? {
        "thinking" => Some(Activity::Thinking.event(None)),
        "tool_use" => {
            let path = block["input"]["file_path"].as_str();
            match block["name"].as_str()? {
                "Read" => Some(Activity::Reading.event(path)),
                "Write" | "Edit" => Some(Activity::Editing.event(path)),
                "Bash" => Some(Activity::RunningCommand.event(None)),
                _ => None,
            }
        }
        _ => None,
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
