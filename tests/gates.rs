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
