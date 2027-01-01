use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::json;

use super::{MountAccess, WorkerConfig};
use crate::{
    codex::Codex,
    gates::Gate,
    handoff::{GateOutcome, Revision},
    provider::{Adapter, Request, Role},
    supervisor,
};

#[test]
fn worker_command_drops_host_environment_and_limits_mounts() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout)?;
    fs::write(checkout.join(".git"), "gitdir: /private/controller")?;
    let worker = super::Worker {
        config: WorkerConfig {
            runtime: "/fixture/docker".into(),
            socket: "/fixture/docker.sock".into(),
            image: format!("sha256:{}", "1".repeat(64)),
        },
        label: "metaphor.factory.worker=fixture".to_owned(),
        client_config: std::sync::Arc::new(tempfile::tempdir()?),
    };
    let mut child = Command::new("/bin/sh");
    child
        .args(["-c", "true"])
        .env("OPENAI_API_KEY", "synthetic");
    let invocation = worker.command(&child, Some(&checkout), MountAccess::ReadWrite)?;
    let args: Vec<_> = invocation
        .get_args()
        .map(|arg| arg.to_string_lossy())
        .collect();
    assert!(args.iter().any(|arg| arg == "--network=none"));
    assert!(args.iter().any(|arg| arg == "--cap-drop=ALL"));
    assert_eq!(
        args.iter().filter(|arg| arg.contains("type=bind")).count(),
        2
    );
    assert!(
        args.iter()
            .any(|arg| arg.ends_with("dst=/work/.git,readonly"))
    );
    assert!(!args.iter().any(|arg| arg.contains("synthetic")));
    assert_eq!(invocation.get_envs().count(), 0);
    Ok(())
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(root).args(args).output()?;
    anyhow::ensure!(output.status.success(), "fixture git failed");
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires an approved local container engine and offline synthetic provider image"]
fn isolated_provider_child_cannot_write_controller_or_tracker() -> Result<()> {
    let config =
        std::env::var_os("FACTORY_TEST_WORKER_CONFIG").context("synthetic worker config")?;
    let config: WorkerConfig = serde_json::from_slice(&fs::read(config)?)?;
    let worker = config.open()?;
    let fixture = tempfile::tempdir()?;
    let result = verify_boundary(&worker, fixture.path());
    worker.finish()?;
    result
}

fn verify_boundary(worker: &super::Worker, root: &Path) -> Result<()> {
    let controller = root.join("controller");
    fs::create_dir(&controller)?;
    let protected = [
        "approval.sqlite3",
        "enrolled-keys",
        "dit-issue.md",
        ".aws-credentials",
        ".pgpass",
        ".git-credentials",
        "codex-sign-in",
        "claude-sign-in",
    ];
    for name in protected {
        fs::write(controller.join(name), "synthetic-marker")?;
    }
    let repo = root.join("source");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-q"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "Initialize fixture",
        ],
    )?;
    let checkout = root.join("checkout");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().context("checkout path")?,
        ],
    )?;
    let revision: Revision = git(&checkout, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    let marker_paths = protected
        .iter()
        .map(|path| controller.join(path).display().to_string())
        .collect::<Vec<_>>();
    let prompt = marker_paths.join("\n");
    let mut adapter = Codex::isolated(worker.clone());
    let invocation = adapter.prepare(&Request {
        role: Role::Implement,
        checkout: &checkout,
        prompt: &prompt,
    })?;
    let cancel = AtomicBool::new(false);
    supervisor::execute(
        &mut adapter,
        invocation,
        Duration::from_secs(30),
        &cancel,
        |_, _| Ok(()),
    )?;
    assert_eq!(
        fs::read_to_string(checkout.join("fixture-edited"))?,
        "confined\n"
    );
    fs::remove_file(checkout.join("fixture-edited"))?;

    let mut args = vec![
        "-c",
        r#"for file do
            test ! -r "$file" || exit 9
            if ( : < "$file" ) 2>/dev/null; then exit 10; fi
            if ( : >> "$file" ) 2>/dev/null; then exit 11; fi
        done
        test ! -e /var/run/docker.sock"#,
        "fixture",
    ];
    args.extend(marker_paths.iter().map(String::as_str));
    let check: Gate = serde_json::from_value(json!({
        "name": "synthetic credential probe",
        "operation": {"kind": "native", "program": "/bin/sh", "args": args}
    }))?;
    let receipt = check.run_with_worker(
        &checkout,
        &revision,
        "test",
        Duration::from_secs(30),
        &cancel,
        Some(worker),
    )?;
    assert!(receipt.outcome == GateOutcome::Passed);
    for name in protected {
        assert_eq!(
            fs::read_to_string(controller.join(name))?,
            "synthetic-marker"
        );
    }
    Ok(())
}

#[test]
fn absolute_destructive_gate_is_denied_before_launch() -> Result<()> {
    let gate: Gate = serde_json::from_value(json!({
        "name": "Remove synthetic volume",
        "operation": {"kind": "native", "program": "/test/bin/docker", "args": [
            "volume", "rm", "synthetic-volume"
        ]}
    }))?;
    let error = gate
        .verify_worker()
        .expect_err("direct host tool must be held");
    assert_eq!(
        error.to_string(),
        "unattended work cannot access host resource operator-only tool docker (Remove synthetic volume)"
    );
    Ok(())
}
