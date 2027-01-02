#![cfg(unix)]

use std::{fs, path::Path, process::Command};

use anyhow::{Result, ensure};
use metaphor_factory::store::Store;
use rusqlite::Connection;
use serde_json::{Value, json};

fn seed(root: &Path) -> Result<()> {
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state"}"#,
    )?;
    let path = root.join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    Connection::open(path)?.execute_batch(
        "INSERT INTO runs VALUES (1,'tasks',1,'failed'), (2,'tasks',1,'failed'),
             (3,'tasks',2,'registered');
         INSERT INTO attempts(id,run_id,role,status,started_at) VALUES
             (1,1,'implement','completed','2027-01-03 12:00:00'),
             (2,1,'review','completed','2027-01-03 12:01:00'),
             (3,1,'review','not_started','2027-01-03 12:02:00'),
             (4,2,'implement','completed','2027-01-04 12:00:00'),
             (5,2,'review','failed','2027-01-04 12:01:00'),
             (6,2,'review','cancelled','2027-01-04 12:02:00');
         INSERT INTO attempt_usage(attempt_id,project,source,input_tokens,cost_usd,cost_source) VALUES
             (1,'app','reported',2,0.125,'estimated'),
             (2,'app','reported',3,0.125,'estimated'),
             (3,'app',NULL,NULL,NULL,NULL),
             (4,'app','reported',7,0.5,'estimated'),
             (5,'app','reported',11,NULL,NULL),
             (6,'tools',NULL,NULL,NULL,NULL);
         INSERT INTO attempt_models VALUES
             (1,'claude','v','unknown','unknown','unknown','v'),
             (2,'claude','v','unknown','unknown','unknown','v'),
             (3,'claude','v','unknown','unknown','unknown','v'),
             (4,'claude','v','unknown','unknown','unknown','v'),
             (5,'codex','v','unknown','unknown','unknown','v'),
             (6,'codex','v','unknown','unknown','unknown','v');",
    )?;
    Ok(())
}

fn read(root: &Path, args: &[&str]) -> Result<Value> {
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(["--config", "factory.json"])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn assert_usage(row: &Value, without_cost: usize, cost: Option<f64>, input: Option<u64>) {
    assert_eq!(row["without_cost"], without_cost, "{row}");
    assert_eq!(row["cost_complete"], without_cost == 0, "{row}");
    let cost = cost.map_or(
        Value::Null,
        |amount| json!({"amount":amount,"currency":"USD","source":"estimated"}),
    );
    assert_eq!(row["cost"], cost, "{row}");
    assert_eq!(row["token_usage"]["input_tokens"], json!(input), "{row}");
}

#[test]
fn run_audit_reports_cost_coverage_for_started_calls() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    seed(root)?;

    let complete = read(root, &["run", "audit", "1"])?;
    assert_usage(&complete, 0, Some(0.25), Some(5));
    assert_eq!(complete["attempts"][2]["status"], "not_started");

    let partial = read(root, &["run", "audit", "2"])?;
    assert_usage(&partial, 2, Some(0.5), Some(18));

    let empty = read(root, &["run", "audit", "3"])?;
    assert_usage(&empty, 0, None, None);
    assert_eq!(empty["attempts"], json!([]));
    Ok(())
}

#[test]
fn console_usage_reports_cost_coverage_in_every_group() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    seed(root)?;

    let report = read(root, &["console", "usage"])?;
    for (dimension, expected) in [
        (
            "run",
            vec![
                ("1", 2, 2, 0, Some(0.25), Some(5)),
                ("2", 3, 2, 2, Some(0.5), Some(18)),
            ],
        ),
        ("issue", vec![("tasks#1", 5, 4, 2, Some(0.75), Some(23))]),
        (
            "project",
            vec![
                ("app", 4, 4, 1, Some(0.75), Some(23)),
                ("tools", 1, 0, 1, None, None),
            ],
        ),
        (
            "provider",
            vec![
                ("claude", 3, 3, 0, Some(0.75), Some(12)),
                ("codex", 2, 1, 2, None, Some(11)),
            ],
        ),
        (
            "week",
            vec![
                ("2026-12-28", 2, 2, 0, Some(0.25), Some(5)),
                ("2027-01-04", 3, 2, 2, Some(0.5), Some(18)),
            ],
        ),
    ] {
        let groups = report[dimension].as_array().unwrap();
        assert_eq!(groups.len(), expected.len(), "{dimension}");
        for (group, (key, attempts, reporting, without_cost, cost, input)) in
            groups.iter().zip(expected)
        {
            assert_eq!(group["key"], key, "{dimension}");
            assert_eq!(group["attempts"], attempts, "{group}");
            assert_eq!(group["reporting_attempts"], reporting, "{group}");
            assert_usage(group, without_cost, cost, input);
        }
    }
    Ok(())
}
