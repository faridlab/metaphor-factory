use super::state::{
    Health::{self, Failing, Healthy, Unknown},
    Reading, State, Timing,
};
use super::{explain, redact};
use serde_json::json;
use std::collections::BTreeMap;

const TIMES: Timing = Timing {
    threshold: 3,
    recovery: 2,
    settle: 6,
    cap: 3,
    stale: 5,
};

fn sample(state: &mut State, at: i64, health: Health) {
    let mut reading = Reading::default();
    if health == Failing {
        reading.fail("error_rate", json!({"rate": at, "maximum":0}));
    }
    reading.health = health;
    let _ = state.observe(at, &reading, TIMES);
}

#[test]
fn spike_threshold_and_join_across_restart() -> anyhow::Result<()> {
    let mut state = State::default();
    sample(&mut state, 0, Failing);
    sample(&mut state, 1, Healthy);
    assert!(state.incident.is_none());
    sample(&mut state, 2, Failing);
    sample(&mut state, 4, Failing);
    assert!(state.incident.is_none());
    let mut next: State = serde_json::from_str(&serde_json::to_string(&state)?)?;
    sample(&mut next, 5, Failing);
    let mut reading = Reading::default();
    reading.fail("alert:timeout", json!(true));
    assert!(next.observe(6, &reading, TIMES).is_none());
    let issue = next.incident.unwrap();
    assert_eq!((issue.started_at, issue.opened_at), (2, 5));
    assert_eq!(issue.signals.len(), 2);
    let rate = &issue.signals["error_rate"];
    assert_eq!((rate.first, rate.last, rate.count), (2, 5, 3));
    assert_eq!(rate.peak, Some(5.0));
    Ok(())
}

#[test]
fn half_time_failures_build_up_and_unknown_cannot_heal() {
    let mut state = State::default();
    for at in 0..20 {
        sample(&mut state, at, if at % 4 < 2 { Failing } else { Healthy });
    }
    assert!(state.incident.is_some());
    sample(&mut state, 20, Unknown);
    sample(&mut state, 23, Unknown);
    assert!(state.blind_since.is_some());
    assert!(state.incident.as_ref().unwrap().recovered_at.is_none());
    for at in 24..=35 {
        sample(&mut state, at, Healthy);
    }
    assert_eq!(state.blind_since, None);
    assert!(state.incident.is_none());
}

#[test]
fn recovery_restarts_and_return_keeps_original_incident() {
    let mut state = State::default();
    for (at, health) in [
        (0, Failing),
        (3, Failing),
        (4, Healthy),
        (5, Unknown),
        (6, Healthy),
        (7, Healthy),
    ] {
        sample(&mut state, at, health);
    }
    assert_eq!(state.incident.as_ref().unwrap().recovered_at, None);
    sample(&mut state, 8, Healthy);
    assert_eq!(state.incident.as_ref().unwrap().recovered_at, Some(6));
    sample(&mut state, 9, Failing);
    sample(&mut state, 12, Failing);
    let issue = state.incident.unwrap();
    assert_eq!(
        (issue.opened_at, issue.returns, issue.recovered_at),
        (3, 1, None)
    );
}

#[test]
fn gaps_backwards_clocks_and_unknowns_add_no_failure_time() {
    let mut state = State::default();
    for (at, health) in [
        (0, Failing),
        (2, Failing),
        (1, Failing),
        (3, Unknown),
        (4, Failing),
        (11, Failing),
        (13, Failing),
    ] {
        sample(&mut state, at, health);
        assert!(state.incident.is_none());
    }
    sample(&mut state, 14, Failing);
    assert_eq!(state.incident.as_ref().unwrap().started_at, 11);
    sample(&mut state, 15, Healthy);
    sample(&mut state, 22, Healthy);
    assert_eq!(state.incident.as_ref().unwrap().recovered_at, None);
}

#[test]
fn privacy_keeps_times_and_technical_values() {
    for folder in ["Users", "home", "root"] {
        assert_eq!(
            redact::excerpt(&format!("at /{folder}/demo/log")),
            "at [redacted]"
        );
    }
    for address in [
        "[2001:db8::1]:443",
        "::1",
        "fe80::1%en0",
        "ip:2001:db8::1",
        "peer:ip:2001:db8::1",
        "client_192.0.2.1",
        "2001:db8:0:1:2:3:4:5",
    ] {
        assert_eq!(redact::excerpt(address), "[redacted]", "{address}");
    }
    let trace = "sqlx::pool::acquire core::result::Result::unwrap frame::v2::connect";
    assert_eq!(redact::excerpt(trace), trace);
    let raw="2026-11-01T04:05:06Z timeout 503 user@example.invalid 192.0.2.1 [2001:db8::1]:443
1700000000 retry 1.25 /home/demo/file +1 (555) 010-1234 id1234567 https://example.invalid/?hidden=yes
Authorization: Bearer sample123456";
    let clean = redact::excerpt(raw);
    for needle in [
        "@",
        "192.0",
        "db8",
        "demo/file",
        "555",
        "1234567",
        "hidden",
        "sample",
    ] {
        assert!(!clean.contains(needle), "{clean}");
    }
    for needle in ["2026-11-01T04:05:06Z timeout 503", "1700000000 retry 1.25"] {
        assert!(clean.contains(needle), "{clean}");
    }
}

#[test]
fn strict_estimate_and_quoted_evidence() -> anyhow::Result<()> {
    let raw = "λ".repeat(48);
    let supplied = BTreeMap::from([("logs".into(), raw.clone())]);
    let mut valid = json!({"impact":"API errors","likely_cause":raw,"confidence":"high","unknowns":["scope"],
        "first_step":{"kind":"wake_a_person","text":"call @operator `see` https://example.invalid"},
        "evidence":["logs"]});
    let safe = explain::validate(&valid.to_string(), &supplied)?;
    assert_eq!(safe["likely_cause"], "[quoted evidence removed]");
    assert!(!safe.to_string().contains(['@', '`']) && !safe.to_string().contains("https"));
    for (key, value) in [
        ("impact", json!(" ")),
        ("impact", json!("a".repeat(601))),
        ("impact", json!("Authorization: Bearer abc12345678")),
        ("likely_cause", json!("\n")),
        ("confidence", json!("sure")),
        ("unknowns", json!([])),
        ("unknowns", json!(vec!["?"; 6])),
        ("unknowns", json!([""])),
        ("first_step", json!({"kind":"execute","text":"go"})),
        ("first_step", json!({"kind":"keep_watching","text":""})),
        ("first_step", json!(["keep_watching", "wait"])),
        ("evidence", json!(["other"])),
        ("extra", json!(true)),
    ] {
        let mut bad = valid.clone();
        bad[key] = value;
        assert!(
            explain::validate(&bad.to_string(), &supplied).is_err(),
            "{key}"
        );
    }
    valid["evidence"] = json!([]);
    assert_eq!(
        explain::validate(&valid.to_string(), &BTreeMap::new())?["confidence"],
        "low"
    );
    Ok(())
}

#[test]
fn incident_template_does_not_change_policy_prompts_or_arguments() -> anyhow::Result<()> {
    use crate::prompts;
    use crate::provider::{Adapter, Request, Role};
    use std::path::Path;
    let pinned: prompts::Catalogue = serde_json::from_value(json!({}))?;
    for rewrite in [true, false] {
        let specs = prompts::templates(rewrite);
        assert_eq!(json!(prompts::DEFAULT.identities(specs)), json!([]));
        assert!(
            pinned
                .identities(specs)
                .iter()
                .all(|identity| identity.id != "incident")
        );
        assert!(specs.iter().all(|t| t.id != "incident"));
    }
    let registry = crate::registry::Registry::default();
    for (entry, spec) in registry
        .entries()
        .iter()
        .zip([prompts::IMPLEMENT, prompts::REVIEW])
    {
        let role = entry.assigned_role();
        assert_eq!(
            role,
            if spec.id == "implement" {
                Role::Implement
            } else {
                Role::Review
            }
        );
        let render = |catalogue: &prompts::Catalogue| -> anyhow::Result<_> {
            let mut values = vec![
                ("agent", ""),
                ("access", ""),
                ("revision", "abc"),
                ("scope", "src"),
                ("task", "check"),
            ];
            if spec.id == "implement" {
                values.push(("write_scope", ""));
            }
            let prompt = catalogue.render(spec, &values)?;
            let request = Request {
                role,
                checkout: Path::new("."),
                prompt: &prompt,
            };
            let call = entry
                .install(&crate::spaces::Account::default())
                .prepare_probed(&request, None, false)?;
            let args = call
                .command
                .get_args()
                .map(std::ffi::OsStr::to_owned)
                .collect::<Vec<_>>();
            Ok((prompt, args, call.stdin))
        };
        assert_eq!(render(&prompts::DEFAULT)?, render(&pinned)?);
    }
    Ok(())
}

#[test]
fn restarts_before_first_round_keep_one_stopped_alarm_and_gap() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let monitor = super::Monitor {
        settings: serde_json::from_value(json!({"interval_seconds":1,"probe_seconds":2,
            "targets":{"sample":{"tracker":"fixture","for_seconds":2,"recover_seconds":1,"settle_seconds":2}}}))?,
        deployments: serde_json::from_value(
            json!({"sample":{"kind":"production","repository":"demo",
            "orcargo":"/bin/false","settings":"stack.yaml","environment":"demo","services":["api"],
            "checks":{"api":["/bin/true"]},"practice_days":1,"seconds":30,"way_back":"propose"}}),
        )?,
        approval: None,
        providers: crate::registry::Registry::default(),
        watchdog: crate::safety::Watchdog::default(),
        limits: BTreeMap::new(),
        limit_checks: crate::limits::wait::Checks::default(),
        retention_days: 30,
        database: dir.path().join("factory.sqlite3"),
    };
    let store = super::Store::open_for_write(&monitor.database)?;
    let channel =
        serde_json::from_value(json!({"channel":{"type":"command","program":"/bin/cat"}}))?;
    monitor.start(&store)?;
    let db = &store.connection;
    db.execute("UPDATE watcher SET beat=42", [])?;
    for _ in 0..2 {
        monitor.start(&store)?;
        store.notify(&channel)?;
        assert_eq!(store.notices()?.len(), 1);
        let fact: String = db.query_row(
            "SELECT fact FROM notices WHERE closed_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(fact, "watch_stopped:42");
    }
    monitor.save(
        &store,
        &BTreeMap::from([("sample", Reading::default())]),
        super::now(),
    )?;
    store.notify(&channel)?;
    let status = store.watch_status()?;
    assert_eq!(status["gaps"].as_array().unwrap().len(), 1);
    assert_eq!(status["gaps"][0]["started"], 42);
    assert!(
        db.query_row("SELECT closed_at IS NOT NULL FROM notices", [], |r| r
            .get::<_, bool>(0))?
    );
    db.execute(
        "INSERT INTO incidents(target,production,tracker,details,deployment,marker)
        VALUES('sample',1,'fixture','{\"recovered_at\":7}','{}','marker')",
        [],
    )?;
    store.switch_off("service retired")?;
    assert_eq!(store.watch_status()?["state"], "off");
    assert_eq!(store.watch_status()?["incidents"], json!([]));
    let item = store.watch_show(1, false)?;
    assert!(item["closed_at"].is_number() && item["recovered_at"].is_null());
    let entry: (String, String) = db.query_row(
        "SELECT actor,action FROM history_entries ORDER BY seq DESC LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(entry, ("operator".into(), "watch-off".into()));
    db.execute("UPDATE watcher SET beat=42", [])?;
    store.notify(&channel)?;
    assert!(
        store
            .notices()?
            .iter()
            .all(|n| { serde_json::to_value(n).is_ok_and(|n| n["closed_at"].is_number()) })
    );
    assert!(store.switch_off("again").is_err());
    Ok(())
}

#[test]
fn only_health_can_finish_settling() {
    for interruption in [Failing, Unknown] {
        let mut state = State::default();
        for (at, health) in [
            (0, Failing),
            (3, Failing),
            (4, Healthy),
            (6, Healthy),
            (9, Healthy),
            (11, Healthy),
        ] {
            sample(&mut state, at, health);
        }
        sample(&mut state, 12, interruption);
        assert_eq!(state.incident.as_ref().unwrap().recovered_at, Some(4));
        if interruption == Unknown {
            sample(&mut state, 15, Unknown);
            assert_eq!(state.incident.as_ref().unwrap().recovered_at, Some(4));
            sample(&mut state, 16, Failing);
            sample(&mut state, 19, Failing);
        } else {
            sample(&mut state, 15, Failing);
        }
        let issue = state.incident.unwrap();
        assert_eq!(
            (issue.opened_at, issue.returns, issue.recovered_at),
            (3, 1, None)
        );
    }
}

#[test]
fn estimate_lines_keep_model_markup_literal() -> anyhow::Result<()> {
    let reply = json!({"impact":"**Errors** [link](target)", "likely_cause":"a\u{2028}b",
        "confidence":"low", "unknowns":["scope", "duration"],
        "first_step":{"kind":"keep_watching","text":"Check again"},"evidence":[]});
    let text = explain::comment(&reply)?;
    assert!(text.contains(r"Impact  \*\*Errors\*\* \[link\](target)"));
    assert!(text.contains("Likely cause  a b"));
    assert!(text.contains("Unknown  scope\nUnknown  duration"));
    assert!(text.starts_with(explain::WARNING));
    Ok(())
}

#[test]
fn only_open_failing_readings_count_checks() -> anyhow::Result<()> {
    let mut state = State::default();
    let mut reading = Reading::default();
    reading
        .passed
        .extend(["check:api".to_owned(), "network".to_owned()]);
    assert_eq!(
        json!(reading),
        json!({"health":"healthy","failures":{},"unknown":[]})
    );
    reading.missing("check:cache");
    reading.missing("alerts");
    reading.fail("error_rate", json!(true));
    for at in [0, 3, 4] {
        assert!(state.observe(at, &reading, TIMES).is_none());
    }
    for (at, health) in [(5, Healthy), (6, Unknown)] {
        reading.health = health;
        assert!(state.observe(at, &reading, TIMES).is_none());
    }
    let mut saved = json!(state);
    let checks = &saved["incident"]["checks"];
    assert_eq!(
        checks["check:api"],
        json!({"first":3,"last":4,"passed":2,"unknown":0})
    );
    assert_eq!(checks["network"], checks["check:api"]);
    assert_eq!(
        checks["check:cache"],
        json!({"first":3,"last":null,"passed":0,"unknown":2})
    );
    assert!(checks.get("alerts").is_none());
    saved["incident"].as_object_mut().unwrap().remove("checks");
    let mut old: State = serde_json::from_value(saved.clone())?;
    assert_eq!(json!(old), saved);
    sample(&mut old, 7, Failing);
    assert_eq!(json!(old)["incident"]["checks"], json!({}));
    Ok(())
}

#[test]
fn claims_use_the_same_filter_and_do_not_change_the_comment() -> anyhow::Result<()> {
    let quote = "λ".repeat(48);
    let sources = BTreeMap::from([("logs".into(), quote.clone())]);
    let mut reply = json!({"impact":"Errors","likely_cause":"Timeout","confidence":"low",
        "unknowns":["scope"],"first_step":{"kind":"keep_watching","text":"Check again"},"evidence":[]});
    let original = reply.to_string();
    assert_eq!(
        explain::validate(&original, &sources)?.to_string(),
        original
    );
    let comment = explain::comment(&reply)?;
    let claim =
        json!({"cause":"Timeout","supports":[quote],"contradicts":["see https://example.invalid"]});
    reply["causes"] = json!([claim]);
    let safe = explain::validate(&reply.to_string(), &sources)?;
    assert_eq!(
        safe["causes"][0]["supports"][0],
        "[quoted evidence removed]"
    );
    assert!(!safe.to_string().contains("https"));
    assert_eq!(explain::comment(&safe)?, comment);
    for (key, value) in [
        ("confirmed", json!(true)),
        ("cause", json!("")),
        ("cause", json!("a".repeat(301))),
        ("supports", json!(vec!["ok"; 5])),
        ("contradicts", json!(vec!["ok"; 5])),
        ("contradicts", json!(["λ".repeat(151)])),
        ("supports", json!(["bad\nline"])),
        ("cause", json!("Authorization: Bearer abc12345678")),
    ] {
        let mut bad = reply.clone();
        bad["causes"][0][key] = value;
        assert!(
            explain::validate(&bad.to_string(), &sources).is_err(),
            "{key}"
        );
    }
    for bad in [json!([]), json!(vec![claim; 6]), json!(null)] {
        reply["causes"] = bad;
        assert!(explain::validate(&reply.to_string(), &sources).is_err());
    }
    Ok(())
}
