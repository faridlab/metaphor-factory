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
