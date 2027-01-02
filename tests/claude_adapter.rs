use metaphor_factory::claude::Claude;
use metaphor_factory::provider::{
    Activity, Adapter, AuthStatus, Event, ProviderError, Request, Role, Stream, Usage,
};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

mod live;

#[test]
fn claude_2_1_358_reports_usage_even_without_a_structured_review() -> anyhow::Result<()> {
    let mut adapter = Claude::default();
    let mut activities = Vec::new();
    let mut report = None;
    let mut ignored = 0;
    for line in include_str!("fixtures/provider-events/claude.jsonl").lines() {
        match adapter.decode(line) {
            Ok(Some(Event::StartedWithModel { model, .. })) => assert_eq!(model, "claude-opus-5-6"),
            Ok(Some(Event::Activity { kind, path: None })) => activities.push(kind),
            Ok(Some(Event::Progress)) => {}
            Ok(None) => {
                assert_eq!(
                    serde_json::from_str::<Value>(line)?["type"],
                    "rate_limit_event"
                );
                ignored += 1;
            }
            // This capture has a plain result. Only structured reviews can pass.
            Err(ProviderError::InvalidCompletion { usage, error }) => {
                assert!(matches!(
                    *error,
                    ProviderError::InvalidField("structured_output")
                ));
                assert!(report.replace(*usage).is_none());
            }
            other => anyhow::bail!("unexpected Claude event: {other:?}"),
        }
    }
    assert_eq!(ignored, 1);
    assert_eq!(activities, [Activity::Thinking; 4]);
    assert_eq!(
        report,
        Some(Usage {
            input_tokens: Some(209_381),
            cached_input_tokens: Some(0),
            output_tokens: Some(351),
            reasoning_tokens: Some(244),
            cost_usd: Some(1.682_193_4),
        })
    );
    Ok(())
}

#[test]
fn claude_needs_all_three_input_counters() -> anyhow::Result<()> {
    let mut adapter = Claude::default();
    let result = json!({
        "type":"result", "subtype":"success", "is_error":false,
        "structured_output":{"summary":"Reviewed","findings":[]},
        "usage":{"input_tokens":2, "cache_creation_input_tokens":3, "cache_read_input_tokens":7, "output_tokens":0}
    });
    for (missing, expected) in [
        (None, Some(12)),
        (Some("input_tokens"), None),
        (Some("cache_read_input_tokens"), None),
        (Some("cache_creation_input_tokens"), None),
    ] {
        let mut sample = result.clone();
        if let Some(key) = missing {
            sample["usage"].as_object_mut().unwrap().remove(key);
        }
        let Some(Event::Completed {
            usage: Some(usage), ..
        }) = adapter.decode(&sample.to_string())?
        else {
            anyhow::bail!("expected a report with an explicit output count")
        };
        assert_eq!(usage.input_tokens, expected);
        assert_eq!(
            usage.cached_input_tokens,
            (missing != Some("cache_read_input_tokens")).then_some(7)
        );
        assert_eq!(usage.output_tokens, Some(0));
    }
    Ok(())
}

#[test]
fn accepts_only_a_structured_review_result() -> anyhow::Result<()> {
    let mut adapter = Claude::default();
    let mut stream = Stream::default();
    for line in [
        r#"{"type":"system","subtype":"init","session_id":"test"}"#,
        r#"{"type":"assistant","message":{}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"Review done","findings":[]}}"#,
    ] {
        if let Some(event) = adapter.decode(line)? {
            stream.apply(event)?;
        }
    }
    assert_eq!(
        serde_json::from_str::<Value>(&stream.finish(true)?.output)?,
        json!({"summary":"Review done","findings":[]})
    );
    assert!(adapter.decode(r#"{"type":"result","subtype":"success","is_error":false,"result":"I approve this"}"#).is_err());
    assert_eq!(
        adapter
            .decode(r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#)?,
        Some(Event::Failed { usage: None })
    );
    Ok(())
}

#[test]
fn parses_a_structured_finding_and_rejects_unknown_severity() -> anyhow::Result<()> {
    let mut result = json!({
        "type": "result", "subtype": "success", "is_error": false,
        "structured_output": {
            "summary": "Port validation is missing",
            "findings": [{
                "severity": "critical", "category": "validation", "file": "src/net.rs", "line": 12,
                "summary": "Invalid input reaches the listener",
                "failure_scenario": "A zero port is accepted",
                "suggested_fix": "Validate at the configuration boundary"
            }]
        }
    });
    assert!(
        matches!(Claude::default().decode(&result.to_string())?, Some(Event::Completed { output, usage: None })
        if output.contains("src/net.rs") && output.contains("critical"))
    );
    result["structured_output"]["findings"][0]["severity"] = json!("info");
    assert!(Claude::default().decode(&result.to_string()).is_err());
    Ok(())
}

#[test]
#[ignore = "requires authenticated Claude Code and network access"]
fn claude_can_review_a_synthetic_revision_and_handoff() -> anyhow::Result<()> {
    live::requested("claude_can_review_a_synthetic_revision_and_handoff")?;
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("answer.txt");
    fs::write(&source, "three\n")?;
    let git = |args: &[&str]| -> anyhow::Result<String> {
        let outcome = Command::new("git")
            .current_dir(fixture.path())
            .args(args)
            .output()?;
        anyhow::ensure!(outcome.status.success(), "fixture Git command failed");
        Ok(String::from_utf8(outcome.stdout)?)
    };
    git(&["init", "-q"])?;
    git(&["add", "answer.txt"])?;
    git(&[
        "-c",
        "user.name=Factory Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Create fixture",
    ])?;
    let revision = git(&["rev-parse", "HEAD"])?;
    let prompt = format!(
        "Review synthetic revision {}. Handoff: answer.txt changed from 'two' to 'three'. Acceptance criterion: the file states the number after two. Summarize your findings using the review schema.",
        revision.trim()
    );
    let mut adapter = Claude::default();
    anyhow::ensure!(adapter.probe()?.authentication == AuthStatus::ReportedAvailable);
    let mut invocation = adapter.prepare(&Request {
        role: Role::Review,
        checkout: fixture.path(),
        prompt: &prompt,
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
        .ok_or_else(|| anyhow::anyhow!("Claude stdin unavailable"))?;
    stdin.write_all(&invocation.stdin)?;
    drop(stdin);
    let output = child.wait_with_output()?;
    anyhow::ensure!(
        output.status.success(),
        "Claude exited with {}",
        output.status
    );
    let mut stream = Stream::default();
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        if let Some(event) = adapter.decode(line)? {
            stream.apply(event)?;
        }
    }
    let review: Value = serde_json::from_str(&stream.finish(true)?.output)?;
    assert!(review.get("findings").is_some_and(Value::is_array));
    assert_eq!(fs::read_to_string(source)?, "three\n");
    assert_eq!(git(&["status", "--porcelain"])?, "");
    Ok(())
}
