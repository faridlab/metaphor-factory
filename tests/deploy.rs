#![cfg(unix)]

use std::fs;
use std::process::Command;

use anyhow::Result;
use serde_json::{Value, json};

#[test]
fn deployments_are_opt_in_and_due_is_read_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.json");
    fs::write(&path, r#"{"version":1,"state_dir":"state"}"#)?;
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
        serde_json::from_slice::<Value>(&check.stdout)?,
        json!({"version":1})
    );
    let due = cli(&["deploy", "due"])?;
    assert!(due.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&due.stdout)?,
        json!({"due":[]})
    );
    assert!(
        !cli(&["deploy", "start", "sample", "--release", "wrong"])?
            .status
            .success()
    );
    assert!(!dir.path().join("state").exists());
    Ok(())
}

#[test]
fn unattended_production_and_back_are_refused_before_running_anything() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    let mut target = json!({"repository":"demo","kind":"production","orcargo":"/opt/tools/orcargo",
        "settings":"/opt/stack/orcargo.yaml","environment":"prod","services":["app"],
        "checks":{"health":["/opt/tools/health"]},"way_back":"propose","seconds":60,"practice_days":7});
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .env("CI", "1")
            .args(args)
            .output()
    };
    let write = |entry: &Value| {
        fs::write(
            &config,
            json!({"version":1,"state_dir":"state",
        "deployments":{"demo":entry}})
            .to_string(),
        )
    };
    write(&target)?;
    for args in [
        &["start", "demo", "--release", "wrong"][..],
        &[
            "approve",
            "demo",
            "--release",
            "wrong",
            "--operator",
            "owner",
        ],
        &["back", "demo", "--digest", "wrong"],
        &["settle", "demo", "--digest", "wrong", "--reason", "checked"],
    ] {
        let result = invoke(&[&["deploy"][..], args].concat())?;
        assert!(!result.status.success());
        assert!(String::from_utf8(result.stderr)?.contains("interactive operator"));
    }
    target["kind"] = json!("unknown");
    write(&target)?;
    assert!(!invoke(&["check-config"])?.status.success());
    target.as_object_mut().unwrap().remove("kind");
    write(&target)?;
    assert!(!invoke(&["check-config"])?.status.success());
    assert!(!dir.path().join("state").exists());
    Ok(())
}

#[test]
fn a_second_process_cannot_enter_a_locked_target() -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let program = root.join("program");
    fs::write(&program, "#!/bin/sh\ntouch invoked\nexit 2\n")?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    let settings = root.join("orcargo.yaml");
    fs::write(&settings, "name: example")?;
    fs::write(
        root.join("factory.json"),
        json!({
            "version":1,"state_dir":"state","deployments":{"demo":{
                "kind":"test","orcargo":program,"environment":"demo","settings":settings,
                "repository":"example","checks":{"health":[program]},"services":["app"],
                "way_back":"propose","seconds":30,"practice_days":14
            }}
        })
        .to_string(),
    )?;
    let target = root.join("state/deployments/demo");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&target)?;
    let lease = fs::File::create(target.join("target.lock"))?;
    lease.try_lock()?;
    let show = || {
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(root)
            .args(["deploy", "show", "demo"])
            .output()
    };
    let busy = show()?;
    assert!(!busy.status.success());
    assert!(String::from_utf8(busy.stderr)?.contains("busy"));
    drop(lease);
    assert!(show()?.status.success());
    assert!(!root.join("invoked").exists());
    Ok(())
}
