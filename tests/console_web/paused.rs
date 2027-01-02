use super::*;

#[test]
fn filters_precede_card_limits_and_keep_closed_counts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    db.execute_batch(
        "INSERT INTO run_coordination(run_id,predecessor) VALUES(7,3);
        WITH RECURSIVE ids(n) AS (VALUES(9) UNION ALL SELECT n+1 FROM ids WHERE n<20)
        INSERT INTO runs SELECT n,'sample',n,'registered' FROM ids;
        INSERT INTO queue_entries(run_id,issue_id,request,hold_reason)
            SELECT id,cast(id AS TEXT),'{}','question' FROM runs WHERE id>=9;",
    )?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    let waiting = compare(
        root,
        &server,
        &cookie,
        "work?only=waiting_on_you",
        &["work", "--only", "waiting_on_you"],
    )?;
    let stage = &waiting["data"]["stages"][0];
    assert_eq!(stage["total"], 12);
    assert_eq!(stage["items"].as_array().unwrap().len(), 10);
    assert_eq!(
        waiting["data"]["not_shown"],
        json!({"cancelled":1,"replaced":1})
    );
    for query in ["only=held&project=shop", "project=shop&only=held"] {
        let result = compare(
            root,
            &server,
            &cookie,
            &format!("work?{query}"),
            &["work", "--project", "shop", "--only", "held"],
        )?;
        assert_eq!(result["data"]["stages"][0]["total"], 1);
        assert_eq!(
            result["data"]["not_shown"],
            json!({"cancelled":0,"replaced":1})
        );
    }
    for query in [
        "only=x",
        "only=",
        "only=held&only=held",
        "only=held&project=z&project=x",
    ] {
        read(
            &server.request("GET", &format!("/api/v1/work?{query}"), &cookie)?,
            400,
        )?;
    }
    Ok(())
}

#[test]
fn pause_and_cost_coverage_match_the_worker() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    let pause = || -> Result<Value> {
        let now = terminal(root, &["now"], true)?;
        let inbox = terminal(root, &["decisions"], true)?;
        assert_eq!(now["data"]["new_work"], inbox["data"]["new_work"]);
        Ok(now["data"].clone())
    };
    assert!(
        pause()?["providers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["state"]["code"] == "available")
    );
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state","decision_limits":{"total":2,"per_project":1},"provider_limits":{"run":{"cost_usd":1.01,"attempts":8}}}"#,
    )?;
    db.execute_batch("UPDATE run_controls SET project='shop',workspace='demo' WHERE run_id=1")?;
    let local = pause()?;
    assert!(local["new_work"].is_null());
    assert_eq!(
        local["queued"]["items"][0]["reason"]["code"],
        "decisions_open"
    );
    db.execute_batch("INSERT INTO run_controls(run_id,waiting_since) VALUES(5,CURRENT_TIMESTAMP);
        INSERT INTO limit_holds(run_id,reason) VALUES(5,'provider limit reached for run cost_usd (used 1.25, limit 1.01)');
        INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES(7,5,'failed','implement',CURRENT_TIMESTAMP),(8,5,'failed','implement',CURRENT_TIMESTAMP);
        INSERT INTO attempt_usage(attempt_id,project,source,cost_usd,cost_source) VALUES(7,'sample','reported',1.25,'estimated');
        INSERT INTO provider_waits(provider,since,selection,next_check,seconds) VALUES('codex',unixepoch(),'{}',unixepoch()+300,300);
        INSERT INTO provider_pauses VALUES('claude',60,unixepoch()+60);")?;
    let full = pause()?;
    assert_eq!(full["new_work"]["code"], "decisions_open");
    assert_eq!(full["waiting_on_you"]["total"], 2);
    let binds = full["waiting_on_you"]["items"][0]["decision"]["binds"]
        .as_str()
        .unwrap();
    for part in ["1 of 2", "1.25", "8", "attempts"] {
        assert!(binds.contains(part), "{binds}");
    }
    let detail = terminal(root, &["run", "5"], true)?;
    assert!(detail.to_string().contains("Raise the limit to $2.02"));
    assert_eq!(detail["data"]["run"]["decision"]["binds"], binds);
    for (name, code) in [("codex", "rate_limited"), ("claude", "paused")] {
        let row = full["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap();
        assert_eq!(row["state"]["code"], code);
        assert!(row["retry_at"].is_string());
    }
    db.execute_batch(
        "INSERT INTO provider_pauses VALUES('codex@1a2b3c4d5e6f',60,unixepoch()+60);
        UPDATE provider_waits SET ended_at=unixepoch();",
    )?;
    let separate = pause()?["providers"].clone();
    let state = |name: &str| {
        separate
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap()["state"]["code"]
            .clone()
    };
    assert_eq!(state("codex"), "available");
    assert_eq!(state("codex (separate sign-in)"), "paused");
    assert!(!separate.to_string().contains("1a2b3c4d5e6f"));
    safety::stop(&root.join("state"), "paused")?;
    assert_eq!(pause()?["new_work"]["code"], "stopped");
    Ok(())
}

#[test]
fn failures_are_recent_and_repeated_steps_use_one_run_and_name() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    db.execute_batch("INSERT INTO runs VALUES(9,'demo',12,'registered'),(10,'demo',12,'registered'),(11,'demo',12,'registered');
        UPDATE runs SET status='failed' WHERE id>=9;
        UPDATE run_retention SET changed_at=unixepoch()-90000 WHERE run_id=10;
        INSERT INTO run_coordination(run_id,predecessor) VALUES(9,11);
        INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES(7,9,'failed','implement',CURRENT_TIMESTAMP);
        UPDATE attempts SET status='failed',finished_at=CURRENT_TIMESTAMP WHERE id=6;")?;
    let now = || -> Result<Value> { Ok(terminal(root, &["now"], true)?["data"].clone()) };
    assert_eq!(now()?["summary"]["failed"], 1);
    assert_eq!(now()?["failed"]["items"][0]["run_id"], 9);
    let failed = terminal(root, &["run", "9"], true)?["data"]["run"].clone();
    assert_eq!(failed["state"]["code"], "failed");
    assert!(failed["held"]["sentence"].is_string());
    assert!(failed["finished_at"].is_string());
    let step = |index: usize| -> Result<Value> {
        Ok(terminal(root, &["run", "2"], true)?["data"]["steps"]["items"][index]["stuck"].clone())
    };
    assert!(step(1)?.is_null());
    db.execute_batch("INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES(8,2,'timed_out','implement',CURRENT_TIMESTAMP)")?;
    assert_eq!(step(1)?["tries"], 2);
    assert_eq!(now()?["moving"]["items"][0]["stuck"]["tries"], 2);
    db.execute_batch("INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES(9,2,'completed','implement',CURRENT_TIMESTAMP)")?;
    assert!(step(1)?.is_null());
    for (kind, name, result, stuck) in [
        ("baseline_finished", "unit", "failed", false),
        ("gate_finished", "unit", "failed", false),
        ("gate_finished", "lint", "failed", false),
        ("gate_finished", "unit", "failed", true),
        ("gate_finished", "unit", "passed", false),
    ] {
        db.execute(
            "INSERT INTO attempt_events(attempt_id,name) VALUES(9,?1)",
            [kind],
        )?;
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO event_details(event_id,summary) VALUES(?1,?2)",
            (id, format!("{name} ({result})")),
        )?;
        db.execute(
            "INSERT INTO event_results(event_id,result) VALUES(?1,?2)",
            (id, result),
        )?;
        assert_eq!(step(2)?.is_object(), stuck);
    }
    Ok(())
}

fn snapshot(path: &Path) -> Result<std::collections::BTreeMap<std::path::PathBuf, String>> {
    let mut files = std::collections::BTreeMap::new();
    for entry in fs::read_dir(path)? {
        let file = entry?.path();
        if file.is_dir() {
            files.extend(snapshot(&file)?);
            files.insert(file, String::new());
        } else {
            files.insert(file.clone(), decide::digest(&fs::read(file)?));
        }
    }
    Ok(files)
}

#[test]
fn all_reads_preserve_current_and_older_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    let state = root.join("state");
    for old in [false, true] {
        if old {
            let version: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            db.execute_batch(
                "DROP TABLE space_connections; DROP TABLE spaces; DROP TABLE client_workspaces;",
            )?;
            db.pragma_update(None, "user_version", version - 1)?;
        }
        let before = snapshot(&state)?;
        let server = Server::configured(&root.join("factory.json"), &[])?;
        let cookie = server.cookie()?;
        for (path, args) in [
            ("decisions", &["decisions"][..]),
            ("now", &["now"]),
            ("work", &["work"]),
            ("runs/1", &["run", "1"]),
        ] {
            compare(root, &server, &cookie, path, args)?;
        }
        drop(server);
        assert_eq!(snapshot(&state)?, before);
    }
    Ok(())
}

#[test]
fn review_counts_a_failed_call_and_a_blocking_round_until_a_pass() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    db.execute_batch(r#"
        UPDATE attempts SET status='completed', finished_at=CURRENT_TIMESTAMP WHERE id=6;
        INSERT INTO attempts(id,run_id,status,role,finished_at)
          VALUES(7,2,'failed','review',CURRENT_TIMESTAMP),(8,2,'completed','review',CURRENT_TIMESTAMP);
        INSERT INTO attempt_usage(attempt_id,project,source,cost_usd,cost_source)
          VALUES(8,'sample','reported',1.5,'estimated');
        INSERT INTO attempt_events(id,attempt_id,name)
          VALUES(68,7,'round_started'),(69,7,'round_1'),(70,8,'round_1'),(71,8,'round_reviewed');
        INSERT INTO event_details(event_id,summary) VALUES(71,'{"blocking":1}');
    "#)?;
    let review = || -> Result<Value> {
        let detail = terminal(root, &["run", "2"], true)?;
        Ok(detail["data"]["steps"]["items"][3]["stuck"].clone())
    };
    let stuck = review()?;
    assert_eq!(stuck["tries"], 2);
    assert!(stuck["since"].is_string());
    assert_eq!(
        stuck["cost"],
        json!({"usd":1.5,"calls_with_cost":1,"calls_without_cost":1})
    );
    assert_eq!(stuck["options"].as_array().unwrap().len(), 2);
    db.execute_batch(
        r#"
        INSERT INTO attempts(id,run_id,status,role,finished_at)
          VALUES(9,2,'completed','review',CURRENT_TIMESTAMP);
        INSERT INTO attempt_events(id,attempt_id,name)
          VALUES(72,9,'round_started'),(73,9,'round_2'),(74,9,'round_reviewed');
        INSERT INTO event_details(event_id,summary) VALUES(74,'{"blocking":0}');
    "#,
    )?;
    assert!(review()?.is_null());
    Ok(())
}

#[test]
fn a_raise_requires_the_effective_global_limit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    db.execute_batch("INSERT INTO run_controls(run_id,waiting_since) VALUES(5,CURRENT_TIMESTAMP);
        INSERT INTO limit_holds(run_id,reason) VALUES(5,'provider limit reached for run cost_usd (used 1.5, limit 1.011)');
        INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES(7,5,'failed','implement',CURRENT_TIMESTAMP);
        INSERT INTO attempt_models(attempt_id,provider,tool_version,requested_model,effort,prompt_version)
            VALUES(7,'writer','1','model','low','1');")?;
    let config = root.join("factory.json");
    fs::write(
        &config,
        r#"{"version":1,"state_dir":"state","providers":[
        {"id":"writer","adapter":"codex","roles":["implement"],"limits":{"run":{"cost_usd":1.011,"wall_seconds":60}}}
    ]}"#,
    )?;
    let decision = || -> Result<Value> {
        Ok(terminal(root, &["run", "5"], true)?["data"]["run"]["decision"].clone())
    };
    let local = decision()?;
    assert!(local["binds"].as_str().unwrap().contains("60 seconds"));
    assert!(!local.to_string().contains("raise-limit"));
    fs::write(
        &config,
        r#"{"version":1,"state_dir":"state","provider_limits":{"run":{"cost_usd":1.011},"day":{"attempts":4}}}"#,
    )?;
    let global = decision()?;
    assert_eq!(global["options"][0]["label"], "Raise the limit to $2.03");
    assert_eq!(global["options"][0]["recommended"], true);
    assert!(
        global["binds"]
            .as_str()
            .unwrap()
            .contains("day attempts (4)")
    );
    db.execute_batch(
        "INSERT INTO limit_raises(run_id,scope,metric,previous,value,operator,reason)
          VALUES(5,'run','cost_usd','1.011','2.03','owner','Previous raise');",
    )?;
    assert!(!decision()?.to_string().contains("raise-limit"));
    db.execute_batch(
        "UPDATE limit_holds SET reason='provider limit reached for day attempts (used 4, limit 4)'",
    )?;
    let daily = decision()?;
    assert_eq!(daily["options"][0]["label"], "Raise the limit to 8");
    assert_eq!(daily["options"][0]["recommended"], false);
    assert!(daily["binds"].is_null());
    Ok(())
}
