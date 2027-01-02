use super::{Clock, Config, List, Policy, PolicyUse, Team, Value, Words, change, json, safe};
use metaphor_factory::{
    agent::{Agent, Catalogue},
    model_policy::Provider,
    provider::Role,
    registry::Entry,
};

pub(super) struct Source<'a> {
    pub config_path: &'a std::path::Path,
    pub record: &'a PolicyUse,
    pub policy: &'a Policy,
    pub file: &'a str,
    pub facts: &'a Value,
    pub config: &'a Config,
    pub clock: &'a Clock,
}

pub(super) fn provider(value: &str) -> String {
    safe(metaphor_factory::commands::provider_label(value))
}

pub(super) fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(safe)
        .collect()
}

fn profile(adapter: Provider, writer: bool, files: bool) -> Words {
    match (adapter, writer, files) {
        (Provider::Generic, _, _) => Words::new(
            "unknown",
            "The external command determines which tools it can use.",
        ),
        (Provider::Codex, true, _) => Words::new(
            "sandbox",
            "The provider edits files and runs commands in its sandbox.",
        ),
        (Provider::Claude, true, _) => Words::new(
            "edit",
            "The provider can edit files. It cannot run shell commands.",
        ),
        (_, false, true) => Words::new(
            "read",
            "The prompt includes guidance from the base commit. The reviewer can read a filtered copy of the tested commit.",
        ),
        (_, false, false) => Words::new(
            "none",
            "The provider receives the prompt with tools disabled.",
        ),
    }
}

fn agent_info(agent: &Agent) -> Value {
    let identity = agent.identity();
    let definition = agent.definition();
    let origin = if definition.is_some() {
        Words::new("built_in", "Factory includes this agent.")
    } else {
        Words::new(
            "imported",
            "The configuration pins this agent by version and digest.",
        )
    };
    json!({"id":safe(&identity.id),"version":safe(&identity.version),"sha256":identity.sha256,
        "responsibilities":safe(agent.responsibilities()),"definition":definition,"origin":origin})
}

fn reason(code: &str) -> Words {
    match code {
        "rate_limited" => Words::new("rate_limit", "The provider reached its rate limit."),
        "signed_out" => Words::new("signed_out", "The provider needs a sign-in."),
        "not_installed" => Words::new("not_installed", "The provider is not installed."),
        "unavailable" => Words::new("unavailable", "The provider was unavailable."),
        "review_independence" => Words::new(
            "review_independence",
            "The change needs an independent reviewer.",
        ),
        _ => Words::new("unreadable", "The reason cannot be read."),
    }
}

impl Source<'_> {
    fn alternatives(&self, role: Role, key: &str) -> List<Value> {
        let Some(plan) = self.policy.substitute_plan() else {
            return List::empty();
        };
        let mut items = Vec::new();
        for item in plan[key].as_array().into_iter().flatten() {
            let Some(id) = item["provider"].as_str() else {
                continue;
            };
            let entries = self.config.providers.entries();
            let Some(entry) = entries.iter().find(|entry| entry.id == id) else {
                continue;
            };
            let tools = profile(
                entry.adapter,
                role == Role::Implement,
                self.policy.review_with_files(),
            );
            items.push(json!({
                "provider":provider(id),
                "model":self.policy.substitute_model(role,id).map(safe),
                "tools":(tools.code!="unknown").then_some(tools.sentence)
            }));
        }
        List::bounded(items)
    }

    fn active(&self, key: &str, choices: &List<Value>) -> Option<Value> {
        let item = self
            .record
            .switches
            .iter()
            .find(|item| item["role"] == key)?;
        let replacement = provider(item["provider"].as_str()?);
        let choice = choices
            .items
            .iter()
            .find(|row| row["provider"] == replacement)?;
        let stamp = item["at"]
            .as_str()
            .and_then(|value| self.clock.seconds(value));
        let retry = stamp
            .zip(item["wait"].as_i64())
            .and_then(|(at, wait)| at.checked_add(wait));
        Some(
            json!({"provider":choice["provider"],"model":choice["model"],
            "instead_of":provider(item["instead_of"].as_str()?),"reason":reason(item["reason"].as_str()?),
            "since":stamp.and_then(|t|self.clock.unix(t)),"retry_at":retry.and_then(|t|self.clock.unix(t)),
            "run_id":item["run_id"]}),
        )
    }

    pub(super) fn append(&self, team: &mut Team, [writer, reader]: [&Entry; 2]) {
        if let Some([author, critic]) = self.policy.report_pair() {
            if let Ok(catalogue) = Catalogue::load(&[]) {
                self.push(
                    team,
                    Words::new("implement", "Report author"),
                    writer,
                    catalogue.get(author).ok(),
                );
                self.push(
                    team,
                    Words::new("review", "Report reviewer"),
                    reader,
                    catalogue.get(critic).ok(),
                );
            }
            return;
        }
        if !self.facts["planning"].is_null() {
            self.push(team, Words::new("plan", "Planner"), reader, None);
        }
        self.push(
            team,
            Words::new("implement", "Implementer"),
            writer,
            self.policy.role_agent(Role::Implement),
        );
        self.push(
            team,
            Words::new("review", "Reviewer"),
            reader,
            self.policy.role_agent(Role::Review),
        );
    }

    fn label(&self, role: Words) -> Value {
        let mut label = json!(role);
        let names = strings(&self.facts["reviewers"]);
        if role.code == "review" && !names.is_empty() {
            label["sentence"] = json!(format!(
                "Reviewer with parallel reviews for {}",
                names.join(", ")
            ));
        }
        label
    }

    fn notices(&self, team: &mut Team, active: Option<&Value>, unnamed: bool, role: Words) {
        if let Some(item) = active {
            team.look(
                Words::new(
                    "substitute_in_use",
                    "An unfinished run uses a substitute provider.",
                ),
                Some(self.file),
                item["run_id"].as_i64().unwrap_or(self.record.run),
                "providers.fallback",
            );
            if let Some(look) = team.looks.last_mut() {
                look["at"] = item["retry_at"]
                    .as_str()
                    .map_or_else(|| item["since"].clone(), Value::from);
                look["detail"] = json!(format!(
                    "{} replaces {} on run {}. {}",
                    item["provider"].as_str().unwrap_or_default(),
                    item["instead_of"].as_str().unwrap_or_default(),
                    item["run_id"],
                    item["reason"]["sentence"].as_str().unwrap_or_default()
                ));
                look["change"] = json!({"label":"Check the queue","sentence":"Read the current queue status.","command":super::super::text::command(self.config_path, "queue status"),"file":self.file});
            }
        }
        if unnamed && role.code != "plan" && !self.policy.has_fallback() {
            team.look(
                Words::new(
                    "role_without_agent",
                    "A role uses the default instructions without a named agent.",
                ),
                Some(self.file),
                self.record.run,
                if role.code == "implement" {
                    "agents.implement"
                } else {
                    "agents.review"
                },
            );
            if let Some(look) = team.looks.last_mut() {
                look["detail"] = json!(role.sentence);
                look["change"] = json!({"label":"List agents","sentence":"Read the agent catalogue.","command":super::super::text::command(self.config_path, "agent list"),"file":self.file});
            }
        }
    }

    fn push(&self, team: &mut Team, role: Words, entry: &Entry, agent: Option<&Agent>) {
        let planning = role.code == "plan";
        let position = if role.code == "implement" {
            Role::Implement
        } else {
            Role::Review
        };
        let writer = position == Role::Implement && !self.policy.is_report();
        let files = !planning && !self.policy.is_report() && self.policy.review_with_files();
        let tools = profile(entry.adapter, writer, files);
        let access = if writer {
            Words::new(
                "workspace",
                "Factory checks the changed files against the allowed paths.",
            )
        } else if entry.adapter == Provider::Generic {
            Words::new("unknown", "The external command sets its own permissions.")
        } else {
            Words::new("none", "This role cannot write to the project.")
        };
        let alternatives = self.alternatives(position, role.code);
        let active = self.active(role.code, &alternatives);
        self.notices(team, active.as_ref(), agent.is_none(), role);
        let note = if agent.is_some() {
            None
        } else if planning {
            Some("The planner uses separate instructions without a named agent.")
        } else if self.policy.has_fallback() {
            Some("A policy with substitutes cannot name an agent.")
        } else {
            Some("This role uses the default instructions. No agent is named.")
        };
        let timeout = if planning {
            self.facts["timeout"].clone()
        } else {
            json!(self.policy.role_timeout(position, agent))
        };
        let paths = if writer {
            strings(&self.facts["paths"])
        } else {
            Vec::new()
        };
        let projects: Vec<_> = self.record.projects.iter().map(|s| safe(s)).collect();
        let key = if planning {
            "planning"
        } else if self.policy.is_report() {
            "workflow"
        } else if writer {
            "agents.implement and providers.current.implement"
        } else {
            "agents.review and providers.current.review"
        };
        let label = self.label(role);
        let network = match (entry.adapter, writer) {
            (Provider::Generic, _) => None,
            (Provider::Codex, true) => {
                Some("The provider contacts its service. Sandbox commands have no network access.")
            }
            _ => Some("The provider contacts its model service."),
        };
        team.roles.push(json!({"policy":self.file.strip_suffix(".json").unwrap_or(self.file),"file":self.file,"projects":projects,
            "role":label,"agent":agent.map(agent_info),"agent_note":note,
            "provider":{"id":provider(&entry.id),"adapter":entry.adapter},"model":self.policy.role_model(position).map(safe),
            "substitutes":alternatives,"substitute_in_use":active,"tools":tools,"writes":access,
            "write_paths":paths,"network":network,"limits":{"timeout_seconds":timeout,
                "attempts":if writer {self.facts["attempts"].as_u64()} else if planning {Some(1)} else {None},
                "repairs_after_checks":writer.then_some(&self.facts["gate_attempts"]),
                "repairs_after_review":writer.then_some(&self.facts["review_rounds"])},
            "change":change(Some(self.file),key)}));
    }
}
