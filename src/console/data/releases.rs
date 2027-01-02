use super::{
    Clock, Config, List, Store, Value, Words, command, json, name,
    options::argument,
    production::{label, time},
};
use metaphor_factory::workflow::weekly::{
    deploy::{self, Target},
    release,
};
use std::{cmp::Reverse, collections::BTreeSet, path::Path};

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
            Some("skipped") => Words::new("did_not_run", "Skipped."),
            _ => Words::new("did_not_run", "No result can be verified."),
        };
        let title = label(&row["name"]).unwrap_or_default();
        items.push(json!({"name":title,"label":title,"outcome":outcome}));
    }
    List::bounded(items)
}

fn weekly(config: &Config, clock: &Clock) -> Option<Value> {
    let report = config.weekly.as_ref()?.recorded(config.state_dir()).ok()?;
    let monday = time(clock, &report["monday"]).unwrap_or_default();
    let items = report["repositories"].as_object()?.iter().map(|(repo, row)| {
        let status = match row["status"].as_str() {
            Some("green") => Words::new("green", "The recorded checks passed."),
            Some("red") => Words::new("red", "Checks failed or the saved evidence cannot be verified."),
            Some("did not run") => Words::new("did_not_run", "No matching check result is available."),
            _ => Words::new("red", "The weekly report cannot be read."),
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
    for key in ["install", "upgrade"] {
        if record[key].is_object() {
            let outcome = match record[key]["outcome"].as_str() {
                Some("passed") => Words::new("passed", "Passed."),
                Some("failed") => Words::new("failed", "Failed."),
                _ => Words::new("did_not_run", "No passing result was recorded."),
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

fn signature(target: Option<&str>, signed: bool, at: Option<&str>) -> Value {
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
    check_command: &str,
    deployed: bool,
    clock: &Clock,
) -> Value {
    let record = &latest["record"];
    let approval = &latest["approval"];
    let state = if !record.is_object() {
        Words::new(
            "evidence_changed",
            "The release evidence cannot be trusted. Check the saved files. If the inputs changed, prepare the release again.",
        )
    } else if latest["invalid"] == true {
        Words::new(
            "signature_invalid",
            "The saved release approval cannot be verified.",
        )
    } else if deployed {
        Words::new(
            "approved",
            "This release was deployed to production. The deployment checks passed.",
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
        time(clock, &approval["at"]).as_deref(),
    )];
    if latest["invalid"] == true {
        steps[0]["state"] = json!(Words::new(
            "invalid",
            "The saved approval cannot be verified."
        ));
    }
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
    let hotfixes = List::bounded(
        links["fixes"][digest]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    json!({"repository":name(repo),"workspace":null,"project":null,"version":label(&record["version"]).unwrap_or_default(),
 "previous_version":base,"tag":label(&record["tag"]).unwrap_or_default(),"commit":label(&record["commit"]).unwrap_or_default(),
 "digest":digest,"state":state,"checked_at":null,"contents":contents(record,links),"files":List::bounded(files),
 "gates":release_gates(record),"database":release::database_words(record),"hotfixes":{"code":"recorded","sentence":"Only fixes linked to this release are listed.",
 "items":hotfixes.items,"total":hotfixes.total},"steps":steps,"check_command":check_command})
}

fn phase(value: &Value) -> Words {
    match value.as_str() {
        Some("verified") => Words::new("verified", "The deployment checks passed."),
        Some("staged") => Words::new("staged", "Review this stage before sending more requests."),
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
fn rollout(value: &Value) -> Value {
    let Some(rows) = value["stages"].as_array() else {
        return Value::Null;
    };
    let stages: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "share":row["share"].as_u64(),"requests":row["requests"].as_u64(),
                "errors":row["errors"].as_u64(),"verdict":label(&row["verdict"])
            })
        })
        .collect();
    let current = rows.last();
    let share = current
        .filter(|r| r["set_ms"].is_number())
        .and_then(|r| r["share"].as_u64());
    let verdict = current.and_then(|r| label(&r["verdict"]));
    let sentence = match verdict.as_deref() {
        Some("healthy") => "The stage passed its checks.",
        Some("harm") => "The new version did harm.",
        Some("unknown") => "The evidence did not establish that this stage is healthy.",
        _ => "The stage has no result yet.",
    };
    json!({"share":share,"verdict":verdict,"sentence":sentence,"stages":stages})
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
        let effect = if database.code == "unchanged" || (row["rollout"].is_object() && row["data_before"].is_null()) {
            "The database is kept."
        } else {
            "The effect on the database is not known."
        };
        json!({
            "offered":offered, "sentence":sentence,
            "returns":format!("Return to version {}. {effect}",label(&row["previous"]).unwrap_or_default()),
            "loses":format!("The changes in version {} stop running.",label(&release["version"]).unwrap_or_default()), "removes_fixes":null
        })
    });
    json!({"target":name(key),"kind":if target.production(){"production"}else{"test"},"environment":name(target.environment_name()),
    "repository":name(target.repository()),"project":null,"workspace":null,"version":label(&release["version"]).unwrap_or_default(),
    "previous_version":label(&row["previous"]),"digest":label(&release["digest"]).unwrap_or_default(),"phase":phase(&row["phase"]),
    "started_at":millis(clock,&row["started_ms"]),"duration_seconds":row["duration_ms"].as_u64().map(|v|v/1000),
    "backup_finished_at":time(clock,&row["backup"]["finished"]),"database":database,"rollout":rollout(&row["rollout"]),
    "approved_by":row["production_approval"].is_string().then_some("owner"),"checked_at":null,"way_back":way})
}

fn past_outcome(row: &Value, deployed: bool) -> Words {
    if row["damaged"] == true {
        Words::new("not_known", "The saved release evidence cannot be trusted.")
    } else if deployed && row["invalid"] == true {
        Words::new(
            "deployed",
            "Production deployment was verified. The saved release approval cannot be verified.",
        )
    } else if deployed {
        Words::new(
            "deployed",
            "A verified deployment to production is recorded.",
        )
    } else if row["invalid"] == true {
        Words::new("not_known", "The saved approval cannot be verified.")
    } else if row["at"].is_number() {
        Words::new("approved", "Release approval recorded.")
    } else {
        Words::new(
            "not_known",
            "No approval or verified production deployment is recorded.",
        )
    }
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
    let verified: BTreeSet<_> = targets
        .iter()
        .flat_map(|(_, target, rows)| {
            rows.iter()
                .filter(|row| row["phase"] == "verified")
                .filter_map(move |row| {
                    Some((target.repository(), row["release"]["digest"].as_str()?))
                })
        })
        .collect();
    history.sort_by_key(|(at, _)| Reverse(*at));
    let deployments = List::bounded(history.into_iter().map(|(_, item)| item).collect());
    let mut current = Vec::new();
    let mut past = Vec::new();
    for (repo, settings) in &config.releases {
        let Some(arg) = argument(repo) else { continue };
        if repo.contains('/') || repo == "." || repo == ".." {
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
                    signed
                        .and_then(|r| millis(clock, &r["approved_ms"]))
                        .as_deref(),
                )
            })
            .collect();
        let deployed = |row: &Value| {
            row["digest"]
                .as_str()
                .is_some_and(|id| verified.contains(&(repo.as_str(), id)))
        };
        let check = command(path, &format!("release show {arg}"));
        let mut item = prepared(repo, latest, &links, steps, &check, deployed(latest), clock);
        if latest["record"].is_object() && !settings.inputs_match(path, &latest["record"]) {
            item["state"] = json!(Words::new(
                "evidence_changed",
                "The release inputs changed or cannot be read. Prepare the release again."
            ));
        }
        location(&mut item, config, path, &links, repo);
        // The digest is recorded last, so there is nothing to approve yet.
        if latest["unfinished"] != true {
            current.push((latest["approval"]["at"].as_u64(), item));
        }
        for row in records["past"].as_array().into_iter().flatten() {
            let signed = row["at"].is_number();
            let outcome = past_outcome(row, deployed(row));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollout_shows_only_stage_results() {
        assert_eq!(phase(&json!("staged")).code, "staged");
        assert!(rollout(&Value::Null).is_null());
        let stage = json!({"share":5,"requests":400,"errors":3,"verdict":"healthy"});
        let mut recorded = stage.clone();
        recorded["signed"] = json!({"digest":"private"});
        recorded["set_ms"] = json!(1000);
        let item = rollout(&json!({"stages":[recorded]}));
        assert_eq!(item["share"], 5);
        assert_eq!(item["verdict"], "healthy");
        assert!(item["sentence"].is_string());
        assert_eq!(item["stages"], json!([stage]));
    }
    #[test]
    fn prepared_explains_the_recorded_migration_comparison() -> anyhow::Result<()> {
        let clock = Clock::new()?;
        let database = |record: &Value| {
            let latest = json!({"record":record});
            prepared("demo", &latest, &Value::Null, Vec::new(), "", false, &clock)["database"]
                .take()
        };
        for (state, sentence) in [
            (
                "changed",
                "The migration files changed since release 1.0.0.",
            ),
            (
                "unchanged",
                "The migration files are the same as in release 1.0.0.",
            ),
        ] {
            let record = json!({"base":[1,0,0],"database":{"state":state}});
            assert_eq!(database(&record), json!({"code":state,"sentence":sentence}));
        }
        for (record, reason) in [
            (
                json!({"database":{"state":"unknown","reason":"no_migration_rules"}}),
                "no migration rules",
            ),
            (
                json!({"database":{"state":"unknown","reason":"no_previous_release"}}),
                "no previous release",
            ),
            (
                json!({"database":{"state":"unknown","reason":"no_migration_files"}}),
                "no regular files",
            ),
            (json!({}), "prepared before"),
            (json!({"database":null}), "cannot be read"),
            (json!({"database":{"state":"unchanged"}}), "cannot be read"),
            (Value::Null, "release evidence cannot be trusted"),
        ] {
            let result = database(&record);
            assert_eq!(result["code"], "unknown");
            assert!(result["sentence"].as_str().unwrap().contains(reason));
        }
        Ok(())
    }

    #[test]
    fn only_recorded_results_can_pass() {
        let record = json!({"build":{"files":{}},"install":{},"upgrade":{"outcome":"failed"}});
        let results = release_gates(&record);
        assert_eq!(results.total, 2);
        assert_eq!(results.items[0]["outcome"]["code"], "did_not_run");
        assert_eq!(results.items[1]["outcome"]["code"], "failed");
    }

    #[test]
    fn deployment_and_approval_are_separate() -> anyhow::Result<()> {
        let approved = json!({"record":{},"approval":{"at":1}});
        let clock = Clock::new()?;
        let check = command(Path::new("factory.json"), "release show 'demo'");
        let item = prepared(
            "demo",
            &approved,
            &Value::Null,
            Vec::new(),
            &check,
            true,
            &clock,
        );
        assert_eq!(item["state"]["code"], "approved");
        assert!(
            item["state"]["sentence"]
                .as_str()
                .unwrap()
                .contains("deployed to production")
        );
        let past = json!({"at":1});
        assert_eq!(past_outcome(&past, true).code, "deployed");
        assert_eq!(past_outcome(&past, false).code, "approved");
        assert_eq!(
            past_outcome(&json!({"damaged":true}), false).code,
            "not_known"
        );
        Ok(())
    }
}
