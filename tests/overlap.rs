#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use metaphor_factory::{run::TaskRef, store::Store};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

fn factory(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.org",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn review(root: &Path, db: &Connection, base: &str, revision: &str) -> Result<()> {
    let artifacts = root.join("state/artifacts/run-1");
    fs::create_dir_all(&artifacts)?;
    fs::write(
        artifacts.join("handoff.json"),
        serde_json::to_vec(&json!({
            "version":1, "run_id":1, "source":"codex", "reviewer":"claude",
            "base":base, "tested":revision, "environment":"local",
            "changed_files":["api.rs"], "remaining_work":[],
            "evidence":[{"gate":"check","revision":revision,"environment":"local",
                "outcome":"passed","source":"runner","artifact":"check.json"}]
        }))?,
    )?;
    db.execute("INSERT OR REPLACE INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings,blocking_findings)
        VALUES(1,1,?1,'local','policy',?2,0,0)", params![revision,root.to_str()])?;
    Ok(())
}

fn setup(root: &Path) -> Result<(String, String)> {
    git(root, &["init"])?;
    fs::write(root.join("api.rs"), "pub fn reserve() {}\n")?;
    git(root, &["add", "api.rs"])?;
    git(root, &["commit", "-m", "initial"])?;
    let base = git(root, &["rev-parse", "HEAD"])?;
    fs::write(root.join("api.rs"), "pub fn reserve(count: u32) {}\n")?;
    git(root, &["commit", "-am", "signature"])?;
    let revision = git(root, &["rev-parse", "HEAD"])?;
    fs::write(
        root.join("factory.json"),
        serde_json::to_vec(&json!({
            "version":1,"state_dir":"state","overlap":{"mode":"hold"},
            "workspaces":{"sample":{"root":".","source":"git","environments":{"local":{}}}}
        }))?,
    )?;
    fs::write(
        root.join("policy.json"),
        r#"{"version":1,"write_paths":["client"],"timeout_seconds":10,"attempts":1,"gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]}"#,
    )?;
    fs::write(
        root.join("task.md"),
        "Add a call to reserve() in client/main.rs",
    )?;
    Ok((base, revision))
}

#[test]
fn queue_holds_a_new_caller_and_binds_the_exception_to_one_diff() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let (base, revision) = setup(&root)?;
    let path = root.join("state/factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    let first = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    store.record_target(first, "sample", ".")?;
    let second = store
        .register(TaskRef::new("sample".into(), 2.try_into()?)?)?
        .id;
    // Invalid fingerprint keeps the fixture offline if the overlap check allows dispatch.
    let request = json!({"spec":{"target":{"workspace":"sample","project":".","environment":"local"},
        "base":base,"task":root.join("task.md"),"policy":root.join("policy.json")},
        "fingerprint":vec![0;32],"tracker_path":root});
    store.enqueue_run(second, "second", &request.to_string())?;
    let db = Connection::open(&path)?;
    db.execute_batch(
        "UPDATE runs SET status='awaiting_approval' WHERE id=1;
        INSERT INTO attempts(id,run_id,status,role) VALUES(1,1,'completed','review');",
    )?;
    review(&root, &db, &base, &revision)?;
    let work = || factory(&root, &["queue", "work"]);
    assert!(work()?.contains("same_contract"));
    let status = factory(&root, &["queue", "status"])?;
    assert_eq!(serde_json::from_str::<Value>(&status)?["held"], 1);
    for output in [
        status,
        factory(&root, &["queue", "decisions"])?,
        factory(&root, &["console", "show", "2"])?,
    ] {
        for word in ["estimate", "reserve", "api.rs", "same_contract"] {
            assert!(output.contains(word), "{output}");
        }
    }
    factory(
        &root,
        &[
            "queue",
            "override-overlap",
            "2",
            "1",
            "--revision",
            &revision,
            "--operator",
            "owner",
            "--reason",
            "Compatible adapter",
        ],
    )?;
    assert!(work()?.contains("Compatible adapter"));
    assert_ne!(
        store.queue_items()?[0].hold_reason.as_deref(),
        Some("overlap")
    );
    fs::write(root.join("api.rs"), "pub fn reserve(count: u64) {}\n")?;
    git(&root, &["commit", "-am", "another signature"])?;
    let next = git(&root, &["rev-parse", "HEAD"])?;
    review(&root, &db, &base, &next)?;
    let changed = work()?;
    assert!(changed.contains("same_contract"));
    assert!(!changed.contains("Compatible adapter"));
    assert!(
        store
            .override_overlap(second, first, &revision, "owner", "Previous revision")
            .is_err()
    );
    assert_eq!(
        store.queue_items()?[0].hold_reason.as_deref(),
        Some("overlap")
    );
    db.execute(
        "INSERT INTO approvals(run_id,attempt_id,revision,policy,operator)
        VALUES(1,1,?1,'policy','owner')",
        [&next],
    )?;
    work()?;
    assert_eq!(
        store.queue_items()?[0].hold_reason.as_deref(),
        Some("overlap")
    );
    db.execute(
        "INSERT INTO run_coordination(run_id,issue_id) VALUES(1,'first')",
        [],
    )?;
    fs::write(
        root.join("state/artifacts/run-1/integration.json"),
        serde_json::to_vec(&json!({"branch":"delivery","revision":next,"issue":"first"}))?,
    )?;
    work()?;
    assert_ne!(
        store.queue_items()?[0].hold_reason.as_deref(),
        Some("overlap")
    );
    Ok(())
}
