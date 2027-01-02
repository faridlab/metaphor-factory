use anyhow::Result;
use metaphor_factory::{
    codex::Codex,
    provider::{Adapter, Event, ProviderError, Role, Stream},
    registry::Registry,
};
use serde_json::{Value, json};

const START: &str = r#"{"type":"thread.started","thread_id":"fixture"}"#;
const DETAIL: &str = "stream disconnected before completion: error sending request";
const NOTICE: &str =
    "Reconnecting... 2/5 (stream disconnected before completion: error sending request)";
const REVIEW: &str = r#"{"summary":"Reviewed","findings":[]}"#;

fn roles() -> Result<Registry> {
    Ok(serde_json::from_value(json!([
        {"id":"writer","adapter":"codex","roles":["implement"]},
        {"id":"reader","adapter":"codex","roles":["review"]}
    ]))?)
}

fn apply(adapter: &mut impl Adapter, stream: &mut Stream, line: &str) -> Result<()> {
    if let Some(event) = adapter.decode(line)? {
        stream.apply(event)?;
    }
    Ok(())
}

#[test]
fn recorded_reconnects_can_complete_for_both_roles() -> Result<()> {
    let registry = roles()?;
    for capture in [
        include_str!("../fixtures/provider-events/codex-reconnect/dropped-recovered.jsonl"),
        include_str!("../fixtures/provider-events/codex-reconnect/high-demand-recovered.jsonl"),
        include_str!("../fixtures/provider-events/codex-reconnect/network-wait-recovered.jsonl"),
        include_str!("../fixtures/provider-events/codex-reconnect/server-error-recovered.jsonl"),
        include_str!("../fixtures/provider-events/codex-reconnect/websocket-fallback.jsonl"),
    ] {
        for entry in registry.entries() {
            let mut adapter = entry.install(&metaphor_factory::spaces::Account::default());
            let review = adapter.supports_role(Role::Review);
            let mut stream = Stream::default();
            for line in capture.lines() {
                let mut event: Value = serde_json::from_str(line)?;
                if review && event["item"]["type"] == "agent_message" {
                    event["item"]["text"] = json!(REVIEW);
                    apply(&mut adapter, &mut stream, &event.to_string())?;
                } else {
                    apply(&mut adapter, &mut stream, line)?;
                }
            }
            let completed = stream.finish(true)?;
            if review {
                assert_eq!(
                    serde_json::from_str::<Value>(&completed.output)?,
                    serde_json::from_str::<Value>(REVIEW)?
                );
            } else {
                assert_eq!(completed.output, "fixture answer");
            }
        }
    }
    Ok(())
}

#[test]
fn recorded_disconnects_fail_for_both_roles_with_or_without_a_final_error() -> Result<()> {
    let registry = roles()?;
    for capture in [
        include_str!("../fixtures/provider-events/codex-reconnect/dropped-gave-up.jsonl"),
        include_str!("../fixtures/provider-events/codex-reconnect/server-error-gave-up.jsonl"),
    ] {
        let lines: Vec<_> = capture.lines().collect();
        let (notices, failures) = lines.split_at(lines.len() - 2);
        for entry in registry.entries() {
            // The first terminal event ends the stream. Either Codex error shape can end it.
            for (failure, exit_success) in [
                (Some(failures[0]), false),
                (Some(failures[1]), false),
                (None, false),
                (None, true),
            ] {
                let mut adapter = entry.install(&metaphor_factory::spaces::Account::default());
                let mut stream = Stream::default();
                for line in notices.iter().copied().chain(failure) {
                    apply(&mut adapter, &mut stream, line)?;
                }
                let error = stream.finish(exit_success).expect_err("lost connection");
                assert!(matches!(error, ProviderError::ConnectionLost), "{error}");
                assert_eq!(
                    error.to_string(),
                    "the connection to the model service was lost and the provider could not restore it"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn progress_and_other_events_clear_reconnect_state() -> Result<()> {
    let notice = json!({"type":"error", "message":NOTICE}).to_string();
    let work = r#"{"type":"item.completed","item":{"type":"reasoning"}}"#;
    let final_error = json!({"type":"error", "message":DETAIL}).to_string();
    let mut adapter = Codex::default();

    for exit_success in [true, false] {
        let mut stream = Stream::default();
        for line in [START, notice.as_str(), work] {
            apply(&mut adapter, &mut stream, line)?;
        }
        assert!(matches!(
            (exit_success, stream.finish(exit_success)),
            (true, Err(ProviderError::Incomplete)) | (false, Err(ProviderError::Failed))
        ));
    }

    for intervening in [Some(work), Some(r#"{"type":"unknown"}"#), None] {
        let mut stream = Stream::default();
        for line in [START, notice.as_str()].into_iter().chain(intervening) {
            apply(&mut adapter, &mut stream, line)?;
        }
        let error = if intervening.is_some() {
            final_error.as_str()
        } else {
            r#"{"type":"error","message":"unrecognized provider error"}"#
        };
        let event = adapter.decode(error)?;
        assert_eq!(event, Some(Event::Failed { usage: None }));
        stream.apply(event.unwrap())?;
        assert!(matches!(stream.finish(true), Err(ProviderError::Failed)));
    }
    Ok(())
}

#[test]
fn matching_disconnect_keeps_usage_and_structured_limits_take_precedence() -> Result<()> {
    let notice = json!({"type":"error", "message":NOTICE}).to_string();
    let failure =
        json!({"type":"turn.failed", "error":{"message":DETAIL}, "usage":{"input_tokens":7}});
    for limited in [false, true] {
        let mut adapter = Codex::default();
        let mut stream = Stream::default();
        for line in [START, notice.as_str()] {
            apply(&mut adapter, &mut stream, line)?;
        }
        let mut failure = failure.clone();
        if limited {
            failure["error"]["code"] = json!("rate_limit_exceeded");
        }
        let event = adapter.decode(&failure.to_string())?.unwrap();
        if limited {
            assert!(matches!(event, Event::RateLimited { terminal: true, .. }));
        }
        stream.apply(event)?;
        let Stream::Failed {
            usage: Some(usage),
            disconnected,
        } = stream
        else {
            anyhow::bail!("failed turn lost its usage");
        };
        assert_eq!(usage.input_tokens, Some(7));
        assert_eq!(disconnected, !limited);
    }
    Ok(())
}

fn assert_fails(line: &str) -> Result<()> {
    assert_terminal(line, None)
}

fn assert_terminal(line: &str, minimum: Option<u32>) -> Result<()> {
    let mut adapter = Codex::default();
    let mut stream = Stream::default();
    apply(&mut adapter, &mut stream, START)?;
    let event = adapter.decode(line)?;
    let expected = minimum.map_or(Event::Failed { usage: None }, |at_least| {
        Event::RateLimited {
            usage: None,
            terminal: true,
            at_least,
        }
    });
    assert_eq!(event, Some(expected), "{line}");
    stream.apply(event.unwrap())?;
    assert!(matches!(stream.finish(true), Err(ProviderError::Failed)));
    Ok(())
}

#[test]
fn limits_and_sign_in_errors_fail_at_the_first_notice() -> Result<()> {
    for (capture, minimum) in [
        (
            include_str!("../fixtures/provider-events/codex-reconnect/rate-limit-hidden.jsonl"),
            Some(2),
        ),
        (
            include_str!("../fixtures/provider-events/codex-reconnect/sign-in-hidden.jsonl"),
            None,
        ),
    ] {
        assert_terminal(capture.lines().nth(2).unwrap(), minimum)?;
    }
    for (detail, minimum) in [
        (
            "rate limit exceeded: Rate limit reached for fixture-model.",
            Some(0),
        ),
        ("unexpected status 401 Unauthorized: fixture", None),
        ("unexpected status 403 Forbidden: fixture", None),
        (
            "Quota exceeded. Check your plan and billing details.",
            Some(300),
        ),
        ("USAGE LIMIT reached", None),
        ("Too Many Requests", None),
        ("Authentication failed", None),
        ("Sign-in required", None),
    ] {
        let notice = format!("Reconnecting... 2/5 ({detail})");
        assert_terminal(
            &json!({"type":"error","message":notice}).to_string(),
            minimum,
        )?;
        for message in [
            format!("Reconnecting... 2/5 (stream disconnected before completion: {detail})"),
            format!("Reconnecting... 2/5 (unexpected status 503 Service Unavailable: {detail})"),
            format!("Reconnecting... waiting for network (Connection failed: {detail})"),
        ] {
            assert_fails(&json!({"type":"error", "message":message}).to_string())?;
        }
    }
    for (message, minimum) in [
        (
            "exceeded retry limit, last status: 429 Too Many Requests. fixture",
            Some(0),
        ),
        (
            "Quota exceeded. Check your plan and billing details.",
            Some(300),
        ),
        (
            "Selected model is at capacity. Please try a different model.",
            None,
        ),
    ] {
        assert_terminal(
            &json!({"type":"error", "message":message}).to_string(),
            minimum,
        )?;
    }
    Ok(())
}

#[test]
fn only_the_recorded_notice_shape_can_be_waiting() -> Result<()> {
    for message in [
        format!("Connecting... 2/5 ({DETAIL})"),
        format!("Reconnecting... 0/5 ({DETAIL})"),
        format!("Reconnecting... 6/5 ({DETAIL})"),
        format!("Reconnecting... +2/5 ({DETAIL})"),
        format!("Reconnecting... 2/5 ({DETAIL}"),
        format!("{NOTICE} extra"),
        "Reconnecting... 2/5 (unexpected status 5030 fixture)".to_owned(),
        "Reconnecting... 2/5 (unexpected status 404 Not Found: fixture, url: https://example.invalid)"
            .to_owned(),
    ] {
        assert_fails(&json!({"type":"error", "message":message}).to_string())?;
    }
    for event in [
        json!({"type":"error", "message":NOTICE, "extra":true}),
        json!({"type":"turn.failed", "error":{"message":NOTICE}}),
    ] {
        assert_fails(&event.to_string())?;
    }
    let mut adapter = Codex::default();
    let event = json!({"type":"error", "message":NOTICE, "code":"rate_limit_exceeded"});
    assert_eq!(
        adapter.decode(&event.to_string())?,
        Some(Event::RateLimited {
            usage: None,
            terminal: true,
            at_least: 0,
        })
    );
    Ok(())
}

#[test]
fn reconnects_require_a_started_stream_and_are_not_generic_events() -> Result<()> {
    let notice = json!({"type":"error", "message":NOTICE}).to_string();
    let event = Codex::default().decode(&notice)?.unwrap();
    assert_eq!(event, Event::Reconnecting);
    assert!(matches!(
        Stream::default().apply(event),
        Err(ProviderError::EventOrder)
    ));
    for name in ["reconnecting", "disconnected"] {
        assert!(serde_json::from_value::<Event>(json!({"event":name})).is_err());
    }
    Ok(())
}
