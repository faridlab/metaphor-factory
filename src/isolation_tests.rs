use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;

use super::{MountAccess, WorkerConfig};
use crate::{
    codex::Codex,
    gates::Gate,
    handoff::{GateOutcome, Revision},
    provider::{Adapter, Request, Role},
    run::{RunId, RunStatus, TaskRef},
    store::Store,
    supervisor,
};

#[test]
fn a_stalled_engine_probe_has_a_deadline() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let runtime = fixture.path().join("engine");
    fs::write(&runtime, "#!/bin/sh\nexec /bin/sleep 30\n")?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    let config = WorkerConfig {
        runtime,
        socket: fixture.path().join("engine.sock"),
        image: format!("sha256:{}", "1".repeat(64)),
    };
    let started = Instant::now();
    let error = config.open().err().context("engine unexpectedly opened")?;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(error.to_string().contains("info") && error.to_string().contains("timeout"));
    Ok(())
}

#[test]
fn recovery_rejects_foreign_runs_and_partial_labels() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let run = "1".parse()?;
    let path = super::Worker::record_path(fixture.path(), run);
    fs::create_dir(fixture.path().join("artifacts"))?;
    let label = format!("metaphor.factory.worker={}", "a".repeat(32));
    for (id, value) in [(2, label.as_str()), (1, "metaphor.factory.worker=")] {
        let record = json!({"run": id, "socket": "/fixture.sock", "label": value});
        fs::write(&path, serde_json::to_vec(&record)?)?;
        assert!(matches!(
            super::Worker::recover(fixture.path(), run, None),
            Err(super::IsolationError::Record)
        ));
        assert!(path.exists());
    }
    Ok(())
}

#[test]
#[ignore = "requires an approved local container engine and offline synthetic provider image"]
fn recovery_removes_only_the_recorded_worker() -> Result<()> {
    let path = std::env::var_os("FACTORY_TEST_WORKER_CONFIG").context("worker config")?;
    let config: WorkerConfig = serde_json::from_slice(&fs::read(path)?)?;
    let fixture = tempfile::tempdir()?;
    let db = fixture.path().join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    let run = store
        .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
        .id;
    store.set_status(run, RunStatus::Checking)?;
    let worker = config.open()?;
    let other = config.open()?;
    worker.record(fixture.path(), run)?;
    drop(store);
    let result = verify_recovery(&db, run, &worker, &other);
    let cleanup = worker.finish();
    other.finish()?;
    cleanup?;
    result
}

fn verify_recovery(
    db: &Path,
    run: RunId,
    worker: &super::Worker,
    other: &super::Worker,
) -> Result<()> {
    for instance in [worker, other] {
        let config = &instance.config;
        let started = config.engine(
            instance.client_config.path(),
            "run",
            &[
                "--detach",
                "--rm",
                "--pull=never",
                "--network=none",
                "--label",
                &instance.label,
                "--entrypoint",
                "/bin/sleep",
                &config.image,
                "60",
            ],
            Duration::from_secs(30),
        )?;
        anyhow::ensure!(started.status.success(), "could not start fixture");
        anyhow::ensure!(instance.containers()?.len() == 1, "missing fixture");
    }
    let reopened = Store::open_for_write(db)?;
    anyhow::ensure!(
        reopened.confirm_stopped_with_worker(run, Some(&worker.config))? == 1,
        "run was not recovered"
    );
    anyhow::ensure!(worker.containers()?.is_empty(), "worker survived recovery");
    anyhow::ensure!(other.containers()?.len() == 1, "other worker was removed");
    Ok(())
}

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
        (Some(worker), crate::secret_scan::Scanner::default()),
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
