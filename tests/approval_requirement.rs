#![cfg(unix)]

use anyhow::Result;
use serde_json::json;
use std::{fs, process::Command};

#[test]
fn operator_cannot_redirect_the_system_requirement() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("factory.json");
    let mut config = json!({"version":1,"state_dir":"state","approval":{
        "presence":"terminal","enrolment":"keys","helper":root.join("no-helper")}});
    fs::write(&path, config.to_string())?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"));
    command
        .arg("--config")
        .arg(&path)
        .args(["approval", "status"]);
    let before = command.output()?;
    assert!(before.status.success(), "{before:?}");
    let decoy = root.join("approval-requirement.json");
    for folder in [
        "",
        ".config/metaphor-factory",
        "metaphor-factory",
        "Library/Application Support/metaphor-factory",
    ] {
        let location = root.join(folder);
        fs::create_dir_all(&location)?;
        fs::write(
            location.join("approval-requirement.json"),
            r#"{"version":1,"presence":"touch-id"}"#,
        )?;
    }
    for variable in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_CONFIG_DIRS",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
    ] {
        command.env(variable, root);
    }
    command
        .env("FACTORY_APPROVAL_REQUIREMENT", &decoy)
        .env("METAPHOR_FACTORY_APPROVAL_REQUIREMENT", &decoy);
    let after = command.output()?;
    assert!(after.status.success(), "{after:?}");
    assert_eq!(before.stdout, after.stdout);
    config["requirement"] = json!(decoy);
    fs::write(&path, config.to_string())?;
    let refused = command.output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("unknown field `requirement`"));
    Ok(())
}
