use super::*;
use std::{collections::BTreeMap, path::PathBuf, time::SystemTime};

type Snapshot = BTreeMap<PathBuf, (SystemTime, Vec<u8>)>;
fn snapshot(root: &Path) -> Result<Snapshot> {
    let mut result = BTreeMap::new();
    for item in fs::read_dir(root)? {
        let path = item?.path();
        let contents = if path.is_dir() {
            result.extend(snapshot(&path)?);
            Vec::new()
        } else {
            fs::read(&path)?
        };
        result.insert(path.clone(), (path.metadata()?.modified()?, contents));
    }
    Ok(result)
}

fn setup(root: &Path) -> Result<Connection> {
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state"}"#,
    )?;
    let path = root.join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    let db = Connection::open(path)?;
    db.execute_batch(r#"
 INSERT INTO watcher(session,started,beat,stale_after,ready) VALUES(1,1,1,60,1);
 INSERT INTO watch_targets VALUES('sample',1,'{"health":"healthy","at":1,"pending":{},"blind":0,"bad":0,"healthy":0}');
 INSERT INTO incidents(id,target,production,tracker,marker,details,deployment,work)
 VALUES(1,'sample',1,'demo','sample','{"started_at":1,"opened_at":2,"signals":{"check:api":{"first":1,"last":2,"count":2}},"returns":0}','{}','{"ticket":"sample","explanation":{"likely_cause":"ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","unknowns":["/private/example/checkout"]}}');
 INSERT INTO notices(fact,kind,run_id,created_at) VALUES('incident:1','incident',0,3);
 INSERT INTO watch_evidence VALUES(1,'api','hidden-evidence');
 INSERT INTO recoveries(incident,state,reason,digest) VALUES(1,'proposed','approval-required','invalid');
 INSERT INTO recovery_events(incident,at,state,reason,measurements) VALUES(1,3,'proposed','approval-required','{}');
 INSERT INTO incidents(target,production,tracker,marker,details,deployment,closed_at)
 SELECT target,production,tracker,'six',details,deployment,unixepoch('now','-6 days') FROM incidents WHERE id=1;
 INSERT INTO incidents(target,production,tracker,marker,details,deployment,closed_at)
 SELECT target,production,tracker,'eight',details,deployment,unixepoch('now','-8 days') FROM incidents WHERE id=1;
 "#)?;
    Ok(db)
}

#[test]
fn service_commands_use_the_selected_configuration() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let _db = setup(&root)?;
    let config = root.join("site settings.json");
    fs::rename(root.join("factory.json"), &config)?;
    let prefix = format!(
        "metaphor-factory --config {} ",
        metaphor_factory::commands::quote(config.to_str().unwrap())
    );
    for page in ["decisions", "production"] {
        let result = Command::new(BIN)
            .current_dir(&root)
            .args(["--config", "site settings.json", "console", "data", page])
            .output()?;
        ensure!(result.status.success());
        let response: Value = serde_json::from_slice(&result.stdout)?;
        let data = &response["data"];
        let command = if page == "production" {
            &data["watcher"]["action"]["command"]
        } else {
            &data["groups"]["blocking"]["items"][0]["options"][0]["command"]
        };
        assert!(command.as_str().unwrap().starts_with(&prefix));
        assert!(
            !data
                .to_string()
                .replace(&prefix, "")
                .contains(root.to_str().unwrap())
        );
    }
    Ok(())
}

#[test]
fn recorded_operations_are_read_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = setup(root)?;
    db.execute_batch("INSERT INTO runs VALUES(1,'demo',1,'registered')")?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    let before = snapshot(root)?;
    for page in [
        "production",
        "releases",
        "team",
        "spend",
        "decisions",
        "work",
        "now",
        "runs/1",
    ] {
        let args = if page == "runs/1" {
            vec!["run", "1"]
        } else {
            vec![page]
        };
        let reply = compare(root, &server, &cookie, page, &args)?;
        for value in ["hidden-evidence", "ghp_", "/private/example"] {
            assert!(!reply.to_string().contains(value));
        }
        let data = &reply["data"];
        match page {
            "production" | "releases" => {
                shape::check(page, &reply)?;
                commands(root, &reply)?;
                let url = format!("/api/v1/{page}");
                read(&server.request("GET", &format!("{url}?a"), &cookie)?, 400)?;
                read(&server.request("POST", &url, &cookie)?, 405)?;
                read(&server.request("GET", &url, "")?, 403)?;
            }
            "decisions" => {
                shape::check(page, &reply)?;
                let rows = &data["groups"]["blocking"];
                assert_eq!(rows["total"], 2);
                assert_eq!(rows["items"][0]["kind"], "recovery_approval");
                assert_eq!(rows["items"][1]["kind"], "watcher_stopped");
                let recovery = &rows["items"][0];
                let options = recovery["options"].as_array().unwrap();
                let approve = options
                    .iter()
                    .find(|o| o["label"] == "Approve the recovery")
                    .unwrap();
                assert_eq!(approve["refused"], true);
                assert!(approve["command"].is_null());
                assert!(
                    approve["sentence"]
                        .as_str()
                        .unwrap()
                        .contains("not running")
                );
                assert!(recovery["options_note"].is_null());
                let leave = options.last().unwrap();
                assert_eq!(leave["label"], "Leave it");
                assert_eq!(leave["refused"], false);
                assert!(!rows.to_string().contains("recovery approve"));
                commands(root, &reply)?;
            }
            "now" => assert_eq!(data["summary"]["waiting_on_you"], 2),
            "team" => {
                // Without a recorded policy the answer is open, not a refusal.
                let rows = data["actions"]["items"].as_array().unwrap();
                let edit = rows.iter().find(|a| a["code"] == "edit_files").unwrap();
                assert_eq!(edit["answer"]["code"], "by_policy");
                assert_eq!(edit["action"], "Edit project files");
            }
            _ => {}
        }
        if page == "production" {
            assert_eq!(data["closed"]["total"], 1);
            let open = &data["open"]["items"][0];
            assert_eq!(open["cause"]["sentence"], "[withheld]");
            assert_eq!(open["notices"]["items"][0]["kind"], "incident");
            assert_eq!(data["watcher"]["state"]["code"], "stopped");
            assert_eq!(data["targets"]["items"][0]["health"]["code"], "unknown");
        }
    }
    assert_eq!(before, snapshot(root)?);
    watcher_states(root, &db)
}

fn watcher_states(root: &Path, db: &Connection) -> Result<()> {
    for state in [
        "approved",
        "running",
        "confirming",
        "recovered",
        "stopped",
        "proposed",
    ] {
        db.execute("UPDATE recoveries SET state=?1", [state])?;
        let page = terminal(root, &["production"], true)?;
        assert_eq!(
            page["data"]["open"]["items"][0]["step"]["state"]["code"],
            state
        );
        if state == "approved" {
            assert_eq!(
                terminal(root, &["decisions"], true)?["data"]["groups"]["blocking"]["total"],
                1
            );
        }
    }
    let lease = fs::File::create(root.join("state/watch.lock"))?;
    lease.lock()?;
    db.execute_batch("UPDATE watcher SET beat=unixepoch()")?;
    let blocked = terminal(root, &["decisions"], true)?;
    let approve = &blocked["data"]["groups"]["blocking"]["items"][0]["options"][1];
    assert_eq!(approve["refused"], true);
    assert!(approve["command"].is_null());
    assert!(
        !approve["sentence"]
            .as_str()
            .unwrap()
            .contains("not running")
    );
    let fresh = terminal(root, &["production"], true)?;
    assert_eq!(fresh["data"]["watcher"]["state"]["code"], "watching");
    assert_eq!(
        fresh["data"]["targets"]["items"][0]["health"]["code"],
        "unknown"
    );
    for (sql, state) in [
        ("UPDATE watcher SET off_at=3", "off"),
        ("DELETE FROM watcher", "never_started"),
    ] {
        db.execute_batch(sql)?;
        assert_eq!(
            terminal(root, &["production"], true)?["data"]["watcher"]["state"]["code"],
            state
        );
        assert!(
            !terminal(root, &["decisions"], true)?
                .to_string()
                .contains("watcher_stopped")
        );
    }
    Ok(())
}

#[test]
fn large_history_has_bounded_answers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = setup(dir.path())?;
    db.execute_batch("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<3000)
 INSERT INTO runs SELECT n,'demo',n,'failed' FROM ids;
 WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<20000)
 INSERT INTO attempts(run_id,status,finished_at) SELECT 1+n%3000,'failed',CURRENT_TIMESTAMP FROM ids;
 INSERT INTO incidents(target,production,tracker,marker,details,deployment,closed_at)
 SELECT 'sample',1,'demo','closed'||r.id,i.details,'{}',unixepoch() FROM runs r JOIN incidents i ON i.id=1 WHERE r.id<=200;")?;
    let production = terminal(dir.path(), &["production"], true)?;
    assert_eq!(production["data"]["closed"]["total"], 201);
    assert_eq!(
        production["data"]["closed"]["items"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    let spend = terminal(dir.path(), &["spend"], true)?;
    assert_eq!(spend["data"]["periods"]["today"]["by_issue"]["total"], 3000);
    Ok(())
}

#[test]
fn damaged_evidence_marks_only_the_affected_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let _db = setup(root)?;
    let settings = json!({"version":1,"state_dir":"state",
        "releases":{"demo":{"checks":{"checkout":"source","branch":"main","policy":"checks.json","seconds":90},
        "rule":"semver","tag_pattern":"v{version}","version_file":"version.json","json_pointer":"/version",
        "issues":"issues.json","previous":"previous","artifacts":["sample"],"build":["./build"],
        "tools":{},"version_command":["inspect"],"install":["install"],"upgrade":["upgrade"]}},
        "deployments":{"sample":{"kind":"test","repository":"demo","orcargo":"orcargo","settings":"stack.yaml",
        "environment":"demo","services":["app"],"seconds":60,"practice_days":7,"way_back":"automatic","checks":{"health":["probe"]}}}});
    fs::write(root.join("factory.json"), settings.to_string())?;
    let folder = root.join("state/releases/demo");
    let history = folder.join("a".repeat(64));
    fs::create_dir_all(&history)?;
    fs::write(
        folder.join("latest.json"),
        json!({"digest":"b".repeat(64)}).to_string(),
    )?;
    fs::write(folder.join("foreign"), "ignored")?;
    fs::write(history.join("record.json"), "{}")?;
    let target = root.join("state/deployments/sample");
    fs::create_dir_all(&target)?;
    fs::write(target.join("current.json"), "{}")?;
    let before = snapshot(root)?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let reply = compare(root, &server, &server.cookie()?, "releases", &["releases"])?;
    shape::check("releases", &reply)?;
    let data = &reply["data"];
    let prepared = &data["prepared"]["items"][0];
    assert_eq!(prepared["state"]["code"], "evidence_changed");
    assert!(
        prepared["check_command"]
            .as_str()
            .unwrap()
            .ends_with("release show 'demo'")
    );
    assert_eq!(
        data["deployments"]["items"][0]["phase"]["code"],
        "unreadable"
    );
    assert!(!data.to_string().contains("release approve"));
    assert_eq!(before, snapshot(root)?);
    Ok(())
}

#[test]
fn damaged_incident_json_fails_watch_commands_but_keeps_the_console_readable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = setup(root)?;
    let store = Store::open_for_read(&root.join("state/factory.sqlite3"))?;
    store.watch_status()?;
    store.watch_show(1, false)?;
    for (update, expected) in [
        (
            "UPDATE incidents SET deployment='bad' WHERE id=1",
            "not_recorded",
        ),
        (
            "UPDATE incidents SET deployment='{}', details='bad' WHERE id=1",
            "unknown",
        ),
        ("UPDATE incidents SET details='[]' WHERE id=1", "unknown"),
    ] {
        db.execute(update, [])?;
        assert!(store.watch_status().is_err());
        assert!(store.watch_show(1, false).is_err());
        let page = terminal(root, &["production"], true)?;
        assert_eq!(
            page["data"]["open"]["items"][0]["causes"]["state"]["code"],
            expected
        );
    }
    Ok(())
}

#[test]
fn causes_agree_after_closure_without_private_excerpts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = setup(root)?;
    let store = Store::open_for_read(&root.join("state/factory.sqlite3"))?;
    let page = |group: &str| -> Result<Value> {
        Ok(terminal(root, &["production"], true)?["data"][group]["items"][0]["causes"].take())
    };
    let old = page("open")?;
    assert_eq!(old["state"]["code"], "not_recorded");
    assert_eq!(old, store.watch_show(1, false)?["causes"]);
    db.execute_batch(r#"UPDATE incidents SET details=json_set(details,'$.checks',json('{}')),
        work='{"patterns":{"memory":{"logs":1}},"explanation":{"likely_cause":"Busy"}}' WHERE id=1;"#)?;
    shape::check("production", &terminal(root, &["production"], true)?)?;
    let opened = page("open")?;
    for group in ["open", "closed"] {
        if group == "closed" {
            db.execute_batch("UPDATE incidents SET closed_at=unixepoch() WHERE id=1; DELETE FROM watch_evidence;")?;
        }
        let show = store.watch_show(1, false)?;
        assert!(show.get("checks").is_none());
        assert!(!show.to_string().contains("hidden-evidence"));
        let mut expected = show["causes"].clone();
        assert_eq!(expected["total"], 3);
        assert_eq!(expected["items"][0]["for"][0]["at"], 2);
        expected["items"][0]["for"][0]["at"] = json!("1970-01-01T00:00:02Z");
        assert_eq!(page(group)?, expected);
        assert_eq!(expected, opened);
        assert!(!expected.to_string().contains("hidden-evidence"));
    }
    db.execute_batch(r#"UPDATE incidents SET work='{"explanation":{"causes":[
        {"cause":"<script>","supports":["contact user@example.invalid"],"contradicts":["codex@private"]}
    ]}}' WHERE id=1;"#)?;
    let filtered = page("closed")?;
    let claim = &filtered["items"][1];
    assert_eq!(claim["sentence"], "[withheld]");
    for side in ["for", "against"] {
        assert_eq!(claim[side][0]["sentence"], "[withheld]");
    }
    db.execute_batch("UPDATE incidents SET details='bad' WHERE id=1;")?;
    assert_eq!(page("closed")?["state"]["code"], "unknown");
    Ok(())
}
