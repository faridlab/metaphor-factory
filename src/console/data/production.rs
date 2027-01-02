use super::{Clock, Config, List, Path, Store, Value, Words, command, json, name};
use metaphor_factory::{recovery::Controls, workflow::weekly::deploy};
use std::collections::BTreeSet;
mod inbox;
mod incident;
#[cfg(test)]
mod tests;
pub(super) use inbox::waiting;

pub(super) fn time(clock: &Clock, v: &Value) -> Option<String> {
    v.as_i64().and_then(|n| clock.unix(n))
}
pub(super) fn label(value: &Value) -> Option<String> {
    value.as_str().map(name)
}
fn detail(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    if text.split_whitespace().any(|word| {
        metaphor_factory::commands::provider_label(word) != word
            || word
                .split_once('@')
                .is_some_and(|(prefix, domain)| !prefix.is_empty() && domain.contains('.'))
    }) {
        return Some("[withheld]".into());
    }
    Some(name(text))
}

// A service belongs to the project that receives its fixes. Unassigned
// services are visible only to readers who can see every project.
fn visible(config: &Config, key: Option<&str>) -> bool {
    let project = key
        .and_then(|name| config.watch.as_ref()?.hotfix(name))
        .map(|fix| (fix.workspace.clone(), fix.project.clone()));
    config.includes_project(project.as_ref())
}

fn controls(config: &Config) -> Controls<'_> {
    Controls {
        deployments: &config.deployments,
        watch: config.watch.as_ref(),
        approval: config.approval.as_ref(),
    }
}

fn watcher(path: &Path, data: &Value, clock: &Clock) -> Value {
    let summary = &data["summary"];
    let state = match summary["state"].as_str() {
        Some("watching") => Words::new("watching", "Watching"),
        Some("off") => Words::new("off", "The watcher was switched off."),
        Some("stopped") => Words::new(
            "stopped",
            "The watcher stopped. No new readings are available.",
        ),
        _ => Words::new("never_started", "The watcher has never started."),
    };
    let mut gaps = List::empty();
    for pair in data["gaps"].as_array().into_iter().flatten() {
        gaps.total = pair[2]
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or_default();
        gaps.items
            .push(json!({"started_at":time(clock,&pair[0]),"ended_at":time(clock,&pair[1])}));
    }
    let action = (state.code != "watching").then(|| {
        json!({
            "label": "Inspect the watcher",
            "sentence": "Read the last watcher status.",
            "refused":false,"command": command(path, "watch status")
        })
    });
    json!({"state":state,"heartbeat_at":time(clock,&summary["beat"]),"stale_after_seconds":summary["stale_after"],
 "off_reason":detail(&summary["reason"]),"gaps":gaps,"action":action})
}

fn target(config: &Config, clock: &Clock, data: &Value, key: &str) -> Value {
    let saved = &data["targets"][key];
    let settings = config.deployments.get(key);
    let production =
        settings.is_some_and(deploy::Target::production) || saved["production"] == true;
    let state = &saved["state"];
    let live = data["summary"]["state"] == "watching"
        && data["ready"] == true
        && state["at"]
            .as_i64()
            .zip(data["summary"]["stale_after"].as_i64())
            .is_some_and(|(at, age)| {
                data["now"]
                    .as_i64()
                    .is_some_and(|now| (at..=at.saturating_add(age)).contains(&now))
            });
    let receipts = deploy::recorded(config.state_dir(), key)
        .ok()
        .filter(|rows| rows.first().is_none_or(Value::is_object));
    let health = if receipts.is_none() || (!saved.is_null() && !state.is_object()) {
        Words::new(
            "unknown",
            "The saved reading or deployment receipt cannot be read.",
        )
    } else {
        match (live, state["health"].as_str()) {
            (true, Some("healthy")) => Words::new("healthy", "The last checks passed."),
            (true, Some("failing")) => Words::new("failing", "A service check failed."),
            _ => Words::new("unknown", "No current reading is available."),
        }
    };
    let deployed = receipts
        .as_ref()
        .and_then(|rows| rows.iter().find(|r| r["phase"] == "verified"));
    let until = if production {
        None
    } else {
        time(clock, &data["rules"][key])
    };
    let mut recovery = if config.watch.as_ref().is_none_or(|w| !w.can_recover(key)) {
        json!(Words::new(
            "watch_only",
            "The watcher only measures this service."
        ))
    } else if until.is_some() {
        json!(Words::new(
            "standing_rule",
            "A signed rule permits the listed test recovery steps."
        ))
    } else {
        json!(Words::new(
            "ask_every_time",
            "Each recovery needs individual approval."
        ))
    };
    recovery["until"] = json!(until);
    json!({"name":name(key),"project":null,"workspace":null,"production":production,"health":health,
 "last_reading_at":time(clock,&state["at"]),"blind_since":time(clock,&state["blind_since"]),
 "version":deployed.and_then(|r|label(&r["release"]["version"])),
 "deployed_at":deployed.and_then(|r|time(clock,&r["update"]["finished"])),"recovery":recovery})
}

pub(super) fn read(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Value> {
    let mut names = BTreeSet::new();
    if let Some(settings) = &config.watch {
        names.extend(settings.names().filter(|key| visible(config, Some(key))));
    }
    let scope = config
        .read_projects
        .as_ref()
        .map(|_| names.iter().copied().collect::<Vec<_>>());
    let data = store
        .map(|s| s.production_records(&controls(config), scope.as_deref()))
        .transpose()?
        .unwrap_or_default();
    if let Some(map) = data["targets"].as_object() {
        names.extend(map.keys().map(String::as_str));
    }
    let targets = List {
        total: names.len(),
        items: names
            .into_iter()
            .take(100)
            .map(|key| {
                let mut item = target(config, clock, &data, key);
                if let Some(fix) = config.watch.as_ref().and_then(|w| w.hotfix(key)) {
                    item["workspace"] = json!(name(&fix.workspace));
                    item["project"] = json!(name(&fix.project));
                } else if let Some(t) = config.deployments.get(key) {
                    super::releases::location(&mut item, config, path, &data, t.repository());
                }
                item
            })
            .collect(),
    };
    let mut open = List::empty();
    let mut closed = List::empty();
    for item in data["incidents"].as_array().into_iter().flatten() {
        let list = if item["closed"].is_null() {
            &mut open
        } else {
            &mut closed
        };
        list.total = usize::try_from(item["total"].as_u64().unwrap_or_default())?;
        list.items.push(incident::view(path, item, &data, clock));
    }
    Ok(json!({"watcher":watcher(path,&data,clock),"targets":targets,"open":open,"closed":closed}))
}
