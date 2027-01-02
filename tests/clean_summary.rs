#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use metaphor_factory::{run::TaskRef, store::Store};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

fn clean(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .arg("clean")
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn recorded_logs(state: &Path) -> Result<[PathBuf; 4]> {
    let artifacts = state.join("artifacts/run-1");
    fs::create_dir_all(&artifacts)?;
    let database = state.join("factory.sqlite3");
    let store = Store::open_for_write(&database)?;
    let run = store.register(TaskRef::new(String::from("fixture"), 1.try_into()?)?)?;
    drop(store.lock_workflow(run.id)?);
    let db = Connection::open(&database)?;
    db.execute("UPDATE runs SET status = 'cancelled' WHERE id = 1", [])?;
    // Keep the ownership record for a run whose worktree is already gone.
    let metadata = fs::metadata(&artifacts)?;
    db.execute(
        "UPDATE run_retention SET worktree = ?1, artifacts_identity = ?2, changed_at = 1
         WHERE run_id = 1",
        params![
            state.join("worktrees/run-1").to_str(),
            format!("{}:{}", metadata.dev(), metadata.ino())
        ],
    )?;

    let logs = [0, 1, 2, 3].map(|index| artifacts.join(format!("gate-{index}-output.log")));
    for (index, log) in logs.iter().enumerate() {
        let name = log
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .context("expected UTF-8 log name")?;
        fs::write(
            artifacts.join(format!("gate-{index}.json")),
            serde_json::to_vec(&json!({"output_artifact": name}))?,
        )?;
    }
    fs::write(&logs[0], [b'a'; 4096])?;
    symlink("missing.log", &logs[1])?;
    fs::create_dir(&logs[2])?;
    fs::write(&logs[3], [b'b'; 8192])?;
    Ok(logs)
}

fn assert_summary(stdout: &str, dry_run: bool, logs: &[PathBuf; 4]) -> Result<()> {
    let report: Value = serde_json::from_str(stdout)?;
    let paths = report["paths"].as_array().context("expected paths array")?;
    let action = if dry_run { "remove" } else { "removed" };
    let symlink_reason = format!("symlink at {}", logs[1].display());
    let directory_reason = "named log is not a regular file";
    let expected = [
        (action, "cancelled"),
        ("keep", symlink_reason.as_str()),
        ("keep", directory_reason),
        (action, "cancelled"),
    ];
    assert_eq!(paths.len(), expected.len());
    for ((entry, log), (word, reason)) in paths.iter().zip(logs).zip(expected) {
        assert_eq!(entry["path"], json!(log));
        assert_eq!(entry["action"], word);
        assert_eq!(entry["reason"], reason);
    }
    let bytes = paths
        .iter()
        .map(|entry| entry["bytes"].as_u64().context("expected path bytes"))
        .sum::<Result<u64>>()?;
    assert!(bytes > 0);
    assert_eq!(report["bytes"], bytes);
    assert_eq!(
        report["summary"],
        json!([
            {"action": action, "reason": "cancelled", "paths": 2, "bytes": bytes},
            {"action": "keep", "reason": symlink_reason, "paths": 1, "bytes": 0},
            {"action": "keep", "reason": directory_reason, "paths": 1, "bytes": 0}
        ])
    );
    assert!(stdout.starts_with(&format!(
        r#"{{"dry_run":{dry_run},"bytes":{bytes},"paths":["#
    )));
    assert!(stdout.contains(r#"],"history_details":0,"summary":["#));
    assert!(stdout.ends_with("]}\n"));
    Ok(())
}

#[test]
fn preview_and_apply_group_paths_in_first_appearance_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().canonicalize()?;
    fs::write(
        path.join("factory.json"),
        r#"{"version":1,"state_dir":"state","retention_days":0,"history":{}}"#,
    )?;
    let logs = recorded_logs(&path.join("state"))?;
    assert_summary(&clean(&path, &[])?, true, &logs)?;
    assert!(logs[0].is_file());
    assert!(logs[3].is_file());

    assert_summary(&clean(&path, &["--apply"])?, false, &logs)?;
    assert!(!logs[0].exists());
    assert!(!logs[3].exists());
    assert!(logs[1].is_symlink());
    assert!(logs[2].is_dir());
    Ok(())
}

#[test]
fn state_without_runs_keeps_exact_output() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(
        root.path().join("factory.json"),
        r#"{"version":1,"state_dir":"state","retention_days":0}"#,
    )?;
    Store::open_for_write(&root.path().join("state/factory.sqlite3"))?;
    assert_eq!(
        clean(root.path(), &[])?,
        "{\"dry_run\":true,\"bytes\":0,\"paths\":[]}\n"
    );
    assert_eq!(
        clean(root.path(), &["--apply"])?,
        "{\"dry_run\":false,\"bytes\":0,\"paths\":[]}\n"
    );
    Ok(())
}
