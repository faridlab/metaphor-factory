use super::{
    Clock, Config, List, Store, Value, Words, json, name,
    options::argument,
    production::{label, time},
    text::local,
};
use metaphor_factory::workflow::weekly::deploy::{self, Target};
use std::{cmp::Reverse, path::Path};

pub(super) fn location(row: &mut Value, config: &Config, path: &Path, data: &Value, repo: &str) {
    let Some(settings) = config.releases.get(repo) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    let Ok(root) = parent.join(settings.checkout()).canonicalize() else {
        return;
    };
    if let Some(key) = root.to_str() {
        let space = &data["spaces"][key];
        if space.is_object() {
            row["workspace"] = json!(label(&space["workspace"]));
            row["project"] = json!(label(&space["project"]));
            return;
        }
    }
    let mut names = config.workspaces.iter().filter(|(_, w)| {
        w.source == crate::workspace::ProjectSource::Git
            && w.root.canonicalize().is_ok_and(|p| p == root)
    });
    if let Some((id, _)) = names.next()
        && names.next().is_none()
    {
        row["workspace"] = json!(name(id));
        row["project"] = json!(".");
    }
}

fn gates(checks: &Value) -> List<Value> {
    let mut items = Vec::new();
    for row in checks["gates"].as_array().into_iter().flatten() {
        let outcome = match row["outcome"].as_str() {
            Some("passed") => Words::new("passed", "Passed."),
            Some("failed") => Words::new("failed", "Failed."),
            Some("skipped") => Words::new("skipped", "Skipped."),
            _ => Words::new("unknown", "The outcome cannot be read."),
        };
        let title = label(&row["name"]).unwrap_or_default();
        items.push(json!({"name":title,"label":title,"outcome":outcome}));
    }
    List::bounded(items)
}

fn weekly(config: &Config, clock: &Clock) -> Option<Value> {
    let report = config.weekly.as_ref()?.recorded(config.state_dir()).ok()?;
    let monday = time(clock, &report["monday"]).unwrap_or_default();
    let items=report["repositories"].as_object()?.iter().map(|(repo,row)|{
    let status=match row["status"].as_str(){
        Some("green")=>Words::new("green","The recorded checks passed."),
        Some("unreadable")=>Words::new("red","The weekly report cannot be read."),
        Some("red")=>Words::new("red","Checks failed or the saved evidence cannot be verified."),
        _=>Words::new("skipped","No matching check result is available.")
    };
    json!({"repository":name(repo),"status":status,"revision":label(&row["revision"]),"checked_at":null,"gates":gates(row)})
 }).collect();
    Some(
        json!({"week_of":monday.get(..10).unwrap_or_default(),"repositories":List::bounded(items)}),
    )
}

fn contents(record: &Value, links: &Value) -> List<Value> {
    let runs = &links["runs"][record["source"].as_str().unwrap_or_default()];
    List::bounded(record["entries"].as_array().into_iter().flatten().map(|item|{
    let found=&runs[item["issue"].to_string()][item["commit"].as_str().unwrap_or_default()];
    let kind=label(&item["kind"]);
    json!({"issue":item["issue"].as_u64(),"tracker":label(&found["tracker"]),"run_id":found["run_id"],"title":null,
        "commit":label(&item["commit"]),"kind":{"code":kind,"sentence":label(&item["reason"]).or(kind.clone())}})
 }).collect())
}

fn release_gates(record: &Value) -> List<Value> {
    let mut rows = gates(&record["checks"]);
    for key in ["build", "install", "upgrade"] {
        if record[key].is_object() {
            let passed = key == "build" || record[key]["outcome"] == "passed";
            let outcome = if passed {
                Words::new("passed", "Passed.")
            } else {
                Words::new("unknown", "No passing result was recorded.")
            };
            rows.total += 1;
            if rows.items.len() < 100 {
                rows.items
                    .push(json!({"name":key,"label":key,"outcome":outcome}));
            }
        }
    }
    rows
}

fn signature(target: Option<&str>, signed: bool, at: Option<String>) -> Value {
    let (code, title) = if target.is_none() {
        ("release_approval", "Approve the release")
    } else {
        ("deployment_approval", "Approve production deployment")
    };
    let state = if signed {
        Words::new("signed", "Approval recorded.")
    } else {
        Words::new("not_signed", "No approval is recorded.")
    };
    json!({"code":code,"label":title,"target":target.map(name),"state":state,"by":signed.then_some("owner"),"signed_at":at})
}

fn prepared(
    repo: &str,
    latest: &Value,
    links: &Value,
    signatures: Vec<Value>,
    clock: &Clock,
) -> Value {
    let record = &latest["record"];
    let approval = &latest["approval"];
    let valid = record.is_object();
    let state = if !valid {
        Words::new(
            "unreadable",
            "The release evidence cannot be trusted. Check the saved files.",
        )
    } else if approval.is_object() {
        Words::new(
            "approved",
            "The release is approved. Deployment is separate.",
        )
    } else {
        Words::new("waiting_for_approval", "No release approval is recorded.")
    };
    let mut steps = vec![signature(
        None,
        approval.is_object(),
        time(clock, &approval["at"]),
    )];
    steps.extend(signatures);
    let files = record["build"]["files"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, file)| {
            let size = file["size"].as_u64()?;
            let sha256 = label(&file["sha256"])?;
            Some(json!({"name":name(key),"size_bytes":size,"sha256":sha256}))
        })
        .collect();
    let base = record["base"]
        .as_array()
        .filter(|a| a.len() == 3 && a.iter().all(Value::is_u64))
        .map(|v| format!("{}.{}.{}", v[0], v[1], v[2]));
    let digest = latest["digest"].as_str().unwrap_or_default();
    let fixes = List::bounded(
        links["fixes"][digest]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    let command = argument(repo)
        .filter(|_| valid)
        .map(|arg| local(&format!("release show {arg}")))
        .unwrap_or_default();
    json!({"repository":name(repo),"workspace":null,"project":null,"version":label(&record["version"]).unwrap_or_default(),
 "previous_version":base,"tag":label(&record["tag"]).unwrap_or_default(),"commit":label(&record["commit"]).unwrap_or_default(),
 "digest":digest,"state":state,"checked_at":null,"contents":contents(record,links),"files":List::bounded(files),
 "gates":release_gates(record),"database":null,"hotfixes":{"code":"recorded","sentence":"Only fixes linked to this release are listed.",
 "items":fixes.items,"total":fixes.total},"steps":steps,"check_command":command})
}

fn phase(value: &Value) -> Words {
    match value.as_str() {
        Some("verified") => Words::new("verified", "The deployment checks passed."),
        Some("started") => Words::new("started", "The deployment started."),
        Some("proposed") => Words::new("proposed", "A return was proposed."),
        Some("returning") => Words::new("returning", "A return started."),
        Some("restored") => Words::new("restored", "The previous version was restored."),
        Some("practised") => Words::new("practised", "Practice completed."),
        Some("practice_failed") => Words::new("practice_failed", "Practice failed."),
        Some("drilling") => Words::new("drilling", "Practice started."),
        Some("settled") => Words::new("settled", "The deployment was settled manually."),
        Some("blocked") => Words::new("blocked", "The deployment is blocked."),
        _ => Words::new("unreadable", "The deployment receipt cannot be trusted."),
    }
}
fn millis(clock: &Clock, value: &Value) -> Option<String> {
    clock.unix(value.as_i64()? / 1000)
}

fn deployment(
    key: &str,
    target: &Target,
    row: &Value,
    rollback: &Value,
    newest: bool,
    clock: &Clock,
) -> Value {
    let release = &row["release"];
    let database = match release["migrations"].as_str() {
        Some("unchanged") => Words::new("unchanged", "The migration files were unchanged."),
        Some("changed") => Words::new("changed", "The migration files changed."),
        _ => Words::new("unknown", "The migration comparison is not known."),
    };
    let offered = rollback.is_object()
        && rollback["deployment"] == row["receipt"]
        && rollback["from"] == release["version"]
        && rollback["to"] == row["previous"];
    let way = (newest && row.is_object()).then(|| {
        let sentence = if offered {
            "The watcher proposes a return. Owner approval is required."
        } else {
            "There is no matching open rollback proposal."
        };
        json!({
            "offered":offered, "sentence":sentence,
            "returns":format!("Previous version {}.",label(&row["previous"]).unwrap_or_default()),
            "loses":"The exact changes removed are not known.", "removes_fixes":null
        })
    });
    json!({"target":name(key),"kind":if target.production(){"production"}else{"test"},"environment":name(target.environment_name()),
    "repository":name(target.repository()),"project":null,"workspace":null,"version":label(&release["version"]).unwrap_or_default(),
    "previous_version":label(&row["previous"]),"digest":label(&release["digest"]).unwrap_or_default(),"phase":phase(&row["phase"]),
    "started_at":millis(clock,&row["started_ms"]),"duration_seconds":row["duration_ms"].as_u64().map(|v|v/1000),
    "backup_finished_at":time(clock,&row["backup"]["finished"]),"database":database,
    "approved_by":row["production_approval"].is_string().then_some("owner"),"checked_at":null,"way_back":way})
}

pub(super) fn read(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Value> {
    let links = store
        .map(Store::release_links)
        .transpose()?
        .unwrap_or_default();
    let mut history = Vec::new();
    let mut targets = Vec::new();
    for (key, target) in &config.deployments {
        let records =
            deploy::recorded(config.state_dir(), key).unwrap_or_else(|_| vec![Value::Null]);
        for (index, row) in records.iter().enumerate() {
            let mut item = deployment(key, target, row, &links["rollback"][key], index == 0, clock);
            location(&mut item, config, path, &links, target.repository());
            history.push((row["started_ms"].as_u64(), item));
        }
        if target.production() {
            targets.push((key, target, records));
        }
    }
    history.sort_by_key(|(at, _)| Reverse(*at));
    let deployments = List::bounded(history.into_iter().map(|(_, item)| item).collect());
    let mut current = Vec::new();
    let mut past = Vec::new();
    for (repo, settings) in &config.releases {
        if argument(repo).is_none() || repo.contains('/') || repo == "." || repo == ".." {
            continue;
        }
        let folder = config.state_dir().join("releases").join(repo);
        if folder.try_exists().is_ok_and(|v| !v) {
            continue;
        }
        let records = settings
            .recorded(&folder, repo, store, config.approval.as_ref())
            .unwrap_or_default();
        let latest = &records["latest"];
        let steps = targets
            .iter()
            .filter(|(_, t, _)| t.repository() == repo)
            .map(|(key, _, rows)| {
                let signed = rows.iter().find(|r| {
                    r["release"]["digest"] == latest["digest"]
                        && r["production_approval"].is_string()
                });
                signature(
                    Some(key),
                    signed.is_some(),
                    signed.and_then(|r| millis(clock, &r["approved_ms"])),
                )
            })
            .collect();
        let mut item = prepared(repo, latest, &links, steps, clock);
        if latest["record"].is_object() && !settings.inputs_match(path, &latest["record"]) {
            item["check_command"] = json!("");
            item["state"] = json!(Words::new(
                "changed",
                "The release inputs changed or cannot be read. Restore the recorded settings and checkout before checking the release."
            ));
        }
        location(&mut item, config, path, &links, repo);
        current.push((latest["approval"]["at"].as_u64(), item));
        for row in records["past"].as_array().into_iter().flatten() {
            let signed = row["at"].is_number();
            let outcome = if signed {
                Words::new("approved", "Release approval recorded.")
            } else {
                Words::new("unknown", "No approval evidence is available.")
            };
            past.push(json!({"repository":name(repo),"version":label(&row["version"]).unwrap_or_default(),
            "approved_at":time(clock,&row["at"]),"approved_by":signed.then_some("owner"),"outcome":outcome}));
        }
    }
    current.sort_by_key(|(at, _)| Reverse(*at));
    let prepared = List::bounded(current.into_iter().map(|(_, row)| row).collect());
    past.sort_by(|a, b| b["approved_at"].as_str().cmp(&a["approved_at"].as_str()));
    Ok(
        json!({"prepared":prepared,"deployments":deployments,"past":List::bounded(past),"weekly":weekly(config,clock)}),
    )
}
