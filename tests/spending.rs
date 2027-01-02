#![cfg(unix)]

use std::{fs, path::Path, process::Command};

use anyhow::{Result, ensure};
use metaphor_factory::store::Store;
use rusqlite::Connection;
use serde_json::{Value, json};

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"));
    cmd.current_dir(root)
        .env("TZ", "America/New_York")
        .args(["--config", "factory.json"]);
    cmd
}

fn read(root: &Path, args: &[&str]) -> Result<Value> {
    let output = command(root).args(args).output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn config(root: &Path) -> Result<()> {
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state","provider_limits":{"day":{"attempts":2}}}"#,
    )?;
    Ok(())
}

#[test]
fn missing_empty_and_legacy_history_and_invalid_dates() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    config(root)?;
    let report = read(root, &["spend"])?;
    assert_eq!(report["total"]["attempts"], 0);
    assert_eq!(report["total"]["complete"], true);
    assert_eq!(report["budget"]["attempts"]["left"], 2);
    assert_eq!(report["by_model"], json!([]));
    assert!(!root.join("state").exists());
    for args in [
        ["--day", "2027-02-30"],
        ["--month", "2027-13"],
        ["--day", "2027-1-02"],
    ] {
        assert!(
            !command(root)
                .arg("spend")
                .args(args)
                .output()?
                .status
                .success()
        );
    }
    fs::create_dir(root.join("state"))?;
    let db = Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute_batch("PRAGMA user_version=2;
        CREATE TABLE runs(id INTEGER PRIMARY KEY, tracker TEXT, issue INTEGER,status TEXT);
        CREATE TABLE attempts(id INTEGER PRIMARY KEY,run_id INTEGER,status TEXT,started_at TEXT,finished_at TEXT);
        CREATE TABLE attempt_events(id INTEGER PRIMARY KEY,attempt_id INTEGER,name TEXT,observed_at TEXT);")?;
    let args = ["spend", "--day", "2027-01-02"];
    assert_eq!(read(root, &args)?["total"]["cost_usd"], json!(0.0));
    db.execute_batch(
        "INSERT INTO runs VALUES(1,'tasks',1,'failed');
        INSERT INTO attempts VALUES(1,1,'failed','2027-01-02 12:00:00','2027-01-02 12:00:01')",
    )?;
    let old = read(root, &args)?;
    assert_eq!(old["total"]["attempts"], 1);
    assert_eq!(old["total"]["without_cost"], 1);
    assert!(old["total"]["tokens"].is_null() && old["total"]["cost_usd"].is_null());
    Ok(())
}

fn database(root: &Path) -> Result<Connection> {
    config(root)?;
    let path = root.join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    Ok(Connection::open(path)?)
}

#[test]
fn spend_groups_partial_usage_by_local_start_and_separates_checks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = database(root)?;
    db.execute_batch(r#"
        INSERT INTO runs VALUES(1,'tasks',1,'failed'),(2,'tasks',1,'registered'),(3,'tasks',2,'failed');
        INSERT INTO run_controls(run_id,workspace,project) VALUES(1,'space','first'),(2,'space','second');
        INSERT INTO attempts(id,run_id,role,status,started_at,finished_at) VALUES
        (1,1,'implement','completed','2027-01-02 05:00:00','2027-01-02 05:00:10'),
        (2,1,'review','completed','2027-01-03 04:59:59','2027-01-03 05:00:10'),
        (3,2,'review','running','2027-01-02 06:00:00',NULL),
        (4,2,'review','not_started','2027-01-02 06:00:01',NULL),
        (5,3,'implement','failed','2027-01-02 07:00:00','2027-01-02 07:01:00'),
        (6,3,'implement','failed','2027-01-02 04:59:59','2027-01-02 05:00:01');
        INSERT INTO attempt_usage(attempt_id,project,input_tokens,output_tokens,cost_usd)
          VALUES(1,'a',4,3,NULL),(2,'a',2,1,0.0125),(3,'b',NULL,NULL,NULL),(5,'c',NULL,NULL,NULL);
        INSERT INTO attempt_models VALUES(1,'codex','v','unknown','writer','unknown','v'),
            (2,'claude','v','critic','other','unknown','v'),(5,'generic','v','unknown','unknown','unknown','v');
        INSERT INTO attempt_events(id,attempt_id,name) VALUES(1,2,'agent');
        INSERT INTO event_details(event_id,summary) VALUES(1,'{"id":"reader"}');
        INSERT INTO provider_waits(provider,since,selection,next_check,seconds) VALUES('claude',0,'{}',0,1);
        INSERT INTO provider_wait_checks(provider,started_at,finished_at,cost_usd)
        VALUES('claude',unixepoch('2027-01-02 08:00:00'),unixepoch('2027-01-02 08:00:01'),0.5);"#)?;
    let report = read(root, &["spend", "--day", "2027-01-02"])?;
    assert_eq!(report["total"]["attempts"], 4);
    assert_eq!(report["total"]["running"], 1);
    assert_eq!(report["total"]["without_cost"], 3);
    assert_eq!(report["total"]["complete"], false);
    assert_eq!(report["total"]["tokens_complete"], false);
    assert_eq!(report["total"]["tokens"], 10);
    assert_eq!(report["total"]["cost_usd"], 0.0125);
    assert_eq!(report["by_role"][0]["agent"], "reader");
    assert_eq!(report["by_model"][0]["model"], "critic");
    assert_eq!(report["by_feature"][0]["runs"], 2);
    assert_eq!(report["by_project"].as_array().unwrap().len(), 3);
    assert!(
        report["by_model"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["model_source"] == "reported"
                && row["model"] == "writer"
                && row["cost_usd"].is_null())
    );
    for key in ["by_project", "by_role", "by_model", "by_feature"] {
        let groups = report[key].as_array().unwrap();
        for field in ["attempts", "running", "tokens", "without_cost"] {
            assert_eq!(
                groups.iter().filter_map(|r| r[field].as_u64()).sum::<u64>(),
                report["total"][field].as_u64().unwrap()
            );
        }
        assert_eq!(
            json!(
                groups
                    .iter()
                    .filter_map(|r| r["cost_usd"].as_f64())
                    .sum::<f64>()
            ),
            report["total"]["cost_usd"]
        );
    }
    assert_eq!(report["limit_checks"]["cost_usd"], 0.5);
    assert_eq!(
        read(root, &["spend", "--month", "2027-01"])?["total"]["attempts"],
        5
    );
    assert_eq!(
        read(root, &["spend", "--day", "2027-01-03"])?["total"]["attempts"],
        0
    );
    Ok(())
}

#[test]
fn plan_survives_missing_configuration_database_and_bad_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("policy.json"),
        r#"{"version":1,"write_paths":["src"],"attempts":1,"timeout_seconds":20,
      "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]}"#,
    )?;
    let args = ["plan", "--policy", "policy.json"];
    let before = read(root, &args)?;
    assert_eq!(before["estimate"]["known"], false);
    assert_eq!(
        before["estimate"]["basis"]["models"]["implement"],
        json!({"provider":"codex","model":null})
    );
    config(root)?;
    let empty = read(root, &args)?;
    assert_eq!(empty["estimate"]["known"], false);
    assert!(empty["estimate"]["reason"].is_string());
    assert!(!root.join("state").exists());
    fs::create_dir(root.join("state"))?;
    fs::write(root.join("state/factory.sqlite3"), "invalid")?;
    let broken = read(root, &args)?;
    assert_eq!(broken["estimate"]["known"], false);
    assert!(
        broken["estimate"]["reason"]
            .as_str()
            .unwrap()
            .contains("read")
    );
    let path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["context"] = json!({"solutions":true});
    fs::write(path, serde_json::to_vec(&policy)?)?;
    let output = command(root).args(args).output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("SQLite run store"));
    Ok(())
}

#[test]
fn queue_and_show_keep_rows_when_a_policy_is_missing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = database(root)?;
    let request = json!({"spec":{"target":{"workspace":"sample","project":"app","environment":"test"},
      "policy":"missing.json","task":"task.md","base":"HEAD"},"tracker_path":"tracker","fingerprint":vec![0;32]});
    db.execute_batch("INSERT INTO runs VALUES(1,'tasks',1,'registered'),(2,'tasks',2,'failed'),(3,'tasks',3,'needs_input')")?;
    db.execute("INSERT INTO queue_entries(run_id,issue_id,request) SELECT id,CAST(issue AS TEXT),?1 FROM runs",[request.to_string()])?;
    let items = read(root, &["queue", "list"])?;
    assert_eq!(items.as_array().unwrap().len(), 3);
    for (item, state) in
        items
            .as_array()
            .unwrap()
            .iter()
            .zip(["not_started", "finished", "waiting"])
    {
        let rest = &item["remaining"];
        assert_eq!(rest["state"], state);
        assert!(rest["seconds"].is_null() && rest["reason"].is_string());
    }
    assert_eq!(
        read(root, &["run", "show", "1"])?["remaining"],
        items[0]["remaining"]
    );
    Ok(())
}
