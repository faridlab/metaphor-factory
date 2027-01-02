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

#[test]
fn settlement_requires_an_operator_and_one_terminal_confirmation() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let program = root.join("stack");
    fs::write(
        &program,
        include_str!("../src/workflow/weekly/deploy/fake.py"),
    )?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    fs::write(root.join("orcargo.yaml"), "name: example")?;
    fs::write(
        root.join("state.json"),
        json!({"version":"1.0.0","mode":"good","calls":[],
        "history":{"attempts":[]}})
        .to_string(),
    )?;
    fs::write(root.join("factory.json"),json!({"version":1,"state_dir":"state",
        "approval":{"presence":"terminal","enrolment":"keys"},
        "deployments":{"demo":{"kind":"test","orcargo":program,"environment":"demo",
            "settings":root.join("orcargo.yaml"),"repository":"example","checks":{"health":[program,"health"]},
            "services":["app"],"way_back":"propose","seconds":30,"practice_days":14}}
    }).to_string())?;
    let folder = root.join("state/deployments/demo");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)?;
    let record = json!({"target":"demo","configuration":"prior",
        "release":{"digest":"package","approval":"approved","version":"1.1.0","previous":"1.0.0","migration":null},
        "production_approval":null,"previous":"1.0.0","backup":{"started":1,"finished":2,"succeeded":true,"version":"1.0.0"},
        "attempts":0,"prefix":"initial","update":null,"checks":null,"rollback":null,"recovery":null,
        "data_before":null,"data_after":null,"planted":false,"drill_count":0,"drill":null,
        "phase":"blocked","started_ms":3,"returning_ms":null,"recovery_ms":null,"duration_ms":0});
    let mut id = String::new();
    for byte in Sha256::digest(serde_json::to_vec(&record)?) {
        write!(id, "{byte:02x}")?;
    }
    let view = json!({"record":record,"digest":id,"state":"needs a decision"});
    for name in ["current".into(), id.clone()] {
        fs::write(folder.join(format!("{name}.json")), view.to_string())?;
    }
    let output = Command::new("python3").current_dir(&root).args(["-c",r"
import json,os,pty,select,subprocess,sys
for key in ('CODEX_THREAD_ID','CODEX_SANDBOX','CLAUDECODE','CLAUDE_CODE_ENTRYPOINT','CI'):
    os.environ.pop(key,None)
binary,digest=sys.argv[1:]
for owner in ([],['--operator','owner']):
    master,slave=pty.openpty()
    os.write(master,(digest+'\n').encode())
    result=subprocess.run([binary,'deploy','settle','demo','--digest',digest,'--reason','Checked data',*owner],
        stdin=slave,stderr=slave,stdout=subprocess.PIPE,timeout=30)
    messages=b''
    while select.select([master],[],[],0)[0]:
        messages+=os.read(master,8192)
    os.close(slave)
    os.close(master)
    if not owner:
        assert result.returncode and b'--operator' in messages and b'Type' not in messages, messages
    else:
        assert not result.returncode and messages.count(b'Type the deployment digest')==1, messages
        assert b'Checked data' in messages
        assert json.loads(result.stdout)['record']['confirmations'][0]['method']=='terminal'
",env!("CARGO_BIN_EXE_metaphor-factory"),&id]).output()?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    for (decision, field, expected) in [
        ("started", "operator", "owner"),
        ("succeeded", "method", "terminal"),
    ] {
        let fields: String = db.query_row(
            "SELECT document FROM history_entries JOIN history_details USING(seq)
            WHERE action='deployment-settle' AND decision=?1",
            [decision],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&fields)?["fields"][field],
            expected
        );
    }
    Ok(())
}

#[test]
fn widening_on_test_requires_an_operator() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut config = json!({"version":1,"state_dir":"state","deployments":{"sample":{
        "kind":"test","repository":"demo","environment":"demo","services":["app"],
        "orcargo":"/opt/tools/orcargo","settings":"/opt/stack/orcargo.yaml",
        "checks":{"health":["/opt/tools/health"]},"seconds":60,"practice_days":7,"way_back":"automatic"
    }}});
    for expected in ["interactive operator", "--operator"] {
        fs::write(dir.path().join("factory.json"), config.to_string())?;
        let out = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .env("CI", "1")
            .args(["deploy", "widen", "sample", "--digest", "wrong"])
            .output()?;
        assert!(!out.status.success());
        assert!(String::from_utf8(out.stderr)?.contains(expected));
        config["approval"] = json!({"presence":"terminal","enrolment":"keys"});
    }
    Ok(())
}
