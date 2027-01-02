//! Claude Code review and opt-in file editing profiles.

mod implement;

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::provider::{
    Activity, Adapter, AuthStatus, Capabilities, Event, Features, Invocation, ProviderError,
    ProviderExecution, Request, Role, Support, Usage, provider_process,
};

use crate::model_policy::{ModelSelection, Provider};
use crate::review::ReviewOutput;

const EXECUTABLE: &str = "claude";
pub(crate) const PROVIDER_ENV: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
];
const PLAN_SCHEMA: &str = r#"{
    "type":"object","additionalProperties":false,
    "required":["approach","files","reused_code","risks","test_plan","open_questions","estimated_lines"],
    "properties":{
        "approach":{"type":"string"},
        "files":{"type":"array","items":{"type":"string"}},
        "reused_code":{"type":"array","items":{"type":"string"}},
        "risks":{"type":"array","items":{"type":"string"}},
        "test_plan":{"type":"array","items":{"type":"string"}},
        "open_questions":{"type":"array","items":{"type":"string"}},
        "estimated_lines":{"type":"integer"},
        "slices":{"type":"array","items":{
            "type":"object","additionalProperties":false,
            "required":["title","criteria","files","estimated_lines","behaviour","test_plan","after"],
            "properties":{
                "title":{"type":"string"},
                "criteria":{"type":"array","items":{"type":"string"}},
                "files":{"type":"array","items":{"type":"string"}},
                "estimated_lines":{"type":"integer"},
                "behaviour":{"type":"string"},
                "test_plan":{"type":"array","items":{"type":"string"}},
                "after":{"type":["integer","null"]}
            }
        }}
    }
}"#;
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

#[derive(Default, PartialEq, Eq)]
enum OutputMode {
    #[default]
    Review,
    Implement,
    Plan {
        topics: bool,
    },
    Report,
}

/// Extra fields a review reply must contain.
#[derive(Clone, Copy, Default)]
pub(crate) struct Required {
    pub(crate) criteria: bool,
    pub(crate) resolutions: bool,
    pub(crate) verdicts: bool,
}

#[derive(Default)]
pub struct Claude {
    #[cfg(unix)]
    pub(crate) account: crate::spaces::Account,
    pub(crate) deny_tools: bool,
    executable: Option<String>,
    execution: ProviderExecution,
    reads: Option<Reads>,
    mode: OutputMode,
    required: Required,
}

#[cfg(unix)]
impl Claude {
    #[must_use]
    pub fn isolated(worker: crate::isolation::Worker) -> Self {
        Self {
            execution: ProviderExecution::Isolated(worker),
            ..Self::default()
        }
    }
}

#[derive(Deserialize)]
struct LoginStatus {
    #[serde(rename = "loggedIn")]
    logged_in: bool,
}

#[derive(Default)]
struct Reads {
    pending: BTreeMap<String, String>,
    opened: BTreeSet<String>,
}

impl Reads {
    fn observe(&mut self, event: &Value) {
        let Some(blocks) = event["message"]["content"].as_array() else {
            return;
        };
        for block in blocks {
            match block["type"].as_str() {
                Some("tool_use") if event["type"] == "assistant" => {
                    if let (
                        Some(id),
                        Some(Event::Activity {
                            kind: Activity::Reading,
                            path: Some(path),
                        }),
                    ) = (block["id"].as_str(), activity(block))
                    {
                        self.pending.insert(id.to_owned(), path);
                    }
                }
                Some("tool_result") if event["type"] == "user" => {
                    if let Some(id) = block["tool_use_id"].as_str()
                        && let Some(path) = self.pending.remove(id)
                        && block["is_error"] != true
                    {
                        self.opened.insert(path);
                    }
                }
                _ => {}
            }
        }
    }
}

fn supports_context(help: &str) -> bool {
    supports_restrictions(help) && help.split_whitespace().any(|word| word == "--json-schema")
}

fn supports_restrictions(help: &str) -> bool {
    let words = help.split_whitespace().collect::<Vec<_>>();
    [
        "--restricted",
        "--safe-mode",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--tools",
        "--permission-mode",
        "--disable-slash-commands",
        "--no-chrome",
        "--print",
        "--verbose",
        "--output-format",
    ]
    .iter()
    .all(|flag| words.contains(flag))
        && help.contains("dontAsk")
        && help.contains("stream-json")
        && words
            .join(" ")
            .contains("confines the file tools to the working directories")
}

impl Claude {
    fn command(&self) -> Result<Command, ProviderError> {
        #[cfg(unix)]
        if self.account.folder().is_some() {
            let dir = |name| {
                self.account
                    .directory(name)
                    .map_err(|_| ProviderError::AuthenticationUnavailable)
            };
            let mut process =
                provider_process(self.executable.as_deref().unwrap_or(EXECUTABLE), &[]);
            process
                .env("CLAUDE_CONFIG_DIR", dir("claude")?)
                .env("ANTHROPIC_CONFIG_DIR", dir("anthropic")?);
            return Ok(process);
        }
        Ok(command(self.executable.as_deref()))
    }
    fn role(&self) -> Role {
        if self.mode == OutputMode::Implement {
            Role::Implement
        } else {
            Role::Review
        }
    }

    #[cfg(unix)]
    pub(crate) fn new(executable: Option<String>, role: Role) -> Self {
        Self {
            mode: match role {
                Role::Implement => OutputMode::Implement,
                Role::Review => OutputMode::Review,
            },
            executable,
            ..Self::default()
        }
    }
}

impl Adapter for Claude {
    #[cfg(unix)]
    fn account(&self) -> &str {
        self.account.key(EXECUTABLE)
    }
    fn supports_role(&self, role: Role) -> bool {
        role == self.role()
    }

    fn permission_profile(&self, preflight: bool) -> &'static str {
        if self.mode == OutputMode::Implement && !preflight {
            "worktree-edit"
        } else if self.reads.is_some() {
            "filtered-read-only"
        } else {
            "tools-disabled"
        }
    }

    fn review_decoder(&self) -> Option<Box<dyn Adapter + Send>> {
        if self.mode == OutputMode::Implement {
            return None;
        }
        Some(Box::new(Self {
            #[cfg(unix)]
            account: self.account.clone(),
            reads: self.reads.as_ref().map(|_| Reads::default()),
            required: self.required,
            ..Self::default()
        }))
    }

    fn context_reviewer(&self) -> Result<Self, ProviderError> {
        if self.mode == OutputMode::Implement {
            return Err(ProviderError::ReviewContext);
        }
        Ok(Self {
            #[cfg(unix)]
            account: self.account.clone(),
            deny_tools: self.deny_tools,
            executable: self.executable.clone(),
            execution: self.execution.clone(),
            reads: Some(Reads::default()),
            mode: OutputMode::Review,
            required: self.required,
        })
    }

    fn take_review_reads(&mut self) -> Vec<String> {
        let Some(reads) = &mut self.reads else {
            return Vec::new();
        };
        reads.pending.clear();
        std::mem::take(&mut reads.opened).into_iter().collect()
    }

    fn require_plan(&mut self, enabled: bool) {
        if self.mode == OutputMode::Implement {
            return;
        }
        self.mode = if enabled {
            OutputMode::Plan { topics: false }
        } else {
            OutputMode::Review
        };
    }

    fn require_plan_topics(&mut self, enabled: bool) {
        if let OutputMode::Plan { topics } = &mut self.mode {
            *topics = enabled;
        }
    }

    fn require_report(&mut self, enabled: bool) {
        if self.mode == OutputMode::Implement {
            return;
        }
        self.mode = if enabled {
            OutputMode::Report
        } else {
            OutputMode::Review
        };
    }

    fn require_criteria(&mut self, enabled: bool) {
        self.required.criteria = enabled;
    }

    fn require_resolutions(&mut self, enabled: bool) {
        self.required.resolutions = enabled;
    }

    fn require_verdicts(&mut self, enabled: bool) {
        self.required.verdicts = enabled;
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        self.probe_with_limits(Duration::from_secs(30), &AtomicBool::new(false))
    }

    fn probe_with_limits(
        &self,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Capabilities, ProviderError> {
        let probe = |args: &[&str]| {
            let mut probe = self.command()?;
            if self.reads.is_some() {
                probe.env("CLAUDE_CODE_SAFE_MODE", "1");
            }
            self.execution
                .probe(probe, args, Role::Review, EXECUTABLE, timeout, cancel)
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
        if self.reads.is_some() && !supports_context(&help) {
            return Err(ProviderError::ReviewContext);
        }
        let available = if self.mode == OutputMode::Implement {
            implement::supported(&help)
        } else {
            [
                "--restricted",
                "--safe-mode",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--json-schema",
                "--tools",
                "stream-json",
            ]
            .iter()
            .all(|flag| help.contains(flag))
        };
        let status = probe(&["auth", "status", "--json"]);
        #[cfg(unix)]
        if self.account.folder().is_some() && status.is_err() {
            return Err(ProviderError::AuthenticationUnavailable);
        }
        let status = status?;
        let authentication = match (
            status.status.code(),
            serde_json::from_slice::<LoginStatus>(&status.stdout),
        ) {
            (Some(0), Ok(LoginStatus { logged_in: true })) => AuthStatus::ReportedAvailable,
            (Some(0 | 1), Ok(LoginStatus { logged_in: false })) => AuthStatus::ReportedUnavailable,
            _ => AuthStatus::Unknown,
        };
        #[cfg(unix)]
        if self.account.folder().is_some() && authentication != AuthStatus::ReportedAvailable {
            return Err(ProviderError::AuthenticationUnavailable);
        }
        let roles = if available {
            vec![self.role()]
        } else {
            Vec::new()
        };
        Ok(Capabilities {
            version: version.to_owned(),
            roles,
            authentication,
            features: Features {
                structured_output: if self.mode != OutputMode::Implement
                    && help.contains("--json-schema")
                {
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
        self.prepare_probed(request, None, false)
    }

    fn provider(&self) -> Option<Provider> {
        Some(Provider::Claude)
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
        self.prepare_probed(request, Some(selection), preflight)
    }

    fn prepare_probed(
        &self,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
        preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        if !self.supports_role(request.role) {
            return Err(ProviderError::UnsupportedRole(request.role));
        }
        if self.mode == OutputMode::Implement {
            let mut command = self.command()?;
            command.args(["--print", "--output-format", "stream-json", "--verbose"]);
            implement::configure(&mut command, preflight);
            let access = if preflight {
                Role::Review
            } else {
                Role::Implement
            };
            return self.finish_command(command, request, selection, access);
        }
        self.invocation(request, selection)
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        let event: Value = serde_json::from_str(line)?;
        if (self.deny_tools || self.mode == OutputMode::Report) && used_tool(&event) {
            return Err(ProviderError::ReviewOperation);
        }
        if self.mode == OutputMode::Implement {
            implement::check(&event)?;
        }
        if let Some(reads) = &mut self.reads {
            reads.observe(&event);
            if event["type"] == "result"
                && let Some(denials) = event["permission_denials"].as_array()
                && let Some(edit) = denials.iter().find(|entry| is_edit(&entry["tool_name"]))
            {
                return Ok(Some(
                    Activity::Editing.event(edit["tool_input"]["file_path"].as_str()),
                ));
            }
        }
        let subtype = event.get("subtype").and_then(Value::as_str);
        let normalized = match event
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProviderError::InvalidField("type"))?
        {
            "system" if subtype == Some("init") => {
                // StructuredOutput returns the schema result and has no file access.
                if (self.deny_tools
                    || self.reads.is_some()
                    || matches!(self.mode, OutputMode::Plan { .. } | OutputMode::Report))
                    && (event["tools"].as_array().is_some_and(|tools| {
                        tools.iter().any(|name| {
                            name != "StructuredOutput"
                                && (self.deny_tools
                                    || self.mode != OutputMode::Review
                                    || !matches!(name.as_str(), Some("Read" | "Grep" | "Glob")))
                        })
                    }) || event["mcp_servers"]
                        .as_array()
                        .is_some_and(|servers| !servers.is_empty()))
                {
                    return Err(ProviderError::ReviewContext);
                }
                started(&event)?
            }
            "system" if subtype == Some("thinking_tokens") => Activity::Thinking.event(None),
            "assistant" if event["error"] == "rate_limit" => Event::RateLimited {
                at_least: 0,
                usage: None,
                terminal: false,
            },
            "assistant" => event["message"]["content"]
                .as_array()
                .and_then(|blocks| {
                    blocks
                        .iter()
                        .filter_map(activity)
                        .max_by_key(|event| match event {
                            Event::Activity {
                                kind: Activity::Editing | Activity::RunningCommand,
                                ..
                            } => 2,
                            Event::Activity {
                                kind: Activity::Reading,
                                ..
                            } => 1,
                            _ => 0,
                        })
                })
                .unwrap_or(Event::Progress),
            "stream_event" => activity(&event["event"]["content_block"]).unwrap_or(Event::Progress),
            "rate_limit_event" if event["rate_limit_info"]["status"] == "rejected" => {
                Event::RateLimited {
                    at_least: 0,
                    usage: None,
                    terminal: false,
                }
            }
            "result" if event["is_error"] == true && event["api_error_status"] == 429 => {
                Event::RateLimited {
                    at_least: 0,
                    usage: usage(&event).reported(),
                    terminal: true,
                }
            }
            "result"
                if subtype == Some("success")
                    && event.get("is_error").and_then(Value::as_bool) == Some(false) =>
            {
                let output = self.result(line, &event);
                usage(&event).complete(output)?
            }
            "result" => usage(&event).failed(),
            _ => return Ok(None),
        };
        Ok(Some(normalized))
    }
}

impl Claude {
    fn result(&self, line: &str, event: &Value) -> Result<String, ProviderError> {
        match self.mode {
            OutputMode::Implement | OutputMode::Report => event["result"]
                .as_str()
                .map(str::to_owned)
                .ok_or(ProviderError::InvalidField("result")),
            OutputMode::Plan { topics } => plan_output(line, event, topics),
            // Validation belongs to the round so malformed judgments consume the call.
            OutputMode::Review if self.required.verdicts => {
                let output = event
                    .get("structured_output")
                    .ok_or(ProviderError::InvalidField("structured_output"))?;
                Ok(output.to_string())
            }
            OutputMode::Review => review_output(event, self.required.criteria),
        }
    }

    fn invocation(
        &self,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
    ) -> Result<Invocation, ProviderError> {
        if request.role != Role::Review {
            return Err(ProviderError::UnsupportedRole(request.role));
        }
        if self.mode != OutputMode::Review && self.reads.is_some() {
            return Err(ProviderError::ReviewContext);
        }
        let schema = review_schema(
            self.required.criteria,
            self.required.resolutions,
            self.required.verdicts,
        )?;
        let mut command = self.command()?;
        command.args(["--print", "--output-format", "stream-json", "--verbose"]);
        if self.mode == OutputMode::Report {
            command.arg("--disable-slash-commands");
        } else if let OutputMode::Plan { topics } = self.mode {
            command.arg("--json-schema").arg(plan_schema(topics)?);
        } else {
            command.args(["--json-schema", &schema]);
        }
        command.args([
            "--restricted",
            "--safe-mode",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--tools",
            if self.reads.is_some() {
                "Read,Grep,Glob"
            } else {
                ""
            },
            "--permission-mode",
            "dontAsk",
            "--no-chrome",
        ]);
        if self.reads.is_some() {
            command.arg("--disable-slash-commands");
        }
        self.finish_command(command, request, selection, Role::Review)
    }

    fn finish_command(
        &self,
        mut command: Command,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
        access: Role,
    ) -> Result<Invocation, ProviderError> {
        command.current_dir(request.checkout);
        if let Some(selection) = selection {
            command.args(["--model", &selection.model]);
            if let Some(effort) = &selection.effort {
                command.args(["--effort", effort]);
            }
        }
        Ok(Invocation {
            command: self.execution.command(command, access)?,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }
}

pub(crate) fn review_schema(
    criteria: bool,
    resolutions: bool,
    verdicts: bool,
) -> Result<String, ProviderError> {
    let mut schema = criteria.then(criteria_schema).transpose()?;
    if resolutions {
        let mut extended: Value = serde_json::from_str(schema.as_deref().unwrap_or(REVIEW_SCHEMA))?;
        extended["required"]
            .as_array_mut()
            .ok_or(ProviderError::InvalidField("required"))?
            .push(Value::from("resolutions"));
        extended["properties"]["resolutions"] = serde_json::json!({
            "type":"array","items":{
                "type":"object","required":["id","status"],"additionalProperties":false,
                "properties":{"id":{"type":"string"},"status":{"enum":["fixed","still_open"]}}
            }
        });
        schema = Some(serde_json::to_string(&extended)?);
    }
    if verdicts {
        let mut extended: Value = serde_json::from_str(schema.as_deref().unwrap_or(REVIEW_SCHEMA))?;
        extended["required"]
            .as_array_mut()
            .ok_or(ProviderError::InvalidField("required"))?
            .push(Value::from("verdicts"));
        extended["properties"]["verdicts"] = serde_json::json!({
            "type":"array","items":{
                "type":"object","additionalProperties":false,"required":["id","verdict","sensitive","reason","evidence"],
                "properties":{
                    "id":{"type":"string"},"verdict":{"enum":["defect","not_a_defect","owner_choice"]},
                    "sensitive":{"type":"boolean"},"reason":{"type":"string"},
                    "evidence":{"type":"array","items":{
                        "type":"object","additionalProperties":false,"required":["file","line","quote"],
                        "properties":{"file":{"type":"string"},"line":{"type":"integer","minimum":1},"quote":{"type":"string"}}
                    }}
                }
            }
        });
        schema = Some(serde_json::to_string(&extended)?);
    }
    Ok(schema.unwrap_or_else(|| REVIEW_SCHEMA.to_owned()))
}

fn criteria_schema() -> Result<String, ProviderError> {
    use serde_json::json;
    let mut schema: Value = serde_json::from_str(REVIEW_SCHEMA)?;
    schema["required"] = json!(["summary", "findings", "criteria"]);
    schema["properties"]["criteria"] = json!({
        "type":"array","items":{
            "type":"object","required":["id","evidence"],"additionalProperties":false,
            "properties":{"id":{"type":"string"},"evidence":{"anyOf":[
                {"type":"object","required":["kind","gate"],"additionalProperties":false,
                 "properties":{"kind":{"enum":["gate"]},"gate":{"type":"string"}}},
                {"type":"object","required":["kind","file","line"],"additionalProperties":false,
                 "properties":{"kind":{"enum":["code"]},"file":{"type":"string"},"line":{"type":"integer","minimum":1}}},
                {"type":"object","required":["kind"],"additionalProperties":false,
                 "properties":{"kind":{"enum":["not_proven"]}}}
            ]}}
        }
    });
    Ok(serde_json::to_string(&schema)?)
}

fn plan_schema(topics: bool) -> Result<String, ProviderError> {
    if !topics {
        return Ok(PLAN_SCHEMA.to_owned());
    }
    let mut schema: Value = serde_json::from_str(PLAN_SCHEMA)?;
    schema["required"]
        .as_array_mut()
        .ok_or(ProviderError::InvalidField("required"))?
        .push(Value::from("topics"));
    schema["properties"]["topics"] = serde_json::json!({
        "type":"array","items":{
            "type":"object","additionalProperties":false,"required":["topic","files"],
            "properties":{
                "topic":{"enum":["database","money","sign_in","personal_data","contract"]},
                "files":{"type":"array","items":{"type":"string"}}
            }
        }
    });
    Ok(schema.to_string())
}

fn plan_output(line: &str, event: &Value, topics: bool) -> Result<String, ProviderError> {
    #[derive(Deserialize)]
    struct Reply {
        structured_output: crate::provider::TechnicalPlan,
    }
    // Decode from the original line so duplicate fields cannot replace a path
    // or estimate. Avoid repeating invalid provider text in diagnostics.
    if !event["structured_output"].is_object() {
        return Err(ProviderError::InvalidField("structured_output"));
    }
    let reply: Reply = serde_json::from_str(line).map_err(|_| {
        crate::provider::TechnicalPlan::slice_error(&event["structured_output"]).map_or(
            ProviderError::InvalidField("structured_output"),
            ProviderError::InvalidSlice,
        )
    })?;
    if reply.structured_output.topics.is_some() != topics
        || !reply
            .structured_output
            .topic_shape(&event["structured_output"])?
    {
        return Err(ProviderError::InvalidField("structured_output"));
    }
    Ok(serde_json::to_string(&reply.structured_output)?)
}

fn review_output(event: &Value, require_criteria: bool) -> Result<String, ProviderError> {
    let review = ReviewOutput::deserialize(
        event
            .get("structured_output")
            .ok_or(ProviderError::InvalidField("structured_output"))?,
    )?;
    if review.verdicts.is_some() || review.criteria.is_some() != require_criteria {
        return Err(ProviderError::InvalidField("criteria"));
    }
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

fn started(event: &Value) -> Result<Event, ProviderError> {
    let session = event
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or(ProviderError::InvalidField("session_id"))?
        .to_owned();
    Ok(match event.get("model").and_then(Value::as_str) {
        Some(model) => Event::StartedWithModel {
            session,
            model: model.to_owned(),
        },
        None => Event::Started { session },
    })
}

fn used_tool(event: &Value) -> bool {
    event["message"]["content"]
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_use"))
        || event["event"]["content_block"]["type"] == "tool_use"
        || event["permission_denials"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
}

fn is_edit(name: &Value) -> bool {
    matches!(
        name.as_str(),
        Some("Write" | "Edit" | "MultiEdit" | "NotebookEdit")
    )
}

fn activity(block: &Value) -> Option<Event> {
    match block["type"].as_str()? {
        "thinking" => Some(Activity::Thinking.event(None)),
        "tool_use" => {
            let path = block["input"]["file_path"].as_str();
            match block["name"].as_str()? {
                "Read" => Some(Activity::Reading.event(path)),
                _ if is_edit(&block["name"]) => Some(Activity::Editing.event(path)),
                "Bash" | "PowerShell" => Some(Activity::RunningCommand.event(None)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn command(executable: Option<&str>) -> Command {
    provider_process(executable.unwrap_or(EXECUTABLE), PROVIDER_ENV)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_are_required_only_for_opted_in_planning_calls() -> anyhow::Result<()> {
        let mut adapter = Claude::default();
        adapter.require_plan(true);
        let arguments = |provider: &Claude| -> Result<Vec<String>, ProviderError> {
            let call = provider.invocation(
                &Request {
                    role: Role::Review,
                    checkout: std::path::Path::new("."),
                    prompt: "plan",
                },
                None,
            )?;
            Ok(call
                .command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect())
        };
        let original = arguments(&adapter)?;
        let index = original
            .iter()
            .position(|arg| arg == "--json-schema")
            .unwrap()
            + 1;
        assert_eq!(
            original,
            [
                "--print",
                "--output-format",
                "stream-json",
                "--verbose",
                "--json-schema",
                PLAN_SCHEMA,
                "--restricted",
                "--safe-mode",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--tools",
                "",
                "--permission-mode",
                "dontAsk",
                "--no-chrome"
            ]
        );
        let event = r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"approach":"edit","files":["a"],"reused_code":[],"risks":[],"test_plan":["check"],"open_questions":[],"estimated_lines":1,"topics":[]}}"#;
        assert!(adapter.decode(event).is_err());
        adapter.require_plan_topics(true);
        let schema: Value = serde_json::from_str(&arguments(&adapter)?[index])?;
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&Value::from("topics"))
        );
        assert_eq!(
            schema["properties"]["topics"]["items"]["properties"]["topic"]["enum"],
            serde_json::json!(["database", "money", "sign_in", "personal_data", "contract"])
        );
        assert!(adapter.decode(event)?.is_some());
        adapter.require_plan_topics(false);
        assert_eq!(arguments(&adapter)?, original);
        Ok(())
    }

    #[test]
    fn plan_uses_the_tools_disabled_review_profile() -> anyhow::Result<()> {
        let mut adapter = Claude::default();
        adapter.require_plan(true);
        let invocation = adapter.invocation(
            &Request {
                role: Role::Review,
                checkout: std::path::Path::new("."),
                prompt: "plan",
            },
            None,
        )?;
        let args: Vec<_> = invocation.command.get_args().collect();
        assert!(args.windows(2).any(|pair| pair == ["--tools", ""]));
        let schema = args
            .windows(2)
            .find(|pair| pair[0] == "--json-schema")
            .unwrap()[1];
        assert!(schema.to_str().unwrap().contains("estimated_lines"));
        let event = r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"approach":"edit","files":["a"],"reused_code":[],"risks":[],"test_plan":["check"],"open_questions":[],"estimated_lines":1}}"#;
        assert!(adapter.decode(event)?.is_some());
        let duplicate = event.replace(
            r#""estimated_lines":1"#,
            r#""estimated_lines":99,"estimated_lines":1"#,
        );
        assert!(adapter.decode(&duplicate).is_err());
        let malformed = event.replace(
            r#""estimated_lines":1"#,
            r#""estimated_lines":1,"slices":[{"title":"private text","criteria":false}]"#,
        );
        let error = adapter.decode(&malformed).unwrap_err().to_string();
        assert!(error.contains("slice 1: criteria"), "{error}");
        assert!(!error.contains("private text"));
        adapter.require_plan(false);
        assert!(adapter.decode(event).is_err());
        Ok(())
    }

    #[test]
    fn criteria_schema_is_selected_only_for_enabled_reviews() -> anyhow::Result<()> {
        let legacy = serde_json::json!({"structured_output":{"summary":"checked","findings":[]}});
        let extended = serde_json::json!({"structured_output":{"summary":"checked","findings":[],"criteria":[]}});
        review_output(&legacy, false)?;
        review_output(&extended, true)?;
        assert!(review_output(&extended, false).is_err());
        assert!(review_output(&legacy, true).is_err());
        let original: Value = serde_json::from_str(REVIEW_SCHEMA)?;
        let schema: Value = serde_json::from_str(&criteria_schema()?)?;
        assert!(original["properties"].get("criteria").is_none());
        assert_eq!(
            schema["required"],
            serde_json::json!(["summary", "findings", "criteria"])
        );
        Ok(())
    }

    #[test]
    fn context_reviewer_inherits_the_required_criteria_schema() -> anyhow::Result<()> {
        let mut adapter = Claude::default();
        adapter.require_criteria(true);
        let mut reviewer = adapter.context_reviewer()?;
        let invocation = reviewer.invocation(
            &Request {
                role: Role::Review,
                checkout: std::path::Path::new("."),
                prompt: "review",
            },
            None,
        )?;
        let args: Vec<_> = invocation.command.get_args().collect();
        let schema = args
            .windows(2)
            .find(|pair| pair[0] == "--json-schema")
            .unwrap()[1];
        assert_eq!(schema.to_str(), Some(criteria_schema()?.as_str()));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--tools", "Read,Grep,Glob"])
        );
        let legacy = r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"done","findings":[]}}"#;
        assert!(reviewer.decode(legacy).is_err());
        Ok(())
    }

    #[test]
    fn follow_up_schema_requires_resolutions_alongside_optional_criteria() -> anyhow::Result<()> {
        let mut adapter = Claude::default();
        adapter.require_resolutions(true);
        for criteria in [false, true] {
            adapter.require_criteria(criteria);
            let reviewer = adapter.context_reviewer()?;
            let invocation = reviewer.invocation(
                &Request {
                    role: Role::Review,
                    checkout: std::path::Path::new("."),
                    prompt: "follow up",
                },
                None,
            )?;
            let mut args = invocation.command.get_args();
            args.find(|arg| *arg == "--json-schema").unwrap();
            let schema: Value = serde_json::from_str(args.next().unwrap().to_str().unwrap())?;
            let required = schema["required"].as_array().unwrap();
            assert!(required.iter().any(|field| field == "resolutions"));
            assert_eq!(required.iter().any(|field| field == "criteria"), criteria);
            assert_eq!(
                schema["properties"]["resolutions"]["items"]["properties"]["status"]["enum"],
                serde_json::json!(["fixed", "still_open"])
            );
        }
        Ok(())
    }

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

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn context_requires_confinement_and_only_exposes_read_tools() -> anyhow::Result<()> {
        let help = "--restricted confines the file tools to the working directories --safe-mode --strict-mcp-config --no-session-persistence --json-schema --tools stream-json --permission-mode dontAsk --disable-slash-commands --no-chrome --print --verbose --output-format";
        assert!(supports_context(help));
        for missing in [
            "--tools",
            "--disable-slash-commands",
            "confines",
            "--restricted",
            "--permission-mode",
        ] {
            assert!(!supports_context(&help.replace(missing, "missing")));
        }
        let reviewer = Claude::default().context_reviewer()?;
        let invocation = reviewer.invocation(
            &Request {
                role: Role::Review,
                checkout: std::path::Path::new("."),
                prompt: "review",
            },
            None,
        )?;
        let args: Vec<_> = invocation.command.get_args().collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--tools", "Read,Grep,Glob"])
        );
        assert!(args.iter().any(|arg| *arg == "--disable-slash-commands"));
        assert!(!args.iter().any(|arg| *arg == "--add-dir"));
        Ok(())
    }

    #[test]
    fn unexpected_tools_hold_context_and_denied_edits_are_observable() -> anyhow::Result<()> {
        let mut reviewer = Claude::default().context_reviewer()?;
        for tool in ["Bash", "Write", "WebFetch", "mcp__external"] {
            let init = serde_json::json!({"type":"system","subtype":"init","session_id":"fixture","tools":["Read",tool]});
            assert!(matches!(
                reviewer.decode(&init.to_string()),
                Err(ProviderError::ReviewContext)
            ));
        }
        let denied = reviewer.decode(r#"{"type":"result","permission_denials":[{"tool_name":"Write","tool_input":{"file_path":"source.rs"}}]}"#)?;
        assert_eq!(denied, Some(Activity::Editing.event(Some("source.rs"))));
        Ok(())
    }

    #[test]
    fn all_successful_reads_are_evidence_and_a_later_edit_is_visible() -> anyhow::Result<()> {
        let mut reviewer = Claude::default().context_reviewer()?;
        let _ = reviewer.decode(
            r#"{"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"1","name":"Read","input":{"file_path":"one"}},
            {"type":"tool_use","id":"2","name":"Read","input":{"file_path":"two"}},
            {"type":"tool_use","id":"3","name":"Read","input":{"file_path":"missing"}}]}}"#,
        )?;
        let _ = reviewer.decode(
            r#"{"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"1"},
            {"type":"tool_result","tool_use_id":"2","is_error":false},
            {"type":"tool_result","tool_use_id":"3","is_error":true}]}}"#,
        )?;
        assert_eq!(reviewer.take_review_reads(), ["one", "two"]);
        let event = reviewer.decode(
            r#"{"type":"assistant","message":{"content":[
            {"type":"thinking"},{"type":"tool_use","name":"Edit","input":{"file_path":"one"}}]}}"#,
        )?;
        assert_eq!(event, Some(Activity::Editing.event(Some("one"))));
        Ok(())
    }

    #[test]
    fn verdict_schema_is_strict_and_opt_in() -> anyhow::Result<()> {
        assert_eq!(review_schema(false, false, false)?, REVIEW_SCHEMA);
        let schema: Value = serde_json::from_str(&review_schema(false, false, true)?)?;
        let row = &schema["properties"]["verdicts"]["items"];
        assert_eq!(
            schema["required"],
            serde_json::json!(["summary", "findings", "verdicts"])
        );
        for object in [row, &row["properties"]["evidence"]["items"]] {
            assert_eq!(object["additionalProperties"], false);
            assert_eq!(
                object["required"].as_array().unwrap().len(),
                object["properties"].as_object().unwrap().len()
            );
        }
        Ok(())
    }
}
