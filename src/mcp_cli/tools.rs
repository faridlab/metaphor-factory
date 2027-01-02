use super::{
    Config, Project, Server, draft, known, location, outside_worker, project, protocol, response,
};
use crate::console::{
    data::{self, Question},
    pages,
};
use anyhow::{Result, ensure};
use metaphor_factory::{
    estimate::gate_name,
    history::{self, McpAction as Action, McpCall, Refused},
    run::RunId,
    spend,
    store::Store,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

const CALLS: usize = 60;
const MINUTE: Duration = Duration::from_secs(60);
pub(super) const UNKNOWN: &str =
    "Unknown project. Use a WORKSPACE/PROJECT available to this server.";
const MISSING: &str = "No such run was found.";
const INVALID: &str = "Check the argument names, required values and types in tools/list.";
const OUTCOMES: [&str; 11] = [
    "passed",
    "failed",
    "error",
    "reused",
    "skipped",
    "cancelled",
    "interrupted",
    "timed out",
    "timed_out",
    "unavailable",
    "outdated",
];
const OWNER: &str = "The owner decides in the console or terminal.";

struct Tool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    action: Action,
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

const TOOLS: [Tool; 6] = [
    Tool {
        name: "list_runs",
        title: "Runs",
        description: "Show runs by stage. Optionally narrow to WORKSPACE/PROJECT.",
        action: Action::Runs,
        required: &[],
        optional: &["project"],
    },
    Tool {
        name: "show_run",
        title: "Run details",
        description: "Read a run by number, including steps and findings.",
        action: Action::Run,
        required: &["run"],
        optional: &[],
    },
    Tool {
        name: "list_decisions",
        title: "Waiting decisions",
        description: "What needs the owner's attention? Optionally narrow to WORKSPACE/PROJECT.",
        action: Action::Decisions,
        required: &[],
        optional: &["project"],
    },
    Tool {
        name: "show_gate_results",
        title: "Check results",
        description: "Read check names, outcomes and times for one run.",
        action: Action::Gates,
        required: &["run"],
        optional: &[],
    },
    Tool {
        name: "show_budget",
        title: "Today's budget",
        description: "Read today's recorded spend and budget status.",
        action: Action::Budget,
        required: &[],
        optional: &[],
    },
    Tool {
        name: "prepare_queue_draft",
        title: "Prepare a draft",
        description: "Prepare one local task for the owner to inspect. Nothing starts.",
        action: Action::Draft,
        required: &[
            "workspace",
            "project",
            "environment",
            "tracker",
            "issue",
            "base",
            "policy",
            "task",
        ],
        optional: &["scope"],
    },
];

impl Tool {
    fn definition(&self) -> Value {
        let mut schema = json!({"type":"object","additionalProperties":false});
        for &key in self.required.iter().chain(self.optional) {
            schema["properties"][key] = match key {
                "issue" | "run" => json!({"type":"integer","minimum":1}),
                _ => json!({"type":"string","minLength":1}),
            };
        }
        if !self.required.is_empty() {
            schema["required"] = json!(self.required);
        }
        json!({"name":self.name,"title":self.title,"description":self.description,"inputSchema":schema,
            "annotations":{"readOnlyHint":self.action!=Action::Draft,"destructiveHint":false,
                "idempotentHint":true,"openWorldHint":self.action==Action::Draft}})
    }

    fn valid(&self, args: &Value) -> bool {
        args.as_object().is_some_and(|fields| {
            fields.iter().all(|(name, v)| {
                let key = name.as_str();
                (self.required.contains(&key) || self.optional.contains(&key))
                    && match key {
                        "issue" | "run" => v.as_i64().is_some_and(|n| n > 0),
                        _ => v.as_str().is_some_and(|s| !s.trim().is_empty()),
                    }
            }) && self.required.iter().all(|&k| fields.contains_key(k))
        })
    }
}

pub(super) fn list() -> Vec<Value> {
    TOOLS.iter().map(Tool::definition).collect()
}

fn throttle(server: &mut Server<'_>) -> Option<u64> {
    let now = Instant::now();
    server
        .recent
        .retain(|time| now.duration_since(*time) < MINUTE);
    if server.recent.len() >= CALLS {
        let elapsed = now.duration_since(server.recent[0]);
        return Some(MINUTE.saturating_sub(elapsed).as_secs() + 1);
    }
    server.recent.push_back(now);
    None
}

pub(super) fn target(args: &Value) -> Option<Project> {
    Some((
        args["workspace"].as_str()?.into(),
        args["project"].as_str()?.into(),
    ))
}

fn key(pair: &Project) -> String {
    format!("{}/{}", pair.0, pair.1)
}

pub(super) fn call(
    server: &mut Server<'_>,
    params: &Value,
    client: Option<&Value>,
    stop: &AtomicBool,
) -> Result<Value, Value> {
    let retry = throttle(server);
    let name = params["name"].as_str();
    let tool = TOOLS.iter().find(|t| Some(t.name) == name);
    let action = tool.map_or(Action::Unknown, |t| t.action);
    let empty = json!({});
    let args = params.get("arguments").unwrap_or(&empty);
    let mut config = Config::load(server.path);
    if let Ok(loaded) = &mut config {
        loaded.read_projects.clone_from(&server.scope);
    }
    let mut record = McpCall {
        action,
        client,
        throttled: retry.is_some(),
        ..McpCall::default()
    };
    if let Ok(cfg) = &config {
        let single = cfg.read_projects.as_deref().and_then(|p| match p {
            [only] => Some(only.clone()),
            _ => None,
        });
        let pair = match action {
            Action::Draft => target(args),
            Action::Runs | Action::Decisions => args["project"].as_str().and_then(project),
            _ => None,
        };
        record.project = pair
            .filter(|p| cfg.includes_project(Some(p)))
            .or(single)
            .as_ref()
            .map(key);
    }
    let outcome = history::record_mcp(
        &server.database,
        &mut server.counts,
        &mut record,
        |call, history| {
            catch_unwind(AssertUnwindSafe(|| {
                outside_worker()?;
                if let Some(seconds) = retry {
                    return Err(Refused::Policy(format!(
                        "Too many calls. Try again in {seconds} seconds."
                    ))
                    .into());
                }
                let mut config = config?;
                ensure!(
                    location(config.state_dir())? == server.state,
                    Refused::Evidence("The state folder changed. Restart the server.")
                );
                let _monitor = config.monitor();
                let tool = tool.ok_or(Refused::Evidence("Unknown tool"))?;
                ensure!(tool.valid(args), Refused::Evidence(INVALID));
                if action == Action::Draft {
                    return draft::prepare(&config, server.path, args, stop, history);
                }
                read(&mut config, server.path, call, args)
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("call failed")))
        },
    );
    if name.is_none() || !args.is_object() {
        return Err(protocol::error(-32602, "Invalid params"));
    }
    if tool.is_none() && retry.is_none() {
        return Err(protocol::error(-32602, "Unknown tool"));
    }
    Ok(match outcome {
        Ok(data) => response::tool(data, false),
        Err(error) => response::tool(json!({"error":message(&error)}), true),
    })
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct ConsoleFailure(&'static str);

fn message(error: &anyhow::Error) -> &str {
    if let Some(problem) = error.downcast_ref::<ConsoleFailure>() {
        return problem.0;
    }
    match error.downcast_ref::<Refused>() {
        Some(Refused::Evidence(text)) => text,
        Some(Refused::Policy(text)) => text.as_str(),
        _ => {
            // Opening history can encounter a lock or newer records before the console does.
            let problem = data::Problem::from_error(error);
            if matches!(problem.code, "busy" | "newer_records") {
                problem.message
            } else {
                "Factory could not complete the call. Check configuration and audit history in a terminal."
            }
        }
    }
}

fn read(config: &mut Config, path: &Path, call: &mut McpCall<'_>, args: &Value) -> Result<Value> {
    let question = match call.action {
        Action::Budget => return budget(config),
        Action::Runs | Action::Decisions => {
            if let Some(name) = args["project"].as_str() {
                let pair = project(name).ok_or(Refused::Evidence(UNKNOWN))?;
                ensure!(
                    config.includes_project(Some(&pair)) && known(config, &pair)?,
                    Refused::Evidence(UNKNOWN)
                );
                config.read_projects = Some(vec![pair]);
            }
            if call.action == Action::Runs {
                Question::Work(None, None)
            } else {
                Question::Decisions
            }
        }
        Action::Run | Action::Gates => {
            let id: RunId = args["run"].to_string().parse()?;
            let store = data::read(config)?.ok_or(Refused::Evidence(MISSING))?;
            let before = id
                .get()
                .checked_add(1)
                .and_then(|n| n.to_string().parse().ok());
            let entry = store
                .run_page(before, Some(1))?
                .into_iter()
                .find(|r| r.id.get() == id.get() && config.includes_project(r.project.as_ref()))
                .ok_or(Refused::Evidence(MISSING))?;
            call.run = Some(id);
            call.project = entry.project.as_ref().map(key);
            if call.action == Action::Gates {
                return gates(config, &store, id);
            }
            Question::Run(id)
        }
        _ => unreachable!(),
    };
    let mut data =
        data::answer(config, path, &question).map_err(|p| ConsoleFailure(p.message))?["data"]
            .take();
    data["note"] = json!(OWNER);
    Ok(data)
}

fn budget(config: &Config) -> Result<Value> {
    let store = data::read(config)?;
    let mut report = spend::report(
        store.as_ref(),
        None,
        None,
        &config.provider_limits,
        &config.providers,
    )?;
    if config.read_projects.is_none() {
        return Ok(report);
    }
    let mut rows = report["by_project"].take();
    if let Some(projects) = rows.as_array_mut() {
        projects.retain(|row| config.includes_project(target(row).as_ref()));
    }
    let mut limits = Vec::new();
    let budget = &report["budget"];
    for group in std::iter::once(budget).chain(budget["providers"].as_array().into_iter().flatten())
    {
        for (name, value) in group.as_object().into_iter().flatten() {
            if let Some(reached) = value["reached"].as_bool() {
                limits.push(json!({"name":name,"reached":reached}));
            }
        }
    }
    Ok(
        json!({"period":report["period"],"by_project":rows,"limits":limits,
        "note":"Spend covers the selected projects. Shared limits show only whether they are reached. Amounts used and left, provider names, models, roles and issues can include other projects."}),
    )
}

fn gates(config: &Config, store: &Store, id: RunId) -> Result<Value> {
    use data::{
        steps::{Checks, Outcome},
        text::Clock,
    };
    let audit = config.audit(store, id)?;
    let first = store.events_after(id, 0)?;
    let clock = Clock::new()?;
    let checks = Checks::read(store, &audit, &first, &clock)?;
    let mut rows = BTreeMap::new();
    pages::visit_events(store, id, &first, |event| {
        let outcome = match event.name.as_str() {
            "gate_started" | "baseline_started" => "running",
            "gate_finished" | "baseline_finished" => event
                .result
                .as_deref()
                .filter(|value| OUTCOMES.contains(value))
                .unwrap_or("unknown"),
            _ => return,
        };
        let name = gate_name(event.summary.as_deref().unwrap_or_default());
        rows.insert(
            name.to_owned(),
            json!({"name":name,"outcome":outcome,
            "duration_ms":event.duration_ms,"observed_at":clock.time(&event.observed_at)}),
        );
    })?;
    // The console also accounts for baseline records and decisions without
    // timing evidence. Preserve specific event results such as timeouts.
    for (name, outcome) in checks.latest {
        let row = rows
            .entry(name)
            .or_insert_with_key(|name| json!({"name":name,"duration_ms":null,"observed_at":null}));
        let detailed = row["outcome"].as_str();
        let status = match outcome {
            Outcome::Passed if detailed == Some("reused") => continue,
            Outcome::Passed => "passed",
            Outcome::Failed if matches!(detailed, Some("error" | "timed out" | "timed_out")) => {
                continue;
            }
            Outcome::Failed => "failed",
            Outcome::Interrupted if detailed == Some("cancelled") => continue,
            Outcome::Interrupted => "interrupted",
            Outcome::Open => "running",
            Outcome::Unknown if detailed.is_some() => continue,
            Outcome::Unknown => "unknown",
        };
        row["outcome"] = json!(status);
    }
    Ok(json!({"run":id,"total":rows.len(),"items":rows.into_values().collect::<Vec<_>>()}))
}
