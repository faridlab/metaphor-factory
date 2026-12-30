use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

fn factory(config: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .arg("--config")
        .arg(config)
        .args(args)
        .output()?)
}

#[test]
fn run_can_be_read_by_a_new_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;

    let registered = factory(
        &config,
        &[
            "run",
            "register",
            "--tracker",
            "metaphor-dit",
            "--issue",
            "13",
        ],
    )?;
    ensure!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let run: Value = serde_json::from_slice(&registered.stdout)?;
    let id = run
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow::anyhow!("missing run ID"))?;
    assert_eq!(
        run,
        json!({ "id": id, "task": { "tracker": "metaphor-dit", "issue": 13 }, "status": "registered" })
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&registered.stderr)?,
        json!({ "event": "run_registered", "run_id": id })
    );
    assert!(dir.path().join("state/factory.sqlite3").is_file());

    let reopened = factory(&config, &["run", "show", &id.to_string()])?;
    ensure!(
        reopened.status.success(),
        "{}",
        String::from_utf8_lossy(&reopened.stderr)
    );
    assert_eq!(serde_json::from_slice::<Value>(&reopened.stdout)?, run);
    Ok(())
}

#[test]
fn audit_exports_metadata_without_local_paths_or_operator_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let registered = factory(
        &config,
        &["run", "register", "--tracker", "test-dit", "--issue", "42"],
    )?;
    ensure!(
        registered.status.success(),
        "could not register fixture run"
    );
    let db = rusqlite::Connection::open(dir.path().join("state/factory.sqlite3"))?;
    db.execute_batch(
        "INSERT INTO attempts(id, run_id, status, role, started_at, finished_at)
         VALUES (1, 1, 'completed', 'review', '2026-01-01 00:00:00', '2026-01-01 00:00:12');
         INSERT INTO attempt_events(attempt_id, name) VALUES (1, 'provider_completed');
         INSERT INTO reviews(run_id, attempt_id, revision, environment, policy, worktree, findings)
         VALUES (1, 1, 'tested-revision', 'fixture', 'policy-digest', '/private-path-canary', 0);
         INSERT INTO approvals(run_id, attempt_id, revision, policy, operator)
         VALUES (1, 1, 'tested-revision', 'policy-digest', 'private-operator-canary');",
    )?;
    let output = factory(&config, &["run", "audit", "1"])?;
    ensure!(output.status.success(), "could not export fixture audit");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("canary"));
    let audit: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(audit["run"]["task"]["issue"], 42);
    assert_eq!(audit["attempts"][0]["duration_seconds"], 12);
    assert_eq!(audit["attempts"][0]["event_count"], 1);
    assert_eq!(audit["review"]["environment"], "fixture");
    assert_eq!(audit["approvals"][0]["revision"], "tested-revision");
    assert_eq!(audit["remaining_quota"], Value::Null);
    #[cfg(unix)]
    {
        let console = factory(&config, &["console", "show", "1"])?;
        ensure!(
            console.status.success(),
            "could not read fixture in the console"
        );
        let lines = String::from_utf8(console.stdout)?;
        assert!(lines.contains("Run 1  approved  DIT test-dit #42"));
        assert!(lines.contains("Review findings  0"));
        assert!(lines.contains("12s"));
        assert!(!lines.contains("canary"));
    }
    Ok(())
}

#[test]
fn configuration_validation_does_not_create_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    for value in [
        "{",
        r#"{"version":2,"state_dir":"state"}"#,
        r#"{"version":1,"state_dir":""}"#,
        r#"{"version":1,"state_dir":"state","unexpected":true}"#,
    ] {
        fs::write(&config, value)?;
        let checked = factory(&config, &["check-config"])?;
        assert!(!checked.status.success());
        assert!(!dir.path().join("state").exists());
    }
    Ok(())
}

#[test]
fn resolves_existing_git_project_and_rejects_paths_outside_workspace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().canonicalize()?;
    let workspace = base.join("workspace");
    let project = workspace.join("storefront");
    fs::create_dir_all(&project)?;
    for repo in [&workspace, &project] {
        let init = Command::new("git")
            .args(["init", "-q"])
            .arg(repo)
            .output()?;
        ensure!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
    }

    let config = base.join("factory.json");
    fs::write(
        &config,
        r#"{
        "version": 1,
        "state_dir": "state",
        "workspaces": {
            "shop": { "root": "workspace", "source": "git", "environments": { "local": {} } }
        }
    }"#,
    )?;
    let select = |path| {
        factory(
            &config,
            &[
                "resolve",
                "--workspace",
                "shop",
                "--project",
                path,
                "--environment",
                "local",
            ],
        )
    };

    let selected = select("storefront")?;
    ensure!(
        selected.status.success(),
        "{}",
        String::from_utf8_lossy(&selected.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&selected.stdout)?,
        json!({
            "workspace_root": workspace,
            "project_root": project,
            "environment": "local",
            "orcargo": { "status": "unsupported" }
        })
    );
    let rejected = select("..")?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("outside the workspace root"));
    assert!(!base.join("state").exists());
    Ok(())
}
