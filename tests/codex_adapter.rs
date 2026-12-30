use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Result, ensure};
use metaphor_factory::codex::Codex;
use metaphor_factory::provider::{Adapter, AuthStatus, Event, Request, Role, Stream};

#[test]
fn codex_uses_the_last_agent_message_at_turn_completion() -> Result<()> {
    let mut adapter = Codex::default();
    let mut stream = Stream::default();
    for line in [
        r#"{"type":"thread.started","thread_id":"example"}"#,
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"I'll inspect it"}}"#,
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"fixture ready"}}"#,
        r#"{"type":"turn.completed","usage":{"input_tokens":10}}"#,
    ] {
        if let Some(event) = adapter.decode(line)? {
            stream.apply(event)?;
        }
    }
    assert_eq!(stream.finish(true)?.output, "fixture ready");
    assert!(adapter.decode(r#"{"type":"thread.started"}"#).is_err());
    assert_eq!(
        adapter.decode(r#"{"type":"turn.failed"}"#)?,
        Some(Event::Failed)
    );
    Ok(())
}

#[test]
#[ignore = "requires authenticated Codex and network access"]
fn codex_can_run_a_bounded_fixture_edit() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(fixture.path())
            .status()?
            .success()
    );
    let mut adapter = Codex::default();
    let capability = adapter.probe()?;
    ensure!(capability.authentication == AuthStatus::ReportedAvailable);
    let mut invocation = adapter.prepare(&Request {
        role: Role::Implement,
        checkout: fixture.path(),
        prompt: "Create answer.txt in this test checkout with the single line factory-smoke. Then confirm the file was created.",
    })?;
    let mut child = invocation
        .command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("Codex stdin unavailable"))?;
    stdin.write_all(&invocation.stdin)?;
    drop(stdin);
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "Codex exited with {}",
        output.status
    );
    let mut stream = Stream::default();
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        if let Some(event) = adapter.decode(line)? {
            stream.apply(event)?;
        }
    }
    let completion = stream.finish(true)?;
    assert_ne!(completion.output, "");
    assert_eq!(
        fs::read_to_string(fixture.path().join("answer.txt"))?.trim(),
        "factory-smoke"
    );
    Ok(())
}
