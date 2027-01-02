#![cfg(unix)]

use anyhow::Result;
use metaphor_factory::{outage::Outage, provider::Adapter, registry::Registry, workflow::Policy};
use serde_json::{Value, json};

#[test]
fn codex_reconnects_follow_the_stream_until_success_or_failure() -> Result<()> {
    use Outage::{RateLimited, SignedOut, Unavailable};
    use metaphor_factory::provider::Event;

    let registry = Registry::default();
    let writer = registry.default_pair()?[0];
    for (name, expected) in [
        ("dropped-gave-up", Some(Unavailable)),
        ("server-error-gave-up", Some(Unavailable)),
        ("dropped-recovered", None),
        ("server-error-recovered", None),
        ("high-demand-recovered", None),
        ("network-wait-recovered", None),
        ("websocket-fallback", None),
        ("sign-in-hidden", Some(SignedOut)),
        ("rate-limit-hidden", None),
    ] {
        let mut adapter = writer.install(&metaphor_factory::spaces::Account::default());
        let path = format!("tests/fixtures/provider-events/codex-reconnect/{name}.jsonl");
        for line in std::fs::read_to_string(path)?.lines() {
            match adapter.decode(line)? {
                Some(Event::Reconnecting) => assert_eq!(adapter.outage(), Some(Unavailable)),
                Some(Event::Progress | Event::Activity { .. }) => {
                    assert_eq!(adapter.outage(), None);
                }
                Some(
                    Event::Failed { .. }
                    | Event::Disconnected { .. }
                    | Event::RateLimited { terminal: true, .. },
                ) => break,
                _ => {}
            }
        }
        if name == "rate-limit-hidden" {
            assert!(matches!(
                adapter.outage(),
                Some(RateLimited { resets_at: Some(_) })
            ));
        } else {
            assert_eq!(adapter.outage(), expected, "{name}");
        }
    }
    Ok(())
}

#[test]
fn the_event_after_a_reconnect_notice_decides_the_outcome() -> Result<()> {
    let registry = Registry::default();
    let mut adapter =
        registry.default_pair()?[0].install(&metaphor_factory::spaces::Account::default());
    let detail = "unexpected status 404 Not Found, url: ws://example.invalid/socket";
    let notice = json!({"type":"error","message":format!("Reconnecting... 1/5 ({detail})")});
    for (event, expected) in [
        (json!({"type":"turn.started"}), None),
        (
            json!({"type":"error","message":"refused"}),
            Some(Outage::Other),
        ),
        (
            json!({"type":"error","message":detail}),
            Some(Outage::Unavailable),
        ),
    ] {
        let _files = adapter.begin_call()?;
        adapter.decode(&notice.to_string())?;
        assert_eq!(adapter.outage(), Some(Outage::Unavailable));
        adapter.decode(&event.to_string())?;
        assert_eq!(adapter.outage(), expected);
    }
    Ok(())
}

#[test]
fn only_terminal_failures_identify_a_service_outage() -> Result<()> {
    use Outage::{Other, RateLimited, SignedOut, Unavailable};
    let registry = Registry::default();
    let [writer, reader] = registry.default_pair()?;
    for file in std::fs::read_dir("tests/fixtures/provider-events/unavailable")? {
        let path = file?.path();
        let (name, status) = path
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .split_once('-')
            .unwrap();
        let expected = match status {
            "401" | "signed-out" => SignedOut,
            "429" | "usage-limit" => RateLimited { resets_at: None },
            "503" | "529" | "connection-refused" => Unavailable,
            "400" | "403" => Other,
            _ => panic!("unexpected fixture {status}"),
        };
        let entry = if name == "codex" { writer } else { reader };
        let mut terminal = 0;
        for line in std::fs::read_to_string(&path)?.lines() {
            let mut adapter = entry.install(&metaphor_factory::spaces::Account::default());
            let event: Value = serde_json::from_str(line)?;
            adapter.decode(line)?;
            let failed = matches!(
                event["type"].as_str(),
                Some("error" | "turn.failed" | "result")
            );
            assert_eq!(adapter.outage(), failed.then_some(expected), "{line}");
            terminal += u32::from(failed);
            let _files = adapter.begin_call()?;
            assert_eq!(adapter.outage(), None);
        }
        assert!(terminal > 0);
    }
    Ok(())
}

#[test]
fn messages_and_tool_results_cannot_trigger_a_switch() -> Result<()> {
    let registry = Registry::default();
    let [writer, reader] = registry.default_pair()?;
    let text = "unexpected status 503 Service Unavailable";
    for event in [
        json!({"type":"item.completed","item":{"type":"agent_message","text":text}}),
        json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}}),
        json!({"type":"user","message":{"content":[{"type":"tool_result","content":text}]}}),
    ] {
        for entry in [writer, reader] {
            let mut adapter = entry.install(&metaphor_factory::spaces::Account::default());
            adapter.decode(&event.to_string())?;
            assert_eq!(adapter.outage(), None);
        }
    }
    for message in [
        "unknown",
        "stream disconnected before completion: unexpected status 503 failure",
        "prefix unexpected status 401 Unauthorized",
        "Reconnecting... x/5 (unexpected status 503 failure)",
        "Reconnecting... 2/5 (Reconnecting... 1/5 (unexpected status 503 failure))",
    ] {
        let mut adapter = writer.install(&metaphor_factory::spaces::Account::default());
        adapter.decode(&json!({"type":"error","message":message}).to_string())?;
        assert_eq!(adapter.outage(), Some(Outage::Other));
    }
    let mut adapter = reader.install(&metaphor_factory::spaces::Account::default());
    adapter.decode(r#"{"type":"result","is_error":true,"result":"I refuse"}"#)?;
    assert_eq!(adapter.outage(), Some(Outage::Other));
    Ok(())
}

fn selection(id: &str) -> Value {
    json!({"provider":id,"model":"example","accepted_tool_version":"1"})
}

#[test]
fn validates_the_whole_list_and_rollback() -> Result<()> {
    let mut doc = json!({"version":1,"timeout_seconds":10,"attempts":1,"write_paths":["src/"],
        "gates":[{"name":"test","operation":{"kind":"native","program":"true","args":[]}}],
        "providers":{"current":{"implement":selection("codex"),"review":selection("claude")},
        "previous":{"implement":selection("backup"),"review":selection("claude")}}});
    for invalid in [
        json!({}),
        json!({"implement":[],"review":[]}),
        json!({"implement":[selection("codex")]}),
        json!({"review":[selection("a"),selection("a")]}),
        json!({"review":[selection("a"),selection("b"),selection("c"),selection("d"),selection("e")]}),
        json!({"implement":[selection("backup")],"rate_limit_wait_seconds":604_801}),
    ] {
        doc["providers"]["fallback"] = invalid;
        assert!(Policy::decode(&serde_json::to_vec(&doc)?).is_err());
    }
    doc["providers"]["fallback"] = json!({"implement":[selection("backup")]});
    let bytes = serde_json::to_vec(&doc)?;
    let mut policy = Policy::decode(&bytes)?;
    assert!(policy.resolve_providers(&Registry::default()).is_err());
    assert!(Policy::rollback_providers(&bytes).is_err());
    Ok(())
}

#[test]
fn fallback_requires_plain_roles_and_cannot_be_nested_in_routing() -> Result<()> {
    let current = json!({"implement":selection("codex"),"review":selection("claude")});
    let mut doc = json!({"version":1,"timeout_seconds":10,"attempts":1,"write_paths":["src/"],
        "gates":[{"name":"test","operation":{"kind":"native","program":"true","args":[]}}],
        "providers":{"current":current,"fallback":{"implement":[selection("backup")]}}});
    for feature in [
        json!({"review":{"mode":"context"}}),
        json!({"planning":{}}),
        json!({"agents":{"implement":"example"}}),
        json!({"extensions":{"skills":["example"]}}),
        json!({"parallel":{"max":2,"reviewers":["logic","tests"]}}),
    ] {
        let mut extra = doc.clone();
        for (key, value) in feature.as_object().unwrap() {
            extra[key].clone_from(value);
        }
        let mut policy = Policy::decode(&serde_json::to_vec(&extra)?)?;
        assert!(matches!(
            policy.resolve_providers(&Registry::default()),
            Err(metaphor_factory::workflow::WorkflowError::FallbackProfile(
                _
            ))
        ));
    }
    let providers = doc.as_object_mut().unwrap().remove("providers").unwrap();
    doc["routing"] = json!({"task_size":"small"});
    for tier in ["economy", "balanced", "quality"] {
        doc["routing"][tier] =
            json!({"agents":{"implement":"writer","review":"reader"},"providers":providers});
    }
    assert!(
        Policy::decode(&serde_json::to_vec(&doc)?)
            .is_err_and(|e| e.to_string().contains("providers.fallback"))
    );
    Ok(())
}

#[test]
fn only_the_last_rejected_reset_in_this_call_counts() -> Result<()> {
    let registry = Registry::default();
    let mut reader =
        registry.default_pair()?[1].install(&metaphor_factory::spaces::Account::default());
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
    )?;
    for (value, expected) in [
        (json!(now + 600), Some(now + 600)),
        (json!(now - 1), None),
        (json!(now + 367 * 86_400), None),
        (json!("tomorrow"), None),
    ] {
        let _files = reader.begin_call()?;
        for reset in [json!(now + 120), value] {
            reader.decode(&json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":reset}}).to_string())?;
        }
        reader.decode(r#"{"type":"result","is_error":true,"api_error_status":429}"#)?;
        assert_eq!(
            reader.outage(),
            Some(Outage::RateLimited {
                resets_at: expected
            })
        );
    }
    let _files = reader.begin_call()?;
    reader.decode(r#"{"type":"result","is_error":true,"api_error_status":429}"#)?;
    assert_eq!(
        reader.outage(),
        Some(Outage::RateLimited { resets_at: None })
    );
    let _files = reader.begin_call()?;
    reader.decode(&json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":now+600}}).to_string())?;
    reader.decode(r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"done","findings":[]}}"#)?;
    assert_eq!(reader.outage(), None);
    reader.decode(r#"{"type":"result","is_error":true,"api_error_status":429}"#)?;
    assert_eq!(
        reader.outage(),
        Some(Outage::RateLimited { resets_at: None })
    );
    Ok(())
}

#[test]
fn plan_lists_only_approved_substitutes_in_order() -> Result<()> {
    let mut doc = json!({"version":1,"timeout_seconds":120,"attempts":1,"write_paths":["src/"],
        "gates":[{"name":"test","operation":{"kind":"native","program":"true","args":[]}}],
        "providers":{"current":{"implement":selection("codex"),"review":selection("claude")}}});
    let plan = |value: &Value| -> Result<Value> {
        Ok(serde_json::to_value(
            Policy::decode(&serde_json::to_vec(value)?)?.plan(),
        )?)
    };
    let normal = plan(&doc)?;
    assert!(normal.get("substitutes").is_none());
    let choices = json!([selection("second"),{"provider":"third","effort":"high","accepted_tool_version":"2"}]);
    doc["providers"]["fallback"] = json!({"implement":choices,"rate_limit_wait_seconds":45});
    let mut enabled = plan(&doc)?;
    let section = enabled
        .as_object_mut()
        .unwrap()
        .remove("substitutes")
        .unwrap();
    assert_eq!(
        section,
        json!({
            "implement":choices,"rate_limit_wait_seconds":45,
            "reasons":["not_installed","signed_out","unavailable","rate_limited","review_independence"],
            "order":"Factory moves only forward through each list."
        })
    );
    enabled["policy"].clone_from(&normal["policy"]);
    assert_eq!(enabled, normal);
    doc["providers"]["fallback"] = json!({"review":[selection("reader")]});
    let review = plan(&doc)?;
    assert_eq!(
        review["substitutes"]["review"],
        json!([selection("reader")])
    );
    assert!(review["substitutes"].get("implement").is_none());
    assert_eq!(review["substitutes"]["rate_limit_wait_seconds"], 300);
    Ok(())
}
