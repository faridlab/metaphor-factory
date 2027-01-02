use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Result, ensure};
use metaphor_factory::codex::Codex;
use metaphor_factory::provider::{
    Activity, Adapter, AuthStatus, Event, Request, Role, Stream, Usage,
};

mod live;

#[cfg(unix)]
#[path = "codex_adapter/limits.rs"]
mod limits;

#[cfg(unix)]
#[path = "codex_adapter/reconnect.rs"]
mod reconnect;

#[test]
fn codex_0_180_0_reports_activity_and_usage() -> Result<()> {
    let mut adapter = Codex::default();
    let mut stream = Stream::default();
    let mut activities = Vec::new();
    for line in include_str!("fixtures/provider-events/codex.jsonl").lines() {
        if let Some(event) = adapter.decode(line)? {
            if let Event::Activity { kind, path } = &event {
                if *kind == Activity::Editing {
                    assert_eq!(path.as_deref(), Some("/checkout/calc.py"));
                } else {
                    assert!(path.is_none());
                }
                activities.push(*kind);
            }
            stream.apply(event)?;
        }
    }
    let mut expected = vec![Activity::Waiting];
    expected.extend([Activity::RunningCommand; 11]);
    expected.extend([Activity::Editing; 2]);
    expected.extend([Activity::RunningCommand; 5]);
    assert_eq!(activities, expected);
    let completed = stream.finish(true)?;
    assert_eq!(completed.output, "synthetic message");
    assert_eq!(
        completed.usage,
        Some(Usage {
            input_tokens: Some(107_263),
            cached_input_tokens: Some(101_389),
            output_tokens: Some(395),
            reasoning_tokens: Some(0),
            cost_usd: None,
        })
    );
    Ok(())
}

#[test]
fn codex_cache_counters_are_parts_of_input() -> Result<()> {
    let mut adapter = Codex::default();
    let failed = adapter.decode(
        r#"{"type":"turn.failed","usage":{
        "input_tokens":17,"cached_input_tokens":9,"cache_write_input_tokens":4
    }}"#,
    )?;
    let mut stream = Stream::default();
    stream.apply(failed.ok_or_else(|| anyhow::anyhow!("missing failure"))?)?;
    let Stream::Failed {
        usage: Some(usage), ..
    } = stream
    else {
        anyhow::bail!("failed turn lost its usage")
    };
    assert_eq!(usage.input_tokens, Some(17));
    assert_eq!(usage.cached_input_tokens, Some(9));
    Ok(())
}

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
        Some(Event::Failed { usage: None })
    );
    Ok(())
}

#[test]
#[ignore = "requires authenticated Codex and network access"]
fn codex_can_run_a_bounded_fixture_edit() -> Result<()> {
    live::requested("codex_can_run_a_bounded_fixture_edit")?;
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
