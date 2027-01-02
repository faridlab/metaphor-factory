use anyhow::Result;
use metaphor_factory::{
    outage::Outage,
    provider::{Activity, Adapter, Event},
    registry::Registry,
};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )?)
}

fn assert_limit(
    adapter: &mut impl Adapter,
    line: &str,
    minimum: u32,
    delay: Option<i64>,
) -> Result<()> {
    let before = now()?;
    assert_eq!(
        adapter.decode(line)?,
        Some(Event::RateLimited {
            terminal: true,
            usage: None,
            at_least: minimum
        }),
        "{line}"
    );
    let Some(Outage::RateLimited { resets_at }) = adapter.outage() else {
        anyhow::bail!("missing limit for {line}");
    };
    if let Some(seconds) = delay {
        assert!(
            (before + seconds..=now()? + seconds).contains(&resets_at.unwrap()),
            "{line}"
        );
    } else {
        assert_eq!(resets_at, None, "{line}");
    }
    Ok(())
}

#[test]
fn captured_limits_end_both_roles_at_the_first_error() -> Result<()> {
    let registry: Registry = serde_json::from_value(json!([
        {"id":"writer","adapter":"codex","roles":["implement"]},
        {"id":"reader","adapter":"codex","roles":["review"]}
    ]))?;
    for (name, minimum, delay) in [
        ("codex-limit/plan-clock", 300, None),
        ("codex-limit/plan-date", 300, None),
        ("codex-limit/plan-later", 300, None),
        ("codex-limit/plan-model", 300, None),
        ("codex-limit/quota", 300, None),
        ("codex-limit/workspace-member-cap", 300, None),
        ("codex-limit/workspace-member-credits", 300, None),
        ("codex-limit/workspace-owner-cap", 300, None),
        ("codex-limit/workspace-owner-credits", 300, None),
        ("codex-limit/delay-waiting", 300, Some(400)),
        ("codex-limit/retry-after-waiting", 0, None),
        ("codex-limit/retry-after-gave-up", 0, None),
        ("unavailable/codex-429", 0, None),
        ("unavailable/codex-usage-limit", 300, None),
        ("codex-reconnect/rate-limit-hidden", 2, Some(2)),
    ] {
        let capture =
            std::fs::read_to_string(format!("tests/fixtures/provider-events/{name}.jsonl"))?;
        for entry in registry.entries() {
            let mut adapter = entry.install(&metaphor_factory::spaces::Account::default());
            let mut lines = capture.lines();
            assert!(matches!(
                adapter.decode(lines.next().unwrap())?,
                Some(Event::Started { .. })
            ));
            assert!(matches!(
                adapter.decode(lines.next().unwrap())?,
                Some(Event::Activity {
                    kind: Activity::Waiting,
                    ..
                })
            ));
            assert_limit(&mut adapter, lines.next().unwrap(), minimum, delay)?;
            for line in lines {
                assert_limit(&mut adapter, line, minimum, delay)?;
            }
        }
        for line in capture.lines().skip(2) {
            let raw: Value = serde_json::from_str(line)?;
            if let Some(message) = raw["message"].as_str() {
                check_quotes(message)?;
            }
        }
    }
    Ok(())
}

fn check_quotes(message: &str) -> Result<()> {
    let registry = Registry::default();
    let mut adapter =
        registry.default_pair()?[0].install(&metaphor_factory::spaces::Account::default());
    for item in [
        json!({"type":"agent_message","text":message}),
        json!({"type":"error","message":message}),
        json!({"type":"command_execution","aggregated_output":message}),
    ] {
        let event = json!({"type":"item.completed","item":item});
        let decoded = adapter.decode(&event.to_string())?;
        if item["type"] == "command_execution" {
            assert!(matches!(
                decoded,
                Some(Event::Activity {
                    kind: Activity::RunningCommand,
                    ..
                })
            ));
        } else {
            assert_eq!(decoded, Some(Event::Progress));
        }
        assert_eq!(adapter.outage(), None);
    }
    let body = json!({"type":"invalid_request_error","message":message});
    let response = json!({"type":"error","error":body});
    for event in [
        json!({"type":"error","error":body}),
        json!({"type":"turn.failed","message":message}),
        json!({"type":"error","message":format!("prefix {message}")}),
        json!({"type":"error","message":response.to_string()}),
        json!({"type":"error","message":format!("unexpected status 400 Bad Request: {body}")}),
        json!({"type":"error","message":format!("unexpected status 503 Service Unavailable: {body}")}),
    ] {
        assert_eq!(
            adapter.decode(&event.to_string())?,
            Some(Event::Failed { usage: None })
        );
        let expected = if event["message"]
            .as_str()
            .is_some_and(|s| s.starts_with("unexpected status 503 "))
        {
            Outage::Unavailable
        } else {
            Outage::Other
        };
        assert_eq!(adapter.outage(), Some(expected));
    }
    if message.starts_with("You’ve")
        || message.starts_with("Your workspace")
        || message.starts_with("You hit your spend cap")
        || message.starts_with("Quota exceeded.")
    {
        let changed = if message.starts_with("You’ve") {
            message.replace('’', "'")
        } else {
            format!("{message} extra")
        };
        let line = json!({"type":"error","message":changed});
        assert_eq!(
            adapter.decode(&line.to_string())?,
            Some(Event::Failed { usage: None })
        );
        assert_eq!(adapter.outage(), Some(Outage::Other));
    }
    Ok(())
}

#[test]
fn only_final_seconds_give_a_reset() -> Result<()> {
    let registry = Registry::default();
    let mut adapter =
        registry.default_pair()?[0].install(&metaphor_factory::spaces::Account::default());
    for (suffix, minimum, delay) in [
        ("1.5s.", 2, Some(2)),
        ("400s.", 300, Some(400)),
        ("19.000s.", 19, Some(19)),
        ("31622400s.", 300, Some(31_622_400)),
        ("31622400.01s.", 0, None),
        ("4294967295.1s.", 0, None),
        ("20ms.", 0, None),
        ("6m0s.", 0, None),
        ("1 second.", 0, None),
        ("2s", 0, None),
        ("2s. More", 0, None),
        ("123456789012345678901234567890s.", 0, None),
        ("-1s.", 0, None),
        ("+1s.", 0, None),
        ("1.s.", 0, None),
        (".5s.", 0, None),
    ] {
        let message =
            format!("rate limit exceeded: Rate limit reached for M. Please try again in {suffix}");
        let line = json!({"type":"error","message":message});
        assert_limit(&mut adapter, &line.to_string(), minimum, delay)?;
    }
    Ok(())
}

#[test]
fn structured_limits_need_no_message() -> Result<()> {
    let registry = Registry::default();
    let mut adapter =
        registry.default_pair()?[0].install(&metaphor_factory::spaces::Account::default());
    for event in [
        json!({"type":"error","code":"rate_limit_exceeded"}),
        json!({"type":"error","status_code":429}),
        json!({"type":"turn.failed","error":{"code":"rate_limit_exceeded"}}),
        json!({"type":"turn.failed","error":{"status_code":429}}),
        json!({"type":"turn.failed","error":{"status":429}}),
        json!({"type":"error","message":"unexpected status 429 Too Many Requests"}),
    ] {
        assert_limit(&mut adapter, &event.to_string(), 0, None)?;
    }
    Ok(())
}

#[test]
fn text_limit_preserves_reported_usage() -> Result<()> {
    let registry = Registry::default();
    let mut adapter =
        registry.default_pair()?[0].install(&metaphor_factory::spaces::Account::default());
    let line = json!({"type":"turn.failed","usage":{"input_tokens":7},
        "error":{"message":"You’ve hit your usage limit. Try again later."}});
    let Some(Event::RateLimited {
        usage: Some(report),
        terminal: true,
        at_least: 300,
    }) = adapter.decode(&line.to_string())?
    else {
        anyhow::bail!("missing usage on a limited turn");
    };
    assert_eq!(report.input_tokens, Some(7));
    Ok(())
}

#[test]
fn unrelated_failures_stay_failures() -> Result<()> {
    let registry = Registry::default();
    let mut adapter =
        registry.default_pair()?[0].install(&metaphor_factory::spaces::Account::default());
    for message in [
        "To use Codex with your ChatGPT plan, upgrade to Plus: ...",
        "stream disconnected before completion: The usage limit has been reached",
        "You’ve hit your usage limit for Some Model.",
        "Reconnecting... 1/5 (Reconnecting... 1/5 (You’ve hit your usage limit.))",
        "Reconnecting... x/5 (You’ve hit your usage limit.)",
        "Reconnecting... 0/5 (You’ve hit your usage limit.)",
        "Reconnecting... 6/5 (You’ve hit your usage limit.)",
        "Reconnecting... +2/5 (You’ve hit your usage limit.)",
    ] {
        let line = json!({"type":"error","message":message});
        assert_eq!(
            adapter.decode(&line.to_string())?,
            Some(Event::Failed { usage: None })
        );
        assert_eq!(adapter.outage(), Some(Outage::Other));
    }
    Ok(())
}
