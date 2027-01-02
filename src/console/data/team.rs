//! Describe only the policy and provider settings available without dispatch.
use super::{Clock, Config, List, Path, Store, Value, Words, json};
use metaphor_factory::{limits::Scope, queue::PolicyUse, workflow::Policy};

mod actions;
mod roles;

use super::name as safe;
fn display(root: &Path, path: &Path) -> String {
    let resolved = path
        .parent()
        .and_then(|dir| dir.canonicalize().ok())
        .zip(path.file_name())
        .map(|(dir, file)| dir.join(file));
    resolved
        .as_deref()
        .unwrap_or(path)
        .strip_prefix(root)
        .ok()
        .filter(|p| {
            p.components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        })
        .and_then(Path::to_str)
        .map_or_else(|| file_name(path), safe)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|v| v.to_str())
        .map_or_else(|| "[withheld]".into(), safe)
}

fn change(file: Option<&str>, key: &str) -> Value {
    let (label, sentence) = if file.is_some() {
        (
            "Edit the file",
            format!("Check {key} in this file. There is no command to edit this setting."),
        )
    } else {
        ("Check the rule", key.to_owned())
    };
    json!({"label":label,"sentence":sentence,"command":null,"file":file})
}

fn limits(config: &Config, file: &str) -> List<Value> {
    let budget = |scope| {
        config
            .provider_limits
            .get(&scope)
            .copied()
            .unwrap_or_default()
    };
    let run = budget(Scope::Run);
    let day = budget(Scope::Day);
    let decisions = &config.decision_limits;
    let mut items = Vec::new();
    for (code, label, value, unit, key) in [
        (
            "run_cost",
            "Cost per run",
            json!(run.cost_usd),
            "usd",
            "provider_limits.run.cost_usd",
        ),
        (
            "day_cost",
            "Cost per local day",
            json!(day.cost_usd),
            "usd",
            "provider_limits.day.cost_usd",
        ),
        (
            "run_attempts",
            "Calls per run",
            json!(run.attempts),
            "calls",
            "provider_limits.run.attempts",
        ),
        (
            "day_attempts",
            "Calls per local day",
            json!(day.attempts),
            "calls",
            "provider_limits.day.attempts",
        ),
        (
            "open_decisions",
            "Open decisions in the queue",
            json!(decisions.total),
            "decisions",
            "decision_limits.total",
        ),
    ] {
        let key = key.replacen("provider_limits", config.limits_key, 1);
        let sentence = if value.is_null() {
            "No limit is set.".to_owned()
        } else if code == "open_decisions" {
            format!(
                "The queue also limits open decisions to {} per project (decision_limits.per_project).",
                decisions.per_project
            )
        } else {
            format!("{label} across all providers. A provider can also have its own limit.")
        };
        items.push(json!({"code":code,"label":label,"value":value,"unit":unit,"key":key,"file":file,"sentence":sentence}));
    }
    List::bounded(items)
}

#[derive(Default)]
struct Team {
    roles: Vec<Value>,
    looks: Vec<Value>,
    policies: Vec<(String, Value)>,
}

impl Team {
    fn look(&mut self, words: Words, file: Option<&str>, run: i64, key: &str) {
        self.looks.push(
            json!({"code":words.code,"sentence":words.sentence,"detail":null,"file":file,
            "run_id":run,"at":null,"change":change(file,key)}),
        );
    }

    fn add(
        &mut self,
        config: &Config,
        record: &PolicyUse,
        root: &Path,
        config_path: &Path,
        clock: &Clock,
    ) {
        let Some(path) = &record.path else {
            self.look(
                Words::new("unreadable", "The policy request cannot be read."),
                None,
                record.run,
                "Check the saved run request. There is no policy file to edit here.",
            );
            return;
        };
        let path = root.join(path);
        let file = display(root, &path);
        let mut warn = |words| {
            self.look(
                words,
                Some(&file),
                record.run,
                "the policy and its workflow",
            );
        };
        if path.try_exists().is_ok_and(|exists| !exists) {
            warn(Words::new("missing", "The policy file is missing."));
            return;
        }
        let Some(bytes) = path
            .is_file()
            .then_some(&path)
            .and_then(|file| crate::read_input(file).ok())
        else {
            warn(Words::new("unreadable", "The policy file cannot be read."));
            return;
        };
        let Ok(mut policy) = Policy::decode_with_workflows(&bytes, &config.workflows) else {
            warn(Words::new(
                "unreadable",
                "The policy or its workflow cannot be read or is invalid.",
            ));
            return;
        };
        if record
            .digest
            .as_deref()
            .is_some_and(|d| d != policy.policy_digest())
        {
            warn(Words::new(
                "changed",
                "The policy changed after the recorded run. These are the present settings.",
            ));
        }
        if record.digest.is_none() {
            warn(Words::new(
                "unverified",
                "The record has no policy digest. These are the current file settings.",
            ));
        }
        let facts = policy.team_settings();
        if policy.needs_route() {
            warn(Words::new(
                "routing",
                "The policy selects the team from committed project files. The selected roles are not known.",
            ));
        } else {
            let Ok(pair) = policy.resolve_with_agents(&config.providers, &config.agents) else {
                warn(Words::new(
                    "unreadable",
                    "The policy cannot use its configured agents or providers.",
                ));
                return;
            };
            let source = roles::Source {
                config_path,
                record,
                policy: &policy,
                file: &file,
                facts: &facts,
                config,
                clock,
            };
            source.append(self, pair);
        }
        self.policies.push((file, facts));
    }
}

pub(super) fn read(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Value> {
    let file = file_name(path);
    let records = store
        .map(Store::recent_policies)
        .transpose()?
        .unwrap_or_default();
    let mut team = Team::default();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let folder = parent.canonicalize()?;
    let root = folder.as_path();
    for record in &records {
        team.add(config, record, root, path, clock);
    }
    let count = records.first().map_or(0, |r| r.count);
    let mut names: Vec<_> = records
        .iter()
        .filter_map(|r| r.path.as_ref())
        .take(3)
        .map(|p| {
            let file = display(root, &root.join(p));
            file.strip_suffix(".json").unwrap_or(&file).to_owned()
        })
        .collect();
    let left = count.saturating_sub(u32::try_from(names.len())?);
    if left > 0 {
        names.push(format!("{left} more"));
    }
    let sentence = if let Some(last) = names.pop() {
        let prefix = if names.is_empty() {
            String::new()
        } else {
            format!("{} and ", names.join(", "))
        };
        format!("Policies used in the last 30 days: {prefix}{last}.")
    } else {
        "No policy use was recorded in the last 30 days.".into()
    };
    for look in &mut team.looks {
        if look["code"] == "changed" {
            look["sentence"] = json!(format!(
                "The file changed after run {} used it. These are the present settings.",
                look["run_id"]
            ));
        }
    }
    let state = Words::new("current", "Factory read the current settings.");
    Ok(
        json!({"configuration":{"file":file,"state":state},"policies_sentence":sentence,
        "limits":limits(config,&file),"actions":actions::list(config,&file,&team.policies),
        "rules":actions::rules(config,&file,&team.policies),"precedence":actions::precedence(),
        "looks":List::bounded(team.looks),"roles":List::bounded(team.roles)}),
    )
}
