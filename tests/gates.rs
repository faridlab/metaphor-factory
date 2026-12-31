#![cfg(unix)]

use std::fs;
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
        json!({"name":"required test","operation":{"kind":"native","program":"false","args":[]}}),
    )?;
    let cancel = AtomicBool::new(false);
    let failed = gate.run(root, &revision, "fixture", Duration::from_secs(2), &cancel)?;
    assert!(failed.outcome == GateOutcome::Failed);
    assert_eq!(failed.exit_code, Some(1));
    assert_eq!(failed.revision.as_str(), revision.as_str());
    fs::write(root.join("uncommitted"), "dirty")?;
    assert!(matches!(
        gate.run(root, &revision, "fixture", Duration::from_secs(2), &cancel),
        Err(GateError::StaleRevision)
    ));
    Ok(())
}

#[test]
fn gates_filter_parent_credentials_in_a_synthetic_environment() -> Result<()> {
    const FIXTURE: &str = "FACTORY_ENV_FIXTURE";
    if std::env::var_os(FIXTURE).is_none() {
        let child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "gates_filter_parent_credentials_in_a_synthetic_environment",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin")
            .env(FIXTURE, "enabled")
            .env("OPENAI_API_KEY", "synthetic-provider-key")
            .env("AWS_SECRET_ACCESS_KEY", "synthetic-cloud-key")
            .env("FACTORY_PORT_HINT", "4321")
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
            "args": ["-c", "test \"$FACTORY_PORT_HINT\" = 4321 && test -z \"${OPENAI_API_KEY+x}${AWS_SECRET_ACCESS_KEY+x}\""]
        }
    }))?;
    let allowed_receipt = allowed.run(
        repo.path(),
        &revision,
        "fixture",
        Duration::from_secs(2),
        &AtomicBool::new(false),
    )?;
    assert!(allowed_receipt.outcome == GateOutcome::Passed);
    let receipt = serde_json::to_value(allowed_receipt)?;
    assert_eq!(
        receipt["environment_variables"],
        json!(["FACTORY_PORT_HINT"])
    );
    assert!(!receipt.to_string().contains("4321"));
    Ok(())
}
