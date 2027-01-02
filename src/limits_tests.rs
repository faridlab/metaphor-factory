use super::*;
use crate::provider::{Adapter, Event};
use crate::run::TaskRef;
use crate::{claude::Claude, codex::Codex};

#[test]
fn unrecognized_limit_wording_does_not_pause_a_provider() -> anyhow::Result<()> {
    let mut claude = Claude::default();
    assert!(matches!(
        claude.decode(include_str!(
            "../tests/fixtures/provider-events/rate-limited.jsonl"
        ))?,
        Some(Event::RateLimited { at_least: 0, .. })
    ));
    assert_eq!(claude.decode(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","overageStatus":"rejected"}}"#)?,None);
    assert!(matches!(
        claude.decode(r#"{"type":"result","is_error":true,"result":"rate limit 429"}"#)?,
        Some(Event::Failed { .. })
    ));
    let mut codex = Codex::default();
    assert!(matches!(
        codex.decode(r#"{"type":"turn.failed","error":{"message":"429 rate_limit_exceeded"}}"#)?,
        Some(Event::Failed { .. })
    ));
    assert!(matches!(
        codex.decode(r#"{"type":"turn.failed","error":{"code":"rate_limit_exceeded"}}"#)?,
        Some(Event::RateLimited { at_least: 0, .. })
    ));
    Ok(())
}

#[test]
fn pauses_survive_reopen_grow_and_expire() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let mut now = 100;
    for wait in [5, 10, 20, 40, 80, 160, 300, 300] {
        let db = Store::open_for_write(&path)?;
        backoff(&db.connection, "claude", now, 0)?;
        let other = Store::open_for_write(&path)?;
        assert!(other.check_pause("claude", now + wait - 1).is_err());
        other.check_pause("codex", now)?;
        now += wait;
        other.check_pause("claude", now)?;
    }
    Ok(())
}

#[test]
fn history_counts_running_and_failed_calls_and_clips_time_at_local_midnight() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let db = Store::open_for_write(&dir.path().join("state"))?;
    let id = db
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    db.connection.execute_batch("
        INSERT INTO runs(tracker,issue,status) VALUES ('fixture',1,'registered'),('other',1,'registered');
        INSERT INTO attempts(run_id,status,started_at,finished_at) VALUES
        (1,'failed',datetime('2026-12-30 23:59:55','utc'),datetime('2026-12-31 00:00:01','utc')),
        (2,'completed',datetime('2026-12-31 00:00:02','utc'),datetime('2026-12-31 00:00:04','utc')),
        (3,'running',datetime('2026-12-31 00:00:05','utc'),NULL);
        INSERT INTO attempt_usage(attempt_id,project,source,input_tokens,output_tokens,cached_input_tokens,reasoning_tokens,cost_usd,cost_source)
        VALUES(1,'aa','reported',7,3,4,2,0.125,'estimated'),(2,'bb','reported',2,2,NULL,NULL,0.25,'estimated'),(3,'aa',NULL,NULL,NULL,NULL,NULL,NULL,NULL);
    ")?;
    let now =
        db.connection
            .query_row("SELECT unixepoch('2026-12-31 00:00:10','utc')", [], |row| {
                row.get(0)
            })?;
    let limits: Limits = serde_json::from_str(
        r#"{"run":{"tokens":10},"issue":{"cost_usd":0.375},"project":{"attempts":2},"day":{"wall_seconds":8}}"#,
    )?;
    let usage = totals(&db.connection, id, "aa", now, &limits, None, None)?;
    for (scope, metric, used) in [
        (Scope::Run, "tokens", "10"),
        (Scope::Issue, "cost_usd", "0.375"),
        (Scope::Project, "attempts", "2"),
        (Scope::Day, "wall_seconds", "8"),
    ] {
        let only = Limits::from([(scope, limits[&scope])]);
        let reason = decide(&only, &usage, now, None).unwrap_err();
        assert_eq!(reason.scope, scope);
        assert_eq!(reason.metric, metric);
        assert_eq!(reason.used, used);
        assert_eq!(reason.limit, used);
    }
    let fallback: Limits =
        serde_json::from_str(r#"{"project":{"cost_usd":1.0,"tokens":100,"attempts":3}}"#)?;
    assert!(decide(&fallback, &usage, now, None)?.contains("incomplete"));
    Ok(())
}

#[test]
fn recovery_and_missing_end_times_cannot_exceed_the_reserved_timeout() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO attempts(run_id,status,started_at) VALUES (1,'running',datetime('2026-12-31 08:00:00','utc'));
         INSERT INTO attempt_usage(attempt_id,project) VALUES(1,'aa');
         INSERT INTO attempt_timeouts(attempt_id,timeout_seconds) VALUES(1,90);",
    )?;
    let limits: Limits = serde_json::from_str(
        r#"{"run":{"wall_seconds":90},"issue":{"wall_seconds":90},"project":{"wall_seconds":90},"day":{"wall_seconds":90}}"#,
    )?;
    let start: i64 = db.query_row("SELECT unixepoch(started_at) FROM attempts", [], |row| {
        row.get(0)
    })?;
    let later = start + 10 * 3600;
    for (status, end, expected) in [
        ("running", None, 90),
        ("interrupted", Some(later), 90),
        ("recovered", Some(later), 90),
        ("completed", Some(start + 17), 17),
    ] {
        db.execute(
            "UPDATE attempts SET status=?1, finished_at=datetime(?2,'unixepoch')",
            (status, end),
        )?;
        let usage = totals(db, id, "aa", later, &limits, None, None)?;
        for (scope, total) in &usage {
            assert_eq!(total.wall_seconds(later), expected, "{status} in {scope}");
        }
    }

    // A crash before midnight cannot charge the next day for downtime.
    let next_day = later + 8 * 3600;
    for (status, end) in [("running", None), ("interrupted", Some(next_day))] {
        db.execute(
            "UPDATE attempts SET status=?1, finished_at=datetime(?2,'unixepoch')",
            (status, end),
        )?;
        let usage = totals(db, id, "aa", next_day, &limits, None, None)?;
        assert_eq!(usage[&Scope::Day].wall_seconds(next_day), 0);
    }
    Ok(())
}

#[test]
fn local_days_follow_daylight_saving_and_split_midnight_calls() -> anyhow::Result<()> {
    // Changing the process timezone would affect unrelated tests running in parallel.
    const ZONE: &str = "America/New_York";
    if std::env::var("TZ").as_deref() != Ok(ZONE) {
        let child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "limits::tests::local_days_follow_daylight_saving_and_split_midnight_calls",
            ])
            .env("TZ", ZONE)
            .status()?;
        anyhow::ensure!(child.success(), "New York local-day fixture failed");
        return Ok(());
    }
    let limits: Limits = serde_json::from_str(r#"{"day":{"wall_seconds":60}}"#)?;
    // UTC instants for New York midnight on the spring and autumn clock changes.
    for (midnight, hours) in [("2026-03-08 05:00:00", 23), ("2026-11-01 04:00:00", 25)] {
        let dir = tempfile::tempdir()?;
        let store = Store::open_for_write(&dir.path().join("state"))?;
        let id = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        let db = &store.connection;
        let start: i64 = db.query_row("SELECT unixepoch(?1)", [midnight], |row| row.get(0))?;
        let tomorrow = start + hours * 3600;
        assert_eq!(wait::day(db, start)?, (start, tomorrow));
        db.execute(
            "INSERT INTO attempts(run_id,status,started_at)
             VALUES (1,'running',datetime(?1-5,'unixepoch'))",
            [start],
        )?;
        let before = totals(db, id, "aa", start - 1, &limits, None, None)?;
        assert_eq!(before[&Scope::Day].attempts, 1);
        assert_eq!(before[&Scope::Day].wall_seconds(start - 1), 4);
        db.execute(
            "UPDATE attempts SET status='completed',finished_at=datetime(?1+7,'unixepoch')",
            [start],
        )?;
        db.execute(
            "INSERT INTO attempts(run_id,status,started_at,finished_at)
             VALUES (1,'completed',datetime(?1+10,'unixepoch'),datetime(?1+30,'unixepoch'))",
            [start],
        )?;
        db.execute_batch(
            "INSERT INTO attempt_usage(attempt_id,project,source,input_tokens,output_tokens,cost_usd,cost_source)
             VALUES(1,'aa','reported',7,3,0.25,'estimated'),(2,'aa','reported',1,2,0.125,'estimated');",
        )?;
        // At the end of the short or long day, only seven seconds of the
        // previous day's call count. Its attempt and report stay on its start day.
        let usage = totals(db, id, "aa", tomorrow - 1, &limits, None, None)?;
        let day = &usage[&Scope::Day];
        assert_eq!(day.wall_seconds(tomorrow - 1), 27);
        assert_eq!((day.attempts, day.tokens), (1, 3));
        assert_eq!(day.cost.to_string(), "0.125");
        let next = totals(db, id, "aa", tomorrow, &limits, None, None)?;
        assert_eq!(next[&Scope::Day].wall_seconds(tomorrow), 0);
        assert_eq!(next[&Scope::Day].attempts, 0);
    }
    Ok(())
}

#[test]
fn releasing_a_queue_hold_preserves_the_request_and_rechecks_the_budget() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?
        .with_limits(serde_json::from_str(r#"{"day":{"attempts":0}}"#)?);
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.enqueue_run(id, "fixture-issue", "{}")?;
    store.dispatch_queued(id)?;
    assert!(matches!(
        store.admission(id, "aa", &Codex::default()),
        Err(StoreError::Limit(_))
    ));
    assert!(store.queued_requests()?.is_empty());
    assert_eq!(store.queue_decisions()?[0].reason, "limit");
    assert!(
        store
            .audit(id)?
            .stop
            .unwrap()
            .next_step
            .contains("run raise-limit 1 --scope day --metric attempts --value 1")
    );
    store.release_limit(id)?;
    assert_eq!(store.queued_requests()?[0].request, "{}");
    assert!(store.queue_decisions()?.is_empty());
    store.dispatch_queued(id)?;
    assert!(matches!(
        store.admission(id, "aa", &Codex::default()),
        Err(StoreError::Limit(_))
    ));
    assert!(store.attempts(id)?.is_empty());
    Ok(())
}

fn hold_step(store: &Store, id: RunId) -> anyhow::Result<String> {
    Ok(store.audit(id)?.stop.unwrap().next_step)
}

#[test]
fn a_limit_release_tracks_the_day_and_operator_settings() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let store = Store::open_for_write(&path)?
        .with_limits(serde_json::from_str(r#"{"day":{"attempts":1}}"#)?);
    let id = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute_batch(
        "INSERT INTO attempts(run_id,status,started_at,finished_at)
         VALUES(1,'completed',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);",
    )?;
    assert!(matches!(
        store.admission(id, "app", &Codex::default()),
        Err(StoreError::Limit(_))
    ));
    assert!(!hold_step(&store, id)?.contains("release-limit"));
    let unconfigured = Store::open_for_read(&path)?;
    let fallback = hold_step(&unconfigured, id)?;
    assert!(
        fallback.contains("run raise-limit 1 --scope day --metric attempts --value 2"),
        "{fallback}"
    );
    assert!(!fallback.contains("release-limit"), "{fallback}");
    let reopened = Store::open_for_read(&path)?
        .with_limits(serde_json::from_str(r#"{"day":{"attempts":2}}"#)?);
    let raised = hold_step(&reopened, id)?;
    assert!(
        raised.contains("run release-limit 1") && raised.contains("higher"),
        "{raised}"
    );
    store.connection.execute_batch(
        "UPDATE attempts SET started_at=datetime('now','-2 days'),finished_at=datetime('now','-2 days');
         UPDATE run_controls SET waiting_since=datetime('now','-2 days');",
    )?;
    let reset = hold_step(&store, id)?;
    assert!(
        reset.contains("run release-limit 1") && reset.contains("local day"),
        "{reset}"
    );
    store.release_limit(id)?;
    store.admission(id, "app", &Codex::default())?.rollback()?;
    Ok(())
}

#[test]
fn every_spent_global_limit_is_raised() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?.with_limits(
        serde_json::from_str(r#"{"run":{"attempts":1,"tokens":5},"issue":{"attempts":1}}"#)?,
    );
    let id = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute_batch(
        "INSERT INTO attempts(run_id,status,finished_at) VALUES(1,'completed',CURRENT_TIMESTAMP);
         INSERT INTO attempt_usage(attempt_id,project,input_tokens,output_tokens) VALUES(1,'app',11,1);",
    )?;
    assert!(matches!(
        store.admission(id, "app", &Codex::default()),
        Err(StoreError::Limit(_))
    ));
    let step = hold_step(&store, id)?;
    assert!(!step.contains("release-limit"), "{step}");
    for (scope, metric, value) in [
        (Scope::Run, "attempts", "2"),
        (Scope::Run, "tokens", "17"),
        (Scope::Issue, "attempts", "2"),
    ] {
        assert!(
            step.contains(&format!(
                "run raise-limit 1 --scope {scope} --metric {metric} --value {value} "
            )),
            "{step}"
        );
        store.raise_limit(id, scope, metric, value, "owner", "continue review")?;
    }
    store.admission(id, "app", &Codex::default())?.rollback()?;
    Ok(())
}

#[test]
fn a_review_reservation_still_binds_when_recorded_usage_is_lower() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?
        .with_limits(serde_json::from_str(r#"{"run":{"tokens":5}}"#)?);
    let id = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    let projection = Reservation {
        tokens: 20,
        cost_usd: 0.5,
    };
    let Err(StoreError::Limit(reason)) =
        store.reserve_admission(id, "app", &Codex::default(), Some(projection))
    else {
        anyhow::bail!("expected reservation hold");
    };
    let saved: String = store.connection.query_row(
        "SELECT reason FROM limit_holds WHERE run_id=?1",
        [id.get()],
        |row| row.get(0),
    )?;
    assert_eq!(saved, reason.to_string());
    let step = hold_step(&store, id)?;
    assert!(step.contains("run raise-limit 1 --scope run --metric tokens --value 25"));
    assert!(!step.contains("release-limit"));
    store.raise_limit(id, Scope::Run, "tokens", "25", "owner", "reserve review")?;
    store
        .reserve_admission(id, "app", &Codex::default(), Some(projection))?
        .rollback()?;
    Ok(())
}

#[test]
fn an_equal_provider_limit_does_not_change_a_global_hold() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let registry = zero_attempt_provider()?;
    let store = Store::open_for_write(&dir.path().join("state"))?
        .with_limits(serde_json::from_str(r#"{"run":{"attempts":0}}"#)?)
        .with_provider_budgets(&registry);
    let id = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    let adapter = registry.entries()[0].install(&crate::spaces::Account::default());
    assert!(matches!(
        store.admission(id, "app", &adapter),
        Err(StoreError::Limit(_))
    ));
    let step = hold_step(&store, id)?;
    assert!(
        step.contains("run raise-limit 1 --scope run --metric attempts --value 1"),
        "{step}"
    );
    assert!(
        !step.contains("operator settings") && !step.contains("release-limit"),
        "{step}"
    );
    Ok(())
}

fn zero_attempt_provider() -> serde_json::Result<crate::registry::Registry> {
    serde_json::from_str(
        r#"[{"id":"writer","adapter":"codex","roles":["implement"],"limits":{"run":{"attempts":0}}}]"#,
    )
}

#[test]
fn a_provider_hold_calls_for_a_settings_change() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let registry = zero_attempt_provider()?;
    let store = Store::open_for_write(&dir.path().join("state"))?
        .with_limits(Limits::new())
        .with_provider_budgets(&registry);
    let id = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    let adapter = registry.entries()[0].install(&crate::spaces::Account::default());
    assert!(matches!(
        store.admission(id, "app", &adapter),
        Err(StoreError::Limit(_))
    ));
    let step = hold_step(&store, id)?;
    assert!(
        step.contains("operator settings") && step.contains("then run"),
        "{step}"
    );
    assert!(
        step.contains("run release-limit 1") && !step.contains("raise-limit"),
        "{step}"
    );
    let tracker = store.failure_action("provider_limit", &store.run(id)?.task, id)?;
    assert!(
        tracker.contains("operator settings") && !tracker.contains("raise-limit"),
        "{tracker}"
    );
    let store = store.with_provider_budgets(&crate::registry::Registry::default());
    let cleared = hold_step(&store, id)?;
    assert!(
        cleared.contains("run release-limit 1") && cleared.contains("removed"),
        "{cleared}"
    );
    Ok(())
}

#[test]
fn finishing_a_session_allows_release_but_other_spent_limits_take_precedence() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let store = Store::open_for_write(&path)?
        .with_limits(serde_json::from_str(r#"{"run":{"sessions":1}}"#)?);
    let id = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    store
        .connection
        .execute_batch("INSERT INTO attempts(run_id,status) VALUES(1,'running');")?;
    assert!(matches!(
        store.admission(id, "app", &Codex::default()),
        Err(StoreError::Limit(_))
    ));
    let hold = hold_step(&store, id)?;
    assert!(
        hold.contains("run raise-limit 1 --scope run --metric sessions --value 2"),
        "{hold}"
    );
    store
        .connection
        .execute_batch("UPDATE attempts SET status='completed',finished_at=CURRENT_TIMESTAMP;")?;
    let available = hold_step(&store, id)?;
    assert!(
        available.contains("run release-limit 1") && available.contains("session is free"),
        "{available}"
    );
    let other = Store::open_for_read(&path)?.with_limits(serde_json::from_str(
        r#"{"run":{"sessions":1},"issue":{"attempts":1}}"#,
    )?);
    let blocked = hold_step(&other, id)?;
    assert!(
        blocked.contains("run raise-limit 1 --scope issue --metric attempts --value 2"),
        "{blocked}"
    );
    assert!(!blocked.contains("release-limit"), "{blocked}");
    store.release_limit(id)?;
    store.admission(id, "app", &Codex::default())?.rollback()?;
    Ok(())
}

#[test]
fn a_workspace_day_hold_can_clear_at_midnight_or_when_the_run_leaves() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?
        .with_limits(Limits::new())
        .with_workspace_limits(serde_json::from_str(
            r#"{"studio":{"day":{"attempts":1}}}"#,
        )?);
    let id = store
        .register(TaskRef::new("sample".into(), 1.try_into()?)?)?
        .id;
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('studio',NULL,0);
         INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
         VALUES('studio','sample','target','app','/example/checkout','app',0);
         INSERT INTO attempts(run_id,status,finished_at) VALUES(1,'completed',CURRENT_TIMESTAMP);
         INSERT INTO attempt_usage(attempt_id,project) VALUES(1,'app');",
    )?;
    assert!(matches!(
        store.admission(id, "app", &Codex::default()),
        Err(StoreError::Limit(_))
    ));
    assert!(!hold_step(&store, id)?.contains("release-limit"));
    db.execute_batch(
        "UPDATE attempts SET started_at=datetime('now','-2 days'),finished_at=datetime('now','-2 days');
         UPDATE run_controls SET waiting_since=datetime('now','-2 days');",
    )?;
    assert!(hold_step(&store, id)?.contains("A new local day"));
    db.execute_batch("DELETE FROM spaces")?;
    let moved = hold_step(&store, id)?;
    assert!(
        moved.contains("run release-limit 1") && moved.contains("left the workspace"),
        "{moved}"
    );
    store.release_limit(id)?;
    store.admission(id, "app", &Codex::default())?.rollback()?;
    Ok(())
}

#[test]
fn owner_stop_keeps_elapsed_time_without_spending_an_attempt() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute_batch(
        "
        INSERT INTO attempts(run_id,status,started_at,finished_at)
            VALUES (1,'cancelled',datetime(100,'unixepoch'),datetime(105,'unixepoch'));
        INSERT INTO attempt_events(attempt_id,name) VALUES(1,'owner_stopped');
    ",
    )?;
    let limits: Limits = serde_json::from_str(r#"{"run":{"attempts":1}}"#)?;
    let usage = totals(&store.connection, id, "fixture", 110, &limits, None, None)?;
    assert_eq!(usage[&Scope::Run].attempts, 0);
    assert_eq!(usage[&Scope::Run].seconds, 5);
    Ok(())
}

#[test]
fn ids_have_separate_extra_budgets_but_share_account_pauses() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let registry: crate::registry::Registry = serde_json::from_str(
        r#"[
        {"id":"east","adapter":"codex","roles":["implement"],"limits":{"run":{"attempts":1}}},
        {"id":"west","adapter":"codex","roles":["implement"],"limits":{"run":{"attempts":1}}}
    ]"#,
    )?;
    let east = registry.entries()[0].install(&crate::spaces::Account::default());
    let west = registry.entries()[1].install(&crate::spaces::Account::default());
    let db = &store.connection;
    db.execute_batch("INSERT INTO attempts(run_id,status,role) VALUES(1,'completed','implement');
        INSERT INTO attempt_models(attempt_id,provider,tool_version,requested_model,effort,prompt_version)
        VALUES(1,'east','1','first','unknown','1');")?;
    drop(store.admission(run, "project", &west)?);
    assert!(matches!(
        store.admission(run, "project", &east),
        Err(StoreError::Limit(_))
    ));
    backoff(db, "codex", clock(db)? + 60, 0)?;
    for adapter in [&east, &west] {
        assert!(matches!(
            store.admission(run, "project", adapter),
            Err(StoreError::Paused { .. })
        ));
    }
    Ok(())
}

#[test]
fn codex_limits_pause_every_entry_until_expiry() -> anyhow::Result<()> {
    use crate::provider::{Invocation, Request, Role};
    use crate::store::{AttemptKind, PreparedCall};
    use std::{process::Command, sync::atomic::AtomicBool, time::Duration};

    let registry: crate::registry::Registry = serde_json::from_str(
        r#"[
        {"id":"east","adapter":"codex","roles":["implement"]},
        {"id":"west","adapter":"codex","roles":["implement"]}
    ]"#,
    )?;
    for (capture, waits) in [
        (
            include_str!("../tests/fixtures/provider-events/codex-limit/plan-clock.jsonl"),
            [300, 300],
        ),
        (
            include_str!("../tests/fixtures/provider-events/unavailable/codex-429.jsonl"),
            [5, 10],
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let store = Store::open_for_write(&dir.path().join("state"))?;
        let id = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        let db = &store.connection;
        let call = |entry: &crate::registry::Entry| {
            let mut command = Command::new("printf");
            command.args(["%s", capture]);
            store.execute_prepared(
                &mut entry.install(&crate::spaces::Account::default()),
                Duration::from_secs(120),
                &AtomicBool::new(false),
                PreparedCall {
                    id,
                    request: &Request {
                        role: Role::Implement,
                        checkout: dir.path(),
                        prompt: "",
                    },
                    project: dir.path(),
                    selection: None,
                    agent: None,
                    templates: Vec::new(),
                    round: None,
                    kind: AttemptKind::Role,
                    review_pass: None,
                    version: "1",
                    invocation: Ok(Invocation {
                        command,
                        stdin: Vec::new(),
                    }),
                },
            )
        };
        for (index, wait) in waits.into_iter().enumerate() {
            let before = clock(db)?;
            let Err(StoreError::Paused { until, .. }) = call(&registry.entries()[index]) else {
                anyhow::bail!("expected a shared pause");
            };
            let (since, next, reset): (i64, i64, Option<i64>) = db.query_row(
                "SELECT since,next_check,reset_at FROM provider_waits",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let pause: i64 = db.query_row(
                "SELECT until_time FROM provider_pauses WHERE provider='codex'",
                [],
                |r| r.get(0),
            )?;
            assert!((before + wait..=clock(db)? + wait).contains(&pause));
            assert_eq!(until, next.max(reset.unwrap_or_default()));
            assert_eq!(
                next,
                pause.max(reset.map_or(since + wait.max(60), |at| at.min(since + 21600)))
            );
            let seconds: i64 = db.query_row(
                "SELECT seconds FROM provider_pauses WHERE provider='codex'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(seconds, wait);
            for entry in registry.entries() {
                assert!(matches!(call(entry), Err(StoreError::Paused { .. })));
            }
            assert_eq!(store.attempts(id)?.len(), index + 1);
            assert!(matches!(
                store.check_pause("codex", until),
                Err(StoreError::Paused { .. })
            ));
            db.execute(
                "UPDATE provider_waits SET next_check=unixepoch(), ended_at=unixepoch()-3600",
                [],
            )?;
            store.check_pause("codex", until)?;
            db.execute("UPDATE provider_pauses SET until_time=unixepoch()", [])?;
        }
    }
    Ok(())
}

#[test]
fn pause_floor_is_bounded_and_never_shortens_an_active_pause() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let db = &store.connection;
    for (now, minimum, seconds, deadline) in [
        (100, 2, 5, 105),
        (105, 30, 30, 135),
        (135, 0, 60, 195),
        (195, u32::MAX, 300, 495),
        (190, 0, 300, 495),
    ] {
        backoff(db, "codex", now, minimum)?;
        let row: (i64, i64) = db.query_row(
            "SELECT seconds,until_time FROM provider_pauses WHERE provider='codex'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(row, (seconds, deadline));
    }
    Ok(())
}

#[test]
fn daily_report_matches_refusal_including_a_running_review() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let db = &store.connection;
    db.execute_batch(r#"INSERT INTO runs VALUES(1,'tasks',1,'reviewing');
        INSERT INTO attempts(id,run_id,status,role,started_at) VALUES(1,1,'running','review',datetime(1000000000,'unixepoch'));
        INSERT INTO attempt_events(id,attempt_id,name) VALUES(1,1,'review_reservation');
        INSERT INTO event_details(event_id,summary) VALUES(1,'{"tokens":20,"cost_usd":0.25}');"#)?;
    let limits: Limits = serde_json::from_str(r#"{"day":{"cost_usd":0.25,"tokens":30}}"#)?;
    let now = 1_000_000_001;
    let usage = totals(db, RunId::new(1)?, "a", now, &limits, None, None)?;
    let refusal = decide(&limits, &usage, now, None).unwrap_err();
    let budget = crate::spend::budget(db, now, &limits, &crate::registry::Registry::default())?;
    assert_eq!(budget["cost_usd"]["used"].to_string(), refusal.used);
    assert_eq!(budget["cost_usd"]["reached"], true);
    assert_eq!(budget["tokens"]["left"], 10);
    Ok(())
}

#[test]
fn unpriced_calls_and_registry_limits_are_visible_in_the_budget() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let db = &store.connection;
    db.execute_batch("INSERT INTO runs VALUES(1,'tasks',1,'failed');
        INSERT INTO attempts(id,run_id,status,role,started_at,finished_at)
        VALUES(1,1,'failed','implement',datetime(1000000000,'unixepoch'),datetime(1000000001,'unixepoch'));
        INSERT INTO attempt_models VALUES(1,'codex','v','unknown','unknown','unknown','v');")?;
    let registry = serde_json::from_str(
        r#"[{"id":"codex","adapter":"codex","roles":["implement"],"limits":{"day":{"cost_usd":1,"tokens":30,"attempts":1}}}]"#,
    )?;
    let budget = crate::spend::budget(db, 1_000_000_002, &Limits::new(), &registry)?;
    let entry = &budget["providers"][0];
    assert_eq!(entry["provider"], "codex");
    assert_eq!(entry["attempts"]["reached"], true);
    assert_eq!(entry["cost_usd"]["complete"], false);
    assert!(entry["cost_usd"]["used"].is_null() && entry["tokens"]["used"].is_null());
    assert_eq!(entry["tokens"]["left"], 30);
    assert!(budget["when_reached"].is_string());
    Ok(())
}

#[test]
fn workspace_scopes_are_reserved_for_workspace_limits() {
    for key in ["workspace", "workspace_day", "workspace-day"] {
        let bad = serde_json::json!({(key): {"attempts":1}});
        assert!(serde_json::from_value::<Limits>(bad.clone()).is_err());
        assert!(
            serde_json::from_value::<crate::registry::Registry>(serde_json::json!([
                {"id":"writer","adapter":"codex","roles":["implement"],"limits":bad}
            ]))
            .is_err()
        );
    }
    for bad in [
        r#"{"studio":{"week":{}}}"#,
        r#"{"studio":{"day":{"minutes":2}}}"#,
    ] {
        assert!(serde_json::from_str::<WorkspaceLimits>(bad).is_err());
    }
}

#[test]
fn workspace_prices_include_both_spaces_and_split_at_local_midnight() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?.with_workspace_limits(
        serde_json::from_str(r#"{"a_b-c":{"total":{"cost_usd":2},"day":{"cost_usd":1}}}"#)?,
    );
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('a_b-c',NULL,0);
         INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
         VALUES('a_b-c','one','w','p','/one','first',0),('a_b-c','two','w','q','/two','second',0);
         INSERT INTO runs VALUES(1,'test',1,'failed'),(2,'test',2,'registered');
         INSERT INTO run_controls(run_id,workspace,project) VALUES(2,'w','q');
         INSERT INTO attempts(id,run_id,status,started_at,finished_at) VALUES
         (1,1,'failed',datetime('now','localtime','start of day','-1 second','utc'),CURRENT_TIMESTAMP),
         (2,1,'failed',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),(3,1,'failed',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
         (4,1,'failed',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
         INSERT INTO attempt_usage(attempt_id,project,cost_usd) VALUES
         (1,'first',0.5),(2,'first',0.25),(3,'second',0.75),(4,'first',NULL);")?;
    let id = RunId::new(2)?;
    let root = std::path::Path::new("/two");
    assert_eq!(store.review_width(root, &Codex::default(), 3, false)?, 1);
    assert_eq!(store.review_width(root, &Codex::default(), 3, true)?, 3);
    let Err(StoreError::Limit(hold)) = store.admission(id, "second", &Codex::default()) else {
        anyhow::bail!("expected day hold");
    };
    let text = hold.to_string();
    assert_eq!(
        text,
        "provider limit reached for workspace-day a_b-c cost_usd (used 1, limit 1). workspace a_b-c cost_usd total incomplete, exact usage cannot be measured (1 of 4 calls reported no cost). workspace-day a_b-c cost_usd total incomplete, exact usage cannot be measured (1 of 3 calls reported no cost)"
    );
    assert!(
        hold_step(&store, id)?
            .contains("run raise-limit 2 --scope workspace-day --metric cost_usd --value 2")
    );
    assert!(Reached::parse(&text.replace("1 of 3", "4 of 3")).is_none());
    assert!(Reached::parse(&format!("{text} changed")).is_none());
    let providers = crate::registry::Registry::default();
    assert!(
        store
            .limit_coverage(id, &providers)?
            .unwrap()
            .contains("1 of 3")
    );
    let report = serde_json::to_value(store.workspace_usage()?)?;
    let view = &report["a_b-c"];
    assert_eq!(view["total"]["cost_usd"]["used"], 1.5);
    assert_eq!(view["day"]["cost_usd"]["used"], 1.0);
    assert_eq!(view["day"]["calls_without_cost"], 1);
    store.raise_limit(
        id,
        Scope::WorkspaceDay,
        "cost_usd",
        "3",
        "owner",
        "allow review",
    )?;
    let reservation = Reservation {
        tokens: 2,
        cost_usd: 0.75,
    };
    let Err(StoreError::Limit(reason)) =
        store.reserve_admission(id, "second", &Codex::default(), Some(reservation))
    else {
        anyhow::bail!("expected reservation to exceed the total");
    };
    assert!(
        reason.to_string().starts_with(
            "provider limit reached for workspace a_b-c cost_usd (used 2.25, limit 2)"
        )
    );
    assert_eq!(store.attempts(id)?.len(), 0);
    Ok(())
}

#[test]
fn first_call_raises_follow_one_run_and_one_workspace() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?.with_workspace_limits(
        serde_json::from_str(r#"{"a":{"total":{"attempts":0}},"a.b":{"total":{"attempts":0}}}"#)?,
    );
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0),('a.b',NULL,0);
         INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
         VALUES('a','one','w','p','/one','first',0);
         INSERT INTO runs VALUES(1,'test',1,'registered'),(2,'test',2,'registered');
         INSERT INTO run_controls(run_id,workspace,project) VALUES(2,'w','p');",
    )?;
    let id = RunId::new(1)?;
    let other = RunId::new(2)?;
    store.enqueue_run(
        id,
        "fixture",
        r#"{"spec":{"target":{"workspace":"w","project":"p"}}}"#,
    )?;
    let held = |run| {
        matches!(
            store.admission(run, "first", &Codex::default()),
            Err(StoreError::Limit(_))
        )
    };
    store.dispatch_queued(id)?;
    assert!(held(id));
    store.release_limit(id)?;
    store.dispatch_queued(id)?;
    assert!(held(id));
    assert_eq!(store.attempts(id)?.len(), 0);
    store.raise_limit(id, Scope::Workspace, "attempts", "2", "owner", "allow work")?;
    assert_eq!(store.raises(id)?[0].scope, "workspace a");
    store.dispatch_queued(id)?;
    let tx = store.admission(id, "first", &Codex::default())?;
    tx.execute_batch(
        "INSERT INTO attempts(id,run_id,status) VALUES(1,1,'failed');
        INSERT INTO attempt_usage(attempt_id,project) VALUES(1,'first');",
    )?;
    tx.commit()?;
    assert!(held(other));
    crate::spaces::remove(&store, "a/one", true, "operator")?;
    db.execute_batch(
        "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
         VALUES('a.b','one','new','q','/one','first',0);",
    )?;
    assert!(held(id));
    assert!(
        store
            .audit(id)?
            .limit_hold
            .unwrap()
            .contains("workspace a.b attempts (used 1, limit 0)")
    );
    let report = serde_json::to_value(store.workspace_usage()?)?;
    for name in ["a", "a.b"] {
        assert_eq!(report[name]["total"]["calls"], 1);
    }
    crate::spaces::remove(&store, "a.b/one", true, "operator")?;
    db.execute_batch(
        "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
         VALUES('a.b','one','w','p','/replacement','second',0);",
    )?;
    let error = store
        .raise_limit(id, Scope::Workspace, "attempts", "3", "owner", "retry")
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "run 1 belongs to no workspace with a configured limit"
    );
    assert_eq!(store.run(id)?.status.as_str(), "gate_held");
    assert_eq!(store.raises(id)?.len(), 1);
    Ok(())
}

#[test]
fn daily_report_without_registry_keeps_old_query() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let store = Store::open_for_write(&path)?;
    store.connection.execute_batch(
        "DROP TABLE space_connections; DROP TABLE spaces; DROP TABLE client_workspaces;
        INSERT INTO runs VALUES(1,'test',1,'failed');
        INSERT INTO attempts(id,run_id,status) VALUES(1,1,'failed');",
    )?;
    store
        .connection
        .pragma_update(None, "user_version", crate::store::HOTFIX_VERSION)?;
    drop(store);
    let reader = Store::open_for_read(&path)?;
    let db = &reader.connection;
    assert_eq!(daily(db, clock(db)?, None)?.attempts, 1);
    Ok(())
}

#[test]
fn live_run_report_matches_admission_after_a_raise() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?
        .with_limits(serde_json::from_str(r#"{"run":{"attempts":1}}"#)?);
    let db = &store.connection;
    db.execute_batch("INSERT INTO runs VALUES(1,'demo',7,'registered');
        INSERT INTO attempts(run_id,status,finished_at) VALUES(1,'failed',CURRENT_TIMESTAMP),(1,'failed',CURRENT_TIMESTAMP);
        INSERT INTO limit_raises(run_id,scope,metric,previous,value,operator,reason)
        VALUES(1,'run','attempts','1','2','owner','retry');")?;
    let id = RunId::new(1)?;
    let limits = store.effective_limits(id, None)?;
    let now = clock(db)?;
    let history = totals(db, id, "project", now, &limits, None, None)?;
    let refusal = decide(&limits, &history, now, None).unwrap_err();
    let view = live::rows(
        db,
        now,
        &store.limits,
        &crate::registry::Registry::default(),
    )?;
    assert_eq!(view[0]["used"].to_string(), refusal.used);
    assert_eq!(view[0]["limit"].to_string(), refusal.limit);
    assert_eq!(view[0]["reached"], true);
    Ok(())
}
