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
