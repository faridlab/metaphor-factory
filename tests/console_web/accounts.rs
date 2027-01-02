use super::*;

pub(super) fn nullable(page: &str, path: &str) -> bool {
    if matches!(path, "person.name" | "person.role") {
        return true;
    }
    if page == "spend" {
        return matches!(
            path,
            "when_reached"
                | "limits.items[].provider"
                | "limits.items[].run"
                | "limits.items[].used"
                | "limits.items[].reached"
        ) || path.starts_with("periods.")
            && matches!(
                path.rsplit('.').next().unwrap(),
                "usd"
                    | "tokens"
                    | "agent"
                    | "role"
                    | "provider"
                    | "model"
                    | "model_source"
                    | "project"
                    | "workspace"
                    | "title"
            );
    }
    let Some((list, key)) = path.split_once(".items[].") else {
        return false;
    };
    match list {
        "looks" => matches!(
            key,
            "detail" | "at" | "run_id" | "file" | "change.command" | "change.file"
        ),
        "roles" => matches!(
            key,
            "agent"
                | "agent.responsibilities"
                | "agent.definition"
                | "agent.sha256"
                | "agent_note"
                | "model"
                | "substitutes.items[].model"
                | "substitutes.items[].tools"
                | "substitute_in_use"
                | "substitute_in_use.model"
                | "substitute_in_use.since"
                | "substitute_in_use.retry_at"
                | "network"
                | "limits.timeout_seconds"
                | "limits.attempts"
                | "limits.repairs_after_checks"
                | "limits.repairs_after_review"
                | "change.command"
                | "change.file"
        ),
        "limits" => key == "value",
        "actions" => matches!(
            key,
            "condition" | "decided_by.file" | "decided_by.key" | "wins"
        ),
        "rules" => matches!(
            key,
            "text" | "written_in" | "change.command" | "change.file"
        ),
        _ => false,
    }
}

fn snapshot(root: &Path) -> Result<std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>> {
    let mut files = std::collections::BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(snapshot(&path)?);
            files.insert(path, Vec::new());
        } else {
            files.insert(path.clone(), fs::read(path)?);
        }
    }
    Ok(files)
}

#[test]
fn empty_and_old_records_stay_unchanged() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let file = root.join("factory.json");
    for stage in 1..3 {
        if stage == 1 {
            fs::write(&file, r#"{"version":1,"state_dir":"state"}"#)?;
        } else if stage == 2 {
            fs::create_dir(root.join("state"))?;
            Connection::open(root.join("state/factory.sqlite3"))?.execute_batch(
                "CREATE TABLE runs(id INTEGER PRIMARY KEY, tracker TEXT, issue INTEGER, status TEXT);
                PRAGMA user_version=1;")?;
        }
        let before = snapshot(root)?;
        let server = Server::configured(&file, &[])?;
        let cookie = server.cookie()?;
        for page in ["spend", "team", "releases", "production"] {
            let reply = compare(root, &server, &cookie, page, &[page])?;
            shape::check(page, &reply)?;
            let data = &reply["data"];
            if page == "spend" {
                assert_eq!(data["limits"]["total"], 0);
                assert!(data["when_reached"].is_null());
                assert_eq!(data["periods"]["today"]["total"]["cost"]["usd"], 0.0);
            } else {
                let section = match page {
                    "production" => "open",
                    "releases" => "prepared",
                    _ => "roles",
                };
                assert_eq!(data[section]["total"], 0);
            }
            let url = format!("/api/v1/{page}");
            read(&server.request("GET", &format!("{url}?q=x"), &cookie)?, 400)?;
            read(&server.request("POST", &url, &cookie)?, 405)?;
            read(
                &server.request("GET", &url, "Cookie: factory_session=wrong\r\n")?,
                403,
            )?;
            let mut socket = server.connect()?;
            write!(
                socket,
                "GET {}{url} HTTP/1.1\r\nHost: localhost:{}\r\n{cookie}\r\n",
                server.scope,
                server.addr.port()
            )?;
            let mut response = String::new();
            socket.read_to_string(&mut response)?;
            assert!(response.starts_with("HTTP/1.1 403 "));
        }
        assert_eq!(snapshot(root)?, before);
    }
    Ok(())
}

fn seed(root: &Path) -> Result<Connection> {
    let file = root.join("state/factory.sqlite3");
    drop(Store::open_for_write(&file)?);
    let db = Connection::open(file)?;
    db.execute_batch(r#"
        INSERT INTO runs VALUES(1,'demo',11,'failed'),(2,'demo',11,'implementing'),(3,'demo',12,'reviewing');
        INSERT INTO run_coordination(run_id,predecessor) VALUES(2,1);
        INSERT INTO run_controls(run_id,workspace,project) VALUES(1,'demo','one'),(2,'demo','one'),(3,'demo','two');
        INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES
            (1,1,'failed','implement',CURRENT_TIMESTAMP),(2,2,'completed','implement',CURRENT_TIMESTAMP),
            (3,2,'running','implement',NULL),(4,3,'running','review',NULL);
        INSERT INTO attempt_models(attempt_id,provider,tool_version,requested_model,effort,prompt_version)
            SELECT id,CASE WHEN id=1 THEN 'codex@work' ELSE 'codex' END,'1','fast','low','1' FROM attempts;
        INSERT INTO attempt_usage(attempt_id,project,source,cost_usd,cost_source,input_tokens,output_tokens)
            VALUES(1,'p','reported',2.0,'estimated',10,2),(2,'p','reported',1.5,'estimated',1,1),
            (3,'p',NULL,NULL,NULL,NULL,NULL),(4,'q',NULL,NULL,NULL,NULL,NULL);
        INSERT INTO attempt_events(id,attempt_id,name) VALUES(1,2,'agent'),(2,4,'review_reservation');
        INSERT INTO event_details(event_id,summary) VALUES(1,'{"id":"backend-engineer","version":"1.0.0","sha256":"example"}'),(2,'{"tokens":10,"cost_usd":0.5}');
        INSERT INTO provider_waits(provider,since,selection,next_check,seconds)
            VALUES('codex@work',unixepoch(),'{}',unixepoch(),60);
        INSERT INTO provider_wait_checks(provider,started_at,finished_at,cost_usd)
            VALUES('codex@work',unixepoch(),unixepoch(),5.0);
        INSERT INTO limit_raises(run_id,scope,metric,previous,value,operator,reason)
            VALUES(2,'run','attempts','1','2','hidden-operator','hidden-reason');
    "#)?;
    fs::write(root.join("factory.json"),json!({"version":1,"state_dir":"state",
        "provider_limits":{"day":{"cost_usd":4},"issue":{"attempts":3},"run":{"attempts":1},"project":{"tokens":13}},
        "providers":[{"id":"codex","roles":["implement"],"adapter":"codex","limits":{"run":{"sessions":1}}},
            {"id":"claude","roles":["review"],"adapter":"claude"},{"id":"backup","adapter":"codex","roles":["implement"]}]
    }).to_string())?;
    Ok(db)
}

fn same_sum(actual: &Value, report: &Value) {
    let missing = report["without_cost"].as_u64().unwrap();
    assert_eq!(actual["cost"]["usd"], report["cost_usd"]);
    assert_eq!(actual["cost"]["calls_without_cost"], missing);
    assert_eq!(
        actual["cost"]["calls_with_cost"],
        report["attempts"].as_u64().unwrap() - missing
    );
    for key in ["running", "tokens"] {
        assert_eq!(actual[key], report[key]);
    }
    assert_eq!(actual["calls_without_tokens"], report["without_tokens"]);
}

fn checked(root: &Path, page: &str) -> Result<Value> {
    let before = snapshot(&root.join("state"))?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let reply = compare(root, &server, &server.cookie()?, page, &[page])?;
    assert_eq!(snapshot(&root.join("state"))?, before);
    shape::check(page, &reply)?;
    commands(root, &reply)?;
    let config = root.canonicalize()?.join("factory.json");
    let raw = reply.to_string().replace(
        &format!(
            "--config {} ",
            metaphor_factory::commands::quote(config.to_str().unwrap())
        ),
        "",
    );
    for item in [
        root.to_str().unwrap(),
        "hidden-operator",
        "hidden-reason",
        "codex@work",
        "sign-in-folder",
        "ghp_",
    ] {
        assert!(!raw.contains(item), "{item}");
    }
    Ok(reply["data"].clone())
}

#[test]
fn spend_matches_both_reports_and_counts_reservations_only_for_limits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = seed(root)?;
    let data = checked(root, "spend")?;
    for key in ["today", "month"] {
        let period = &data["periods"][key];
        let option = if key == "today" { "--day" } else { "--month" };
        let report = cli(
            root,
            &["spend", option, period["value"].as_str().unwrap()],
            true,
        )?;
        for field in ["from", "until", "kind", "value"] {
            assert_eq!(period[field], report["period"][field]);
        }
        same_sum(&period["total"], &report["total"]);
        same_sum(&period["account_checks"], &report["limit_checks"]);
        assert_eq!(period["account_checks"]["cost"]["usd"], 5.0);
        assert_eq!(period["total"]["cost"]["usd"], 3.5);
        for (group, source) in [
            ("by_project", "by_project"),
            ("by_issue", "by_feature"),
            ("by_role", "by_role"),
        ] {
            let rows = period[group]["items"].as_array().unwrap();
            assert_eq!(rows.len(), report[source].as_array().unwrap().len());
            for (index, row) in rows.iter().enumerate() {
                same_sum(row, &report[source][index]);
            }
        }
        assert_eq!(period["by_project"]["total"], 2);
        assert_eq!(period["by_issue"]["items"][0]["runs"], 2);
        assert!(period["by_role"].to_string().contains("backend-engineer"));
        assert_eq!(period["by_model"]["total"], 1);
        let model = &period["by_model"]["items"][0];
        assert_eq!(model["provider"], "codex");
        same_sum(model, &report["total"]);
    }
    let rows = data["limits"]["items"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    for (scope, metric, used) in [
        ("run", "attempts", 2),
        ("issue", "attempts", 3),
        ("day", "cost_usd", 4),
        ("project", "tokens", 14),
        ("run", "sessions", 1),
    ] {
        let row = rows
            .iter()
            .find(|r| r["scope"] == scope && r["metric"] == metric)
            .unwrap();
        assert_eq!(row["used"].as_f64(), Some(f64::from(used)));
        assert_eq!(row["reached"], true);
        if metric == "attempts" {
            assert_eq!(row["run"]["run_id"], 2);
            assert_eq!(row["limit"], used);
        }
        if matches!(metric, "cost_usd" | "tokens") {
            assert_eq!(row["complete"], false);
        }
    }
    db.execute_batch("UPDATE runs SET status='cancelled'")?;
    let idle = terminal(root, &["spend"], true)?;
    for row in idle["data"]["limits"]["items"].as_array().unwrap() {
        if row["scope"] != "day" {
            assert!(row["run"].is_null() && row["used"].is_null() && row["reached"].is_null());
        }
    }
    Ok(())
}

fn policies(root: &Path, db: &Connection) -> Result<()> {
    let named = json!({"version":1,"timeout_seconds":120,"attempts":1,"write_paths":["src/"],
        "agents":{"implement":"backend-engineer"},"planning":{"above_lines":123,"paths":["db"]},
        "change_size":{"target":{"files":4,"lines":234}},
        "gates":[{"name":"test","operation":{"kind":"native","program":"true","args":[]}}]});
    let mut plain = named.clone();
    plain.as_object_mut().unwrap().remove("agents");
    plain.as_object_mut().unwrap().remove("planning");
    plain.as_object_mut().unwrap().remove("change_size");
    let selection = |id: &str| json!({"provider":id,"model":"example","accepted_tool_version":"1"});
    plain["providers"] = json!({"current":{"implement":selection("codex"),"review":selection("claude")},
        "fallback":{"implement":[selection("backup")]}});
    for (id, file) in [
        (2, "plain"),
        (3, "named"),
        (4, "gone"),
        (5, "broken"),
        (6, "changed"),
        (7, "old"),
    ] {
        let path = root.join(format!("{file}.json"));
        let content = if id == 2 {
            plain.to_string()
        } else {
            named.to_string()
        };
        let changed = format!("{content} ");
        if id != 4 {
            fs::write(
                &path,
                match id {
                    5 => "bad",
                    6 => changed.as_str(),
                    _ => content.as_str(),
                },
            )?;
        }
        let spec = json!({"policy":path,"target":{"workspace":"demo","project":"one"},"task":root.join("sign-in-folder")});
        if id > 3 {
            db.execute("INSERT INTO runs VALUES(?1,'demo',?1,'registered')", [id])?;
        }
        db.execute("INSERT OR REPLACE INTO run_retention(run_id,changed_at) VALUES(?1,unixepoch('now',?2))",
            (id,if id==7 {"-40 days"} else {"-10 days"}))?;
        if id == 2 || id == 5 {
            db.execute(
                "INSERT INTO queue_entries(run_id,issue_id,request) VALUES(?1,'example',?2)",
                (id, json!({"spec":spec}).to_string()),
            )?;
        } else {
            let policy = metaphor_factory::workflow::Policy::decode(content.as_bytes())?;
            let inputs = json!({"policy digest":policy.policy_digest()});
            db.execute("INSERT INTO run_checkpoints(run_id,actor,request,inputs) VALUES(?1,'hidden-operator',?2,?3)",
                (id,spec.to_string(),inputs.to_string()))?;
        }
    }
    db.execute_batch("UPDATE attempts SET started_at=datetime('now','-10 days'),finished_at=datetime('now','-10 days') WHERE run_id=3;
        INSERT INTO provider_switches(run_id,role,from_provider,to_provider,reason,started_attempt)
        VALUES(2,'implement','codex','backup','rate_limited',3)")?;
    db.execute(
        "UPDATE run_checkpoints SET request=json_set(request,'$.target.project',?1) WHERE run_id=3",
        [format!("ghp_{}", "a".repeat(32))],
    )?;
    Ok(())
}

#[test]
fn recent_valid_policies_supply_current_roles() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = seed(root)?;
    policies(root, &db)?;
    db.execute_batch("BEGIN IMMEDIATE; UPDATE run_checkpoints SET request='uncommitted'")?;
    let team = checked(root, "team")?;
    db.execute_batch("ROLLBACK")?;
    assert_eq!(team["actions"]["total"], 15);
    assert_eq!(team["rules"]["total"], 7);
    assert_eq!(team["limits"]["total"], 5);
    let actions = team["actions"]["items"].as_array().unwrap();
    let condition = actions.iter().find(|r| r["code"] == "plan").unwrap()["condition"]
        .as_str()
        .unwrap();
    for text in ["123", "db", "slices", "open questions", "4 files", "234"] {
        assert!(condition.contains(text), "{condition}");
    }
    assert!(!condition.contains("money"));
    assert!(
        team["looks"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["code"] == "changed" && r["file"] == "changed.json")
    );
    assert!(
        team["roles"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["role"]["code"] == "plan" && r["agent"].is_null())
    );
    assert!(!team.to_string().contains("old.json"));
    for file in ["gone.json", "broken.json"] {
        assert!(team["looks"].to_string().contains(file));
        assert!(!team["roles"].to_string().contains(file));
    }
    assert_eq!(team["configuration"]["state"]["code"], "current");
    assert!(team["roles"].to_string().contains("changed.json"));
    let notices = team["looks"]["items"].as_array().unwrap();
    let active = notices
        .iter()
        .find(|n| n["code"] == "substitute_in_use")
        .unwrap();
    assert!(active["detail"].as_str().unwrap().contains("backup"));
    assert!(active["at"].is_string());
    assert!(
        active["change"]["command"]
            .as_str()
            .unwrap()
            .ends_with("queue status")
    );
    assert!(notices.iter().any(|n| {
        n["change"]["command"]
            .as_str()
            .is_some_and(|c| c.ends_with("agent list"))
    }));
    let roles = team["roles"]["items"].as_array().unwrap();
    let named = roles
        .iter()
        .find(|r| r["file"] == "named.json" && r["agent"]["id"] == "backend-engineer")
        .unwrap();
    let builtins = metaphor_factory::agent::Catalogue::load(&[])?;
    assert_eq!(
        named["agent"]["sha256"],
        builtins.get("backend-engineer")?.identity().sha256
    );
    assert_eq!(
        named["agent"]["definition"],
        "agents/engineering/backend-engineer.json"
    );
    assert!(named["projects"].to_string().contains("[withheld]"));
    assert!(
        roles
            .iter()
            .any(|r| r["agent"].is_null() && r["agent_note"].is_string())
    );
    assert!(
        roles
            .iter()
            .any(|r| r["substitute_in_use"]["provider"] == "backup")
    );
    db.execute_batch("UPDATE runs SET status='cancelled' WHERE id=2")?;
    let idle = terminal(root, &["team"], true)?;
    assert!(
        idle["data"]["roles"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["substitute_in_use"].is_null())
    );
    Ok(())
}

#[test]
fn damaged_reservation_keeps_reported_calls_visible() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = seed(root)?;
    db.execute_batch("UPDATE event_details SET summary='hidden-reason' WHERE event_id=2")?;
    let report = checked(root, "spend")?;
    assert_eq!(report["periods"]["today"]["total"]["cost"]["usd"], 3.5);
    let daily = report["limits"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["scope"] == "day")
        .unwrap();
    assert_eq!(daily["complete"], false);
    assert!(daily["used"].is_null() && daily["reached"].is_null());
    assert!(
        report["when_reached"]["sentence"]
            .as_str()
            .unwrap()
            .contains("cannot be read")
    );
    Ok(())
}

#[test]
fn spend_groups_keep_the_full_count_and_ignore_uncommitted_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = seed(root)?;
    db.execute_batch("WITH RECURSIVE ids(n) AS (VALUES(10) UNION ALL SELECT n+1 FROM ids WHERE n<110)
        INSERT INTO runs SELECT n,'more',n,'failed' FROM ids;
        INSERT INTO attempts(run_id,status,finished_at) SELECT id,'failed',CURRENT_TIMESTAMP FROM runs WHERE id>=10;
        BEGIN IMMEDIATE;
        UPDATE runs SET tracker='uncommitted'")?;
    let page = checked(root, "spend")?;
    let issues = &page["periods"]["today"]["by_issue"];
    assert_eq!(issues["total"], 103);
    assert_eq!(issues["items"].as_array().unwrap().len(), 100);
    Ok(())
}

#[test]
fn limits_use_the_keys_and_decision_thresholds_in_the_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state",
        "limits":{"run":{"attempts":5}},
        "decision_limits":{"per_project":2,"total":7}}"#,
    )?;
    let team = terminal(root, &["team"], true)?;
    let rows = team["data"]["limits"]["items"].as_array().unwrap();
    let find = |code: &str| rows.iter().find(|item| item["code"] == code).unwrap();
    assert_eq!(find("run_attempts")["key"], "limits.run.attempts");
    assert_eq!(find("run_attempts")["value"], 5);
    assert_eq!(find("day_cost")["sentence"], "No limit is set.");
    assert!(find("day_cost")["value"].is_null());
    assert_eq!(find("open_decisions")["key"], "decision_limits.total");
    assert_eq!(find("open_decisions")["value"], 7);
    let spend = terminal(root, &["spend"], true)?;
    assert_eq!(spend["data"]["limits"]["total"], 1);
    assert!(spend["data"]["when_reached"].is_null());
    assert!(!root.join("state").exists());
    Ok(())
}

#[test]
fn missing_digest_and_scoped_names() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = seed(root)?;
    policies(root, &db)?;
    fs::create_dir(root.join("other"))?;
    let file = root.join("other/named.json");
    fs::write(
        &file,
        fs::read_to_string(root.join("named.json"))?.replace("src/", "src/@types/"),
    )?;
    db.execute("UPDATE run_checkpoints SET inputs='{}',request=json_set(request,'$.policy',?1,'$.target.project','@scope/name') WHERE run_id=6",[file.to_str().unwrap()])?;
    let team = checked(root, "team")?;
    assert!(
        team["looks"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["code"] == "unverified" && n["file"] == "other/named.json")
    );
    for text in ["src/@types/", "@scope/name"] {
        assert!(team["roles"].to_string().contains(text));
    }
    db.execute_batch("UPDATE attempt_models SET requested_model='model@v1'")?;
    assert!(checked(root, "spend")?.to_string().contains("model@v1"));
    Ok(())
}
