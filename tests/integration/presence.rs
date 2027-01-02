use super::*;

#[test]
fn unsigned_approval_keeps_its_wire_format_and_can_publish_and_integrate() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let output = f
        .runner()?
        .args([
            "run",
            "approve",
            "1",
            "--revision",
            &f.revision,
            "--operator",
            "Fixture",
        ])
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout)?;
    let original = format!(
        "{{\"run\":1,\"tested\":{},\"policy\":{},\"operator\":\"Fixture\",\"recorded_at\":{}}}\n",
        receipt["tested"], receipt["policy"], receipt["recorded_at"]
    );
    assert_eq!(output.stdout, original.as_bytes());
    assert_eq!(
        receipt,
        json!({"run":1,"tested":f.revision,"operator":"Fixture",
        "policy":receipt["policy"],"recorded_at":receipt["recorded_at"]})
    );
    let root = f.root.path();
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM approval_proofs", [], |row| row
            .get::<_, i64>(0))?,
        0
    );
    let unsigned = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(unsigned["approvals"][0]["method"], "unsigned");
    assert!(unsigned["approvals"][0].get("covers_providers").is_none());
    let comments = fs::read_to_string(root.join("tracker/comments"))?;
    assert!(comments.contains("Human approval by Fixture"));
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state","approval":{"presence":"terminal","enrolment":"keys"}}"#,
    )?;
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert!(
        audit["approvals"][0]["error"]
            .as_str()
            .unwrap()
            .contains("unsigned")
    );
    f.integrate(Some("unsigned"))?;
    f.assert_no_delivery()?;
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state"}"#,
    )?;
    f.integrate(Some("GitHub CLI operation failed"))?;
    assert_eq!(f.integrate(None)?["revision"], f.revision);
    Ok(())
}

#[test]
fn automation_cannot_prompt_or_record_an_approval() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let root = f.root.path();
    install(
        root,
        "helper",
        &format!("#!/bin/sh\n: > '{}/started'\nexit 2\n", root.display()),
    )?;
    for method in ["terminal", "touch-id"] {
        fs::write(
            root.join("factory.json"),
            serde_json::to_vec(&json!({"version":1,"state_dir":"state",
            "approval":{"presence":method,"enrolment":"keys","key_file":"blob","helper":root.join("helper")}}))?,
        )?;
        for marker in [
            None,
            Some("CLAUDECODE"),
            Some("CODEX_THREAD_ID"),
            Some("CI"),
        ] {
            let mut cmd = f.runner()?;
            if let Some(name) = marker {
                cmd.env(name, "1");
            }
            let output = cmd
                .args([
                    "run",
                    "approve",
                    "1",
                    "--revision",
                    &f.revision,
                    "--operator",
                    "fixture",
                ])
                .output()?;
            assert!(!output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("interactive operator terminal")
            );
            assert!(!root.join("started").exists());
            assert_eq!(f.cli(&["run", "audit", "1"], None)?["approvals"], json!([]));
        }
    }
    Ok(())
}

#[test]
fn terminal_prompts_once_and_refuses_a_provider_even_with_a_terminal() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let root = f.root.path();
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state","approval":{"presence":"terminal","enrolment":"keys"}}"#,
    )?;
    let output =
        Command::new("python3")
            .current_dir(root)
            .env("FIXTURE", root)
            .env(
                "PATH",
                std::env::join_paths(std::iter::once(root.to_owned()).chain(
                    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
                ))?,
            )
            .args([
                "-c",
                r"
import os, pty, select, subprocess, sys
for key in ('CODEX_THREAD_ID','CODEX_SANDBOX','CLAUDECODE','CLAUDE_CODE_ENTRYPOINT','CI'):
    os.environ.pop(key,None)
binary, rev = sys.argv[1:]
for command, provider in [('run',True),('console',False)]:
    master, slave = pty.openpty()
    os.write(master,(rev+'\n').encode())
    env = os.environ.copy()
    if provider:
        env['CLAUDECODE']='1'
    proc = subprocess.run([binary,command,'approve','1','--revision',rev,'--operator','Fixture'],
        stdin=slave,stderr=slave,stdout=subprocess.PIPE,env=env,timeout=30)
    messages = b''
    while select.select([master],[],[],0)[0]:
        messages += os.read(master,8192)
    os.close(slave)
    os.close(master)
    if provider:
        assert proc.returncode and b'interactive operator terminal' in messages, messages
    else:
        assert proc.returncode == 0 and messages.count(b'Type the tested revision') == 1, messages
",
                env!("CARGO_BIN_EXE_metaphor-factory"),
                &f.revision,
            ])
            .output()?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(audit["approvals"][0]["method"], "terminal");
    assert_eq!(audit["approvals"][0]["covers_providers"], true);
    assert_eq!(audit["approvals"][0]["verified"], true);
    assert!(
        fs::read_to_string(root.join("tracker/comments"))?.contains("Approval method terminal")
    );
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state","approval":{"presence":"touch-id","enrolment":"keys","key_file":"blob"}}"#,
    )?;
    f.integrate(Some("terminal approval is insufficient"))?;
    f.assert_no_delivery()
}
