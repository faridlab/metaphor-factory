#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::process::Command;

#[test]
fn notifications_require_operator_configuration_and_never_send_replies_to_factory()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.json");
    let call = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .arg("--config")
            .arg(&path)
            .args(args)
            .output()
    };
    let mut config = json!({"version":1, "state_dir":"state"});
    fs::write(&path, config.to_string())?;
    assert!(call(&["notify", "run"])?.status.success());
    assert!(!call(&["notify", "test"])?.status.success());
    assert!(!dir.path().join("state").exists());
    config["notifications"] = json!({"channel":{"type":"command","program":"relative"}});
    fs::write(&path, config.to_string())?;
    assert!(!call(&["check-config"])?.status.success());
    let output = dir.path().join("output");
    config["notifications"] = json!({"channel":{"type":"command","program":"/usr/bin/tee","args":[output]},"group_seconds":0});
    fs::write(&path, config.to_string())?;
    let test = call(&["notify", "test"])?;
    assert!(test.status.success());
    assert_eq!(fs::read_to_string(&output)?, "Factory notification test.");
    assert!(!String::from_utf8_lossy(&test.stdout).contains("Factory notification test."));
    assert!(
        call(&["stop", "--all", "--reason", "private"])?
            .status
            .success()
    );
    assert!(call(&["notify", "run"])?.status.success());
    assert_eq!(
        fs::read_to_string(&output)?,
        "Emergency stop. metaphor-factory queue status"
    );
    let list: Value = serde_json::from_slice(&call(&["notify", "list"])?.stdout)?;
    assert_eq!(list[0]["state"], "sent");
    fs::create_dir(dir.path().join(".git"))?;
    assert!(!call(&["notify", "test"])?.status.success());
    Ok(())
}

#[test]
fn failed_command_does_not_change_the_queue_result() -> anyhow::Result<()> {
    use metaphor_factory::{run::TaskRef, store::Store};
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.json");
    let program = dir.path().join("fail");
    fs::write(
        &program,
        "#!/bin/sh\n/bin/cat > /dev/null\necho 'approve'\nexit 1\n",
    )?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    let config = json!({"version":1,"state_dir":"state",
        "notifications":{"channel":{"type":"command","program":program},"group_seconds":0}});
    fs::write(&path, config.to_string())?;
    let store = Store::open_for_write(&dir.path().join("state/factory.sqlite3"))?;
    let run = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    store.enqueue_run(
        run,
        "one",
        r#"{"spec":{"target":{"project":"sample"},"task":"private"}}"#,
    )?;
    store.wait_for_owner(run, true)?;
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .arg("--config")
        .arg(&path)
        .args(["queue", "work"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let list = serde_json::to_value(store.notices()?)?;
        if list[0]["state"] == "retry" {
            assert_eq!(list[0]["attempts"], 1);
            break;
        }
        assert!(Instant::now() < deadline, "{list}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        store.queue_items()?[0].hold_reason.as_deref(),
        Some("exception")
    );
    Ok(())
}
