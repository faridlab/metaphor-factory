#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, ensure};
use metaphor_factory::{
    gates::{Gate, GateError},
    handoff::{GateOutcome, Revision},
};
use serde_json::json;

#[test]
fn native_gate_records_failure_and_rejects_uncommitted_inputs() -> Result<()> {
    let repo = tempfile::tempdir()?;
    let root = repo.path();
    let git = |args: &[&str]| -> Result<String> {
        let result = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    };
    git(&["init", "-q"])?;
    git(&["commit", "--allow-empty", "-qm", "Create test revision"])?;
    let revision: Revision = git(&["rev-parse", "HEAD"])?.trim().to_owned().try_into()?;
    let gate: Gate = serde_json::from_value(
        json!({"name":"required test","operation":{"kind":"native","program":"/bin/sh","args":["-c","printf 'stdout marker\\n'; printf 'failed_test_name\\n' >&2; printf 'TOKEN=example-synthetic-canary\\n' >&2; exit 1"]}}),
    )?;
    let cancel = AtomicBool::new(false);
    let mut failed = gate.run(root, &revision, "fixture", Duration::from_secs(2), &cancel)?;
    assert!(failed.outcome == GateOutcome::Failed);
    assert_eq!(failed.exit_code, Some(1));
    assert_eq!(failed.revision.as_str(), revision.as_str());
    let receipt = tempfile::tempdir()?;
    let receipt_path = receipt.path().join("gate-0.json");
    failed.persist(&receipt_path)?;
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&receipt_path)?)?;
    assert_eq!(value["version"], 2);
    assert_eq!(value["command"][0], "/bin/sh");
    assert!(value["duration_ms"].is_u64());
    assert!(value["started_at"].is_u64());
    assert!(value["finished_at"].is_u64());
    assert_eq!(value["failure_reason"], "exit_nonzero");
    let log = receipt.path().join(
        value["output_artifact"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing output artifact"))?,
    );
    let contents = fs::read_to_string(&log)?;
    assert!(contents.contains("stdout marker"));
    assert!(contents.contains("failed_test_name"));
    assert!(!contents.contains("example-synthetic-canary"));
    assert!(!fs::read_to_string(&receipt_path)?.contains("example-synthetic-canary"));
    assert_eq!(fs::metadata(log)?.permissions().mode() & 0o777, 0o600);
    fs::write(root.join("uncommitted"), "dirty")?;
    assert!(matches!(
        gate.run(root, &revision, "fixture", Duration::from_secs(2), &cancel),
        Err(GateError::StaleRevision)
    ));
    Ok(())
}

#[test]
fn cancelling_a_gate_that_changed_files_is_recorded_as_cancelled() -> Result<()> {
    cancel_writing_gate("echo partial > generated; sleep 20")
}

#[test]
fn cancelled_gate_with_non_utf8_index_path_keeps_cancellation() -> Result<()> {
    // The index can hold this path even on filesystems that require UTF-8.
    cancel_writing_gate(
        r#"set -e
blob=$(git hash-object -w --stdin </dev/null)
git update-index --add --cacheinfo "100644,$blob,$(printf 'bad\377')"
touch generated
sleep 20"#,
    )
}

fn cancel_writing_gate(script: &str) -> Result<()> {
    let repo = tempfile::tempdir()?;
    let root = repo.path();
    let git = |args: &[&str]| -> Result<String> {
        let output = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        ensure!(output.status.success(), "fixture Git command failed");
        Ok(String::from_utf8(output.stdout)?)
    };
    git(&["init", "-q"])?;
    git(&["commit", "--allow-empty", "-qm", "Create test revision"])?;
    let revision: Revision = git(&["rev-parse", "HEAD"])?.trim().to_owned().try_into()?;
    let gate: Gate = serde_json::from_value(json!({
        "name": "writes files",
        "operation": {
            "kind": "native", "program": "/bin/sh",
            "args": ["-c", script]
        }
    }))?;
    let cancel = AtomicBool::new(false);
    let record = std::thread::scope(|scope| {
        scope.spawn(|| {
            let started = std::time::Instant::now();
            while !root.join("generated").exists() && started.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        gate.run(root, &revision, "fixture", Duration::from_secs(15), &cancel)
    })?;
    assert!(root.join("generated").exists());
    let reason = record
        .diagnostics
        .and_then(|details| details.failure_reason);
    assert!(reason == Some(metaphor_factory::gates::GateFailure::Cancelled));
    Ok(())
}

#[test]
fn gates_filter_parent_credentials_in_a_synthetic_environment() -> Result<()> {
    const FIXTURE: &str = "FACTORY_ENV_FIXTURE";
    const PROVIDER_KEY: &str = "synthetic-provider-key";
    const CLOUD_KEY: &str = "synthetic-cloud-key";
    const PORT_HINT: &str = "factory-gate-port-hint-fixture-value";
    if std::env::var_os(FIXTURE).is_none() {
        let child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "gates_filter_parent_credentials_in_a_synthetic_environment",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin")
            .env(FIXTURE, "enabled")
            .env("OPENAI_API_KEY", PROVIDER_KEY)
            .env("AWS_SECRET_ACCESS_KEY", CLOUD_KEY)
            .env("FACTORY_PORT_HINT", PORT_HINT)
            .status()?;
        ensure!(child.success(), "gate environment fixture failed");
        return Ok(());
    }

    let repo = tempfile::tempdir()?;
    let name = "gates_filter_parent_credentials_in_a_synthetic_environment";
    let git = |args: &[&str]| -> Result<String> {
        let result = Command::new("git")
            .current_dir(repo.path())
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        ensure!(result.status.success(), "{name}: fixture Git failed");
        Ok(String::from_utf8(result.stdout)?)
    };
    git(&["init", "-q"])?;
    git(&["commit", "--allow-empty", "-qm", "Create test revision"])?;
    let revision = git(&["rev-parse", "HEAD"])?.trim().to_owned().try_into()?;
    let gate: Gate = serde_json::from_value(json!({
        "name": "credential isolation",
        "operation": {
            "kind": "native", "program": "/bin/sh",
            "args": ["-c", "test -z \"${OPENAI_API_KEY+x}${AWS_SECRET_ACCESS_KEY+x}${FACTORY_PORT_HINT+x}\""]
        }
    }))?;
    let record = gate.run(
        repo.path(),
        &revision,
        "fixture",
        Duration::from_secs(2),
        &AtomicBool::new(false),
    )?;
    assert!(record.outcome == GateOutcome::Passed);
    let allowed: Gate = serde_json::from_value(json!({
        "name": "port-specific gate",
        "environment_variables": ["FACTORY_PORT_HINT", "OPENAI_API_KEY", "AWS_SECRET_ACCESS_KEY"],
        "operation": {
            "kind": "native", "program": "/bin/sh",
            "args": ["-c", format!("test \"$FACTORY_PORT_HINT\" = {PORT_HINT} && test -z \"${{OPENAI_API_KEY+x}}${{AWS_SECRET_ACCESS_KEY+x}}\"")]
        }
    }))?;
    let allowed_receipt = allowed.run(
        repo.path(),
        &revision,
        "fixture-4321",
        Duration::from_secs(2),
        &AtomicBool::new(false),
    )?;
    assert!(allowed_receipt.outcome == GateOutcome::Passed);
    let receipt = serde_json::to_value(allowed_receipt)?;
    assert_eq!(receipt["environment"], "fixture-4321");
    assert_eq!(
        receipt["environment_variables"],
        json!(["FACTORY_PORT_HINT"])
    );
    for serialized in [serde_json::to_string(&record)?, receipt.to_string()] {
        for value in [PROVIDER_KEY, CLOUD_KEY, PORT_HINT] {
            assert!(
                !serialized.contains(value),
                "fixture value leaked into receipt"
            );
        }
    }
    Ok(())
}

#[test]
fn large_native_gate_output_preserves_exit_status_and_tail() -> Result<()> {
    let repo = tempfile::tempdir()?;
    let root = repo.path();
    let git = |args: &[&str]| -> Result<String> {
        let result = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        ensure!(result.status.success(), "fixture Git command failed");
        Ok(String::from_utf8(result.stdout)?)
    };
    git(&["init", "-q"])?;
    git(&["commit", "--allow-empty", "-qm", "Create test revision"])?;
    let revision = git(&["rev-parse", "HEAD"])?.trim().to_owned().try_into()?;
    for (code, expected) in [(0, GateOutcome::Passed), (1, GateOutcome::Failed)] {
        let script = format!(
            "printf 'first-fixture-line\\n'; head -c 5242880 /dev/zero | tr '\\000' x; printf '\\nlast-fixture-line\\n'; exit {code}"
        );
        let gate: Gate = serde_json::from_value(json!({
            "name": "noisy fixture",
            "operation": {"kind": "native", "program": "/bin/sh", "args": ["-c", script]},
        }))?;
        let mut receipt = gate.run(
            root,
            &revision,
            "fixture",
            Duration::from_secs(10),
            &AtomicBool::new(false),
        )?;
        assert!(receipt.outcome == expected);
        assert_eq!(receipt.exit_code, Some(code));
        let artifacts = tempfile::tempdir()?;
        receipt.persist(&artifacts.path().join("gate-0.json"))?;
        let details = receipt
            .diagnostics
            .ok_or_else(|| anyhow::anyhow!("missing diagnostics"))?;
        assert!(details.output_truncated);
        let name = details
            .output_artifact
            .ok_or_else(|| anyhow::anyhow!("missing log"))?;
        let log = fs::read_to_string(artifacts.path().join(name))?;
        assert!(log.contains("first-fixture-line"));
        assert!(log.contains("last-fixture-line"));
        assert!(log.len() <= 100 * 1024);
    }
    Ok(())
}
