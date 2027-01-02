#![cfg(unix)]

use std::fs;
use std::process::Command;

use anyhow::Result;
use rusqlite::Connection;
use serde_json::{Value, json};

#[test]
fn cli_exit_codes_and_default_cleanup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(root.path())
            .args(args)
            .env("CI", "1")
            .output()
    };
    let config = root.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let path = root.path().join("state/factory.sqlite3");
    assert_eq!(run(&["audit", "verify"])?.status.code(), Some(1));
    assert!(
        !run(&["start", "--all", "--operator", "private-operator"])?
            .status
            .success()
    );
    assert!(!path.exists());
    assert!(
        run(&["queue", "stop", "--operator", "private-operator"])?
            .status
            .success()
    );
    let db = Connection::open(&path)?;
    let tip = || {
        db.query_row("SELECT max(seq) FROM history_entries", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    assert_eq!(tip()?, 2);
    let failed = run(&[
        "run",
        "execute",
        "1",
        "--workspace",
        "example",
        "--project",
        ".",
        "--environment",
        "local",
        "--base",
        "missing",
        "--policy",
        "missing",
        "--task",
        "missing",
    ])?;
    assert!(!failed.status.success());
    assert_eq!(tip()?, 2);
    let clean = run(&["clean"])?;
    assert_eq!(
        serde_json::from_slice::<Value>(&clean.stdout)?,
        json!({"dry_run":true,"bytes":0,"paths":[]})
    );
    assert!(run(&["clean", "--apply"])?.status.success());
    assert_eq!(tip()?, 2);
    let denied = run(&["start", "--all", "--operator", "private-operator"])?;
    assert!(!denied.status.success());
    let export = run(&["audit", "export"])?;
    assert!(export.status.success());
    let lines = String::from_utf8(export.stdout)?;
    assert!(!lines.contains("private-operator"));
    let rows = lines
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2]["decision"], "refused");
    assert_eq!(rows[2]["reason"], "operator-required");
    let anchor = format!("3:{}", rows[2]["hash"].as_str().unwrap());
    let check = || run(&["audit", "verify", "--reference", &anchor]);
    assert_eq!(check()?.status.code(), Some(0));
    fs::write(
        &config,
        r#"{"version":1,"state_dir":"state","history":{"details_days":0}}"#,
    )?;
    let preview = run(&["clean"])?;
    assert_eq!(
        serde_json::from_slice::<Value>(&preview.stdout)?["history_details"],
        1
    );
    assert_eq!(tip()?, 3);
    assert!(run(&["clean", "--apply"])?.status.success());
    assert_eq!(tip()?, 4);
    assert_eq!(check()?.status.code(), Some(0));
    db.execute_batch(
        "DROP TRIGGER history_no_update; UPDATE history_entries SET at=0 WHERE seq=2;",
    )?;
    let changed = check()?;
    assert_eq!(changed.status.code(), Some(3));
    assert_eq!(
        serde_json::from_slice::<Value>(&changed.stdout)?["first_wrong"]["seq"],
        2
    );
    Ok(())
}

#[test]
fn locked_history_and_worker_errors_leave_stop_in_force() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join("factory.json"),
        r#"{"version":1,"state_dir":"state"}"#,
    )?;
    let state = root.path().join("state");
    let path = state.join("factory.sqlite3");
    metaphor_factory::store::Store::open_for_write(&path)?;
    let db = Connection::open(&path)?;
    let stop = || {
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(root.path())
            .args(["stop", "--all", "--reason", "maintenance"])
            .output()
    };
    db.execute_batch(
        "INSERT INTO runs VALUES(1,'fixture',1,'failed');
         INSERT INTO run_stops(run_id,code,reason) VALUES(1,'gate','A required gate failed.');
         BEGIN IMMEDIATE; UPDATE runs SET status='recovered';",
    )?;
    let output = stop()?;
    assert!(output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("could not record emergency stop"));
    assert_eq!(fs::read_to_string(state.join("stop-all"))?, "maintenance");
    db.execute_batch("ROLLBACK")?;
    fs::create_dir_all(state.join("groups"))?;
    fs::write(state.join("groups/group-invalid"), [0xff])?;
    let failed = stop()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8(failed.stderr)?.contains("cleanup unconfirmed"));
    assert_eq!(fs::read_to_string(state.join("stop-all"))?, "maintenance");
    let recorded: i64 = db.query_row(
        "SELECT count(*) FROM history_entries WHERE action='stop-all' AND decision='recorded'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(recorded, 1);
    let reason: String = db.query_row("SELECT code FROM run_stops", [], |row| row.get(0))?;
    assert_eq!(reason, "gate");
    Ok(())
}
