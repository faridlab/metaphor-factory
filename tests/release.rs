#![cfg(unix)]

use std::fs;
use std::process::Command;

use anyhow::Result;
use serde_json::json;

#[test]
fn release_is_opt_in_and_approval_requires_a_human() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .env("CI", "1")
            .args(args)
            .output()
    };
    let check = cli(&["check-config"])?;
    assert!(check.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&check.stdout)?,
        json!({"version":1})
    );
    assert!(!cli(&["release", "prepare", "demo"])?.status.success());
    let denied = cli(&[
        "release",
        "approve",
        "demo",
        "--digest",
        "wrong",
        "--operator",
        "owner",
    ])?;
    assert!(!denied.status.success());
    assert!(String::from_utf8(denied.stderr)?.contains("interactive operator"));
    assert!(!dir.path().join("state").exists());
    Ok(())
}
