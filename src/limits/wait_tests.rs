use super::*;
use crate::run::{RunStatus, TaskRef};
use crate::store::{SCHEMA_VERSION, WATCH_VERSION, schema_version};

#[test]
fn old_readers_and_migrations_leave_every_wait_empty() -> anyhow::Result<()> {
    for version in [1, WATCH_VERSION] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state");
        if version == 1 {
            Connection::open(&path)?.execute_batch(
                "CREATE TABLE runs(id INTEGER PRIMARY KEY, tracker TEXT, issue INTEGER, status TEXT);
                 INSERT INTO runs VALUES(1,'fixture',1,'registered'); PRAGMA user_version=1;")?;
        } else {
            let store = Store::open_for_write(&path)?;
            store.connection.execute_batch(
                "DROP TABLE limit_waits;
                 DROP TABLE provider_wait_checks;
                 DROP TABLE provider_waits;",
            )?;
            store
                .connection
                .pragma_update(None, "user_version", version)?;
        }
        let old = Store::open_for_read(&path)?;
        assert_eq!(old.provider_waits(Checks::default())?.len(), 0);
        assert_eq!(old.queue_decisions()?.len(), 0);
        let store = Store::open_for_write(&path)?;
        assert_eq!(schema_version(&store.connection)?, SCHEMA_VERSION);
        for table in ["provider_waits", "provider_wait_checks", "limit_waits"] {
            let count: i64 =
                store
                    .connection
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
            assert_eq!(count, 0);
        }
    }
    Ok(())
}

#[test]
fn local_plan_clocks_are_strict_and_never_roll_over() -> anyhow::Result<()> {
    let db = Connection::open_in_memory()?;
    let epoch =
        |date: &str| db.query_row("SELECT unixepoch(?1,'utc')", [date], |r| r.get::<_, i64>(0));
    let now = epoch("2027-02-01 00:02:00")?;
    let parse = |text: &str, zone| {
        let message = format!("You’ve hit your usage limit. Try again at {text}");
        plan_clock(&message, zone).and_then(|v| v.resolve(&db, now).unwrap())
    };
    for (text, date) in [
        ("12:00 AM.", "2027-02-01 00:02:00"),
        ("12:01 PM.", "2027-02-01 12:01:00"),
        ("Feb 1st, 2027 2:53 PM.", "2027-02-01 14:53:00"),
        ("Feb 2nd, 2027 2:23 AM.", "2027-02-02 02:23:00"),
        ("Feb 3rd, 2027 1:23 PM.", "2027-02-03 13:23:00"),
        ("Feb 11th, 2027 1:23 PM.", "2027-02-11 13:23:00"),
    ] {
        assert_eq!(parse(text, false), Some(epoch(date)?));
    }
    for text in [
        "Feb 11st, 2027 2:23 AM.",
        "Feb 31st, 2027 2:23 AM.",
        "12:00 AM. extra",
        "12:60 PM.",
        "00:23 AM.",
        "Jan 31st, 2027 11:59 PM.",
        "Apr 1st, 2027 1:23 PM.",
    ] {
        assert_eq!(parse(text, false), None);
    }
    assert_eq!(parse("12:00 PM.", true), None);
    assert!(plan_clock("Model text. Try again at 2:53 PM.", false).is_none());
    let mut reset = Reset::default();
    let output = r#"{"type":"item.completed","item":{"type":"agent_message","text":"You’ve hit your usage limit. Try again at 2:53 PM."}}"#;
    assert!(
        reset
            .observe(
                Some(crate::model_policy::Provider::Codex),
                &crate::provider::Event::Progress,
                output.as_bytes()
            )
            .is_none()
    );
    assert_eq!(reset.resolve(&db, now)?, None);
    Ok(())
}

fn held(store: &Store) -> anyhow::Result<RunId> {
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.enqueue_run(id, "sample", "{}")?;
    store.dispatch_queued(id)?;
    store.connection.execute(
        "INSERT INTO provider_waits(provider,since,selection,next_check,seconds)
        VALUES('codex',10,'{}',0,60)",
        [],
    )?;
    store.hold_for_provider(id, "codex", "limited")?;
    Ok(id)
}

#[test]
fn one_claim_survives_concurrency_crash_and_daily_budget() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let store = Store::open_for_write(&path)?;
    held(&store)?;
    let settings: Checks = serde_json::from_str(r#"{"per_day":1}"#)?;
    for raw in [
        r#"{"per_day":97}"#,
        r#"{"timeout_seconds":9}"#,
        r#"{"typo":true}"#,
    ] {
        assert!(serde_json::from_str::<Checks>(raw).is_err());
    }
    let claim = || -> anyhow::Result<bool> {
        let other = Store::open_for_write(&path)?;
        Ok(other.claim_check("codex", settings, None)?.is_some())
    };
    std::thread::scope(|scope| -> anyhow::Result<()> {
        let jobs: Vec<_> = (0..8).map(|_| scope.spawn(claim)).collect();
        let mut winners = 0_u32;
        for job in jobs {
            winners += u32::from(job.join().unwrap()?);
        }
        assert_eq!(winners, 1);
        Ok(())
    })?;
    let db = &store.connection;
    db.execute("UPDATE provider_waits SET next_check=0", [])?;
    assert!(!claim()?);
    let blocked = store.provider_waits(settings)?;
    assert_eq!(blocked[0]["next_check"], day(db, clock(db)?)?.1);
    assert!(blocked[0]["reason"].as_str().unwrap().contains("midnight"));
    store.grant_check("codex", "owner")?;
    assert!(claim()?);
    db.execute("UPDATE provider_waits SET next_check=0", [])?;
    assert!(!claim()?);
    assert_eq!(store.provider_waits(settings)?[0]["checks_used"], 2);
    assert_eq!(
        db.query_row(
            "SELECT outcome FROM provider_wait_checks WHERE id=1",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "interrupted"
    );
    db.execute_batch(
        "UPDATE provider_wait_checks SET started_at=0; UPDATE provider_waits SET next_check=0;",
    )?;
    assert!(claim()?);
    Ok(())
}

#[test]
fn release_rechecks_holds_and_survives_restart() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let store = Store::open_for_write(&path)?;
    let id = held(&store)?;
    store.set_queue_paused(id, true)?;
    assert!(!store.check_due("codex", None)?);
    store
        .connection
        .execute("UPDATE provider_waits SET ended_at=unixepoch()", [])?;
    let other = Store::open_for_write(&path)?;
    other.release_waits()?;
    assert!(store.run(id)?.status == RunStatus::GateHeld);
    store.set_queue_paused(id, false)?;
    let lease = store.lock_workflow(id)?;
    other.release_waits()?;
    assert!(store.run(id)?.status == RunStatus::GateHeld);
    drop(lease);
    store.register(TaskRef::new("fixture".into(), 2.try_into()?)?)?;
    store
        .connection
        .execute("INSERT INTO attempts(run_id,status) VALUES(1,'failed')", [])?;
    for (block, clear) in [
        (
            "INSERT INTO run_coordination(run_id,predecessor) VALUES(2,1)",
            "DELETE FROM run_coordination WHERE run_id=2",
        ),
        (
            "INSERT INTO run_coordination(run_id,publication_key) VALUES(1,'unpublished')",
            "DELETE FROM run_coordination WHERE run_id=1",
        ),
        (
            "INSERT INTO run_questions(run_id,attempt_id,revision,tree,policy,document,digest,over_limit)
             VALUES(1,1,'a','b','c','{}','d',0)",
            "DELETE FROM run_questions",
        ),
        (
            "INSERT INTO technical_plans(run_id,attempt_id,base,policy,context_hash,document,digest,decision)
             VALUES(1,1,'a','b','c','{}','d','pending')",
            "DELETE FROM technical_plans",
        ),
        (
            "INSERT INTO dependency_holds(attempt_id,revision,policy,worktree) VALUES(1,'a','b','c')",
            "DELETE FROM dependency_holds",
        ),
        (
            "UPDATE run_controls SET requested_at=CURRENT_TIMESTAMP",
            "UPDATE run_controls SET requested_at=NULL",
        ),
        (
            "UPDATE run_controls SET conflict_at=CURRENT_TIMESTAMP",
            "UPDATE run_controls SET conflict_at=NULL",
        ),
        (
            "UPDATE limit_holds SET reason='budget'",
            "UPDATE limit_holds SET reason='limited'",
        ),
        (
            "UPDATE queue_entries SET hold_reason='question'",
            "UPDATE queue_entries SET hold_reason=NULL",
        ),
        (
            "INSERT INTO held_results VALUES(1,'owner','gate_held')",
            "DELETE FROM held_results",
        ),
    ] {
        store.connection.execute(block, [])?;
        other.release_waits()?;
        assert!(store.run(id)?.status == RunStatus::GateHeld);
        store.connection.execute(clear, [])?;
    }
    other.release_waits()?;
    other.release_waits()?;
    assert!(store.run(id)?.status == RunStatus::Registered);
    Ok(())
}

#[test]
fn a_new_hold_cannot_be_released_by_an_old_success() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let id = held(&store)?;
    store
        .connection
        .execute("UPDATE provider_waits SET ended_at=unixepoch()", [])?;
    store.record_limit_hold(id, "attempts spent")?;
    store.release_waits()?;
    assert!(store.run(id)?.status == RunStatus::GateHeld);
    assert!(!store.automatic_hold(id)?);
    Ok(())
}

#[test]
fn concurrent_limits_keep_the_oldest_start_and_latest_deadline() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let db = &store.connection;
    let now = clock(db)?;
    open(db, "codex", "{}", 300, Reset::default())?;
    db.execute(
        "UPDATE provider_waits SET since=?1,next_check=?2",
        (now - 30, now + 3600),
    )?;
    open(db, "codex", "{}", 0, Reset::default())?;
    let waits = store.provider_waits(Checks::default())?;
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0]["since"], now - 30);
    assert_eq!(waits[0]["next_check"], now + 3600);
    db.execute("UPDATE provider_waits SET next_check=0", [])?;
    assert!(!store.check_due("codex", None)?);
    Ok(())
}

#[test]
fn failed_checks_keep_a_future_reset_until_it_expires() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    held(&store)?;
    let db = &store.connection;
    let reset = clock(db)? + 3 * 86400;
    db.execute("UPDATE provider_waits SET reset_at=?1", [reset])?;
    let settings = Checks::default();
    for code in ["timed out", "unavailable", "limited", "failed"] {
        if code == "failed" {
            db.execute("UPDATE provider_waits SET reset_at=1", [])?;
        }
        db.execute_batch(
            "UPDATE provider_waits SET next_check=0; UPDATE provider_pauses SET until_time=0;",
        )?;
        let id = store.claim_check("codex", settings, None)?.unwrap();
        store.finish_check(
            "codex",
            id,
            settings,
            &budget::Outcome {
                code,
                usage: crate::provider::Usage::default(),
                limit: (code == "limited").then_some((0, Reset::default())),
            },
        )?;
        let (reported, delay): (Option<i64>, i64) = db.query_row(
            "SELECT reset_at,next_check-finished_at FROM provider_waits
             JOIN provider_wait_checks USING(provider) WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if code == "failed" {
            assert_eq!((reported, delay), (None, 960));
        } else {
            assert_eq!((reported, delay), (Some(reset), 6 * 3600));
        }
    }
    Ok(())
}

#[test]
fn recorded_plan_clocks_schedule_checks_without_changing_outages() -> anyhow::Result<()> {
    let db = Connection::open_in_memory()?;
    let epoch =
        |date: &str| db.query_row("SELECT unixepoch(?1,'utc')", [date], |r| r.get::<_, i64>(0));
    let now = epoch("2027-01-02 10:00:00")?;
    for (capture, target) in [
        (
            include_str!("../../tests/fixtures/provider-events/codex-limit/plan-clock.jsonl"),
            "2027-01-02 14:53:00",
        ),
        (
            include_str!("../../tests/fixtures/provider-events/codex-limit/plan-date.jsonl"),
            "2027-01-08 14:23:00",
        ),
        (
            include_str!("../../tests/fixtures/provider-events/codex-limit/plan-model.jsonl"),
            "2027-01-02 14:53:00",
        ),
    ] {
        let raw: serde_json::Value = serde_json::from_str(capture.lines().nth(2).unwrap())?;
        assert!(matches!(
            crate::outage::codex(&raw).0,
            crate::outage::Outage::RateLimited { resets_at: None }
        ));
        let message = raw["message"].as_str().unwrap();
        assert_eq!(
            plan_clock(message, false).unwrap().resolve(&db, now)?,
            Some(epoch(target)?)
        );
        assert!(plan_clock(message, true).is_none());
    }
    Ok(())
}

#[test]
fn a_short_pause_alone_releases_after_expiry() -> anyhow::Result<()> {
    for prior_wait in [false, true] {
        let dir = tempfile::tempdir()?;
        let store = Store::open_for_write(&dir.path().join("state"))?;
        let id = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        store.enqueue_run(id, "sample", "{}")?;
        store.dispatch_queued(id)?;
        let db = &store.connection;
        if prior_wait {
            db.execute(
                "INSERT INTO provider_waits(provider,since,selection,next_check,seconds,ended_at)
                VALUES('claude',1,'{}',2,60,3)",
                [],
            )?;
        }
        db.execute(
            "INSERT INTO provider_pauses(provider,seconds,until_time)
             VALUES('claude',5,unixepoch()+300)",
            [],
        )?;
        let pause = store.check_pause("claude", clock(db)?).unwrap_err();
        assert!(pause.to_string().contains("short pause"));
        store.hold_for_provider(id, "claude", &pause.to_string())?;
        store.release_waits()?;
        assert!(store.run(id)?.status == RunStatus::GateHeld);
        db.execute("UPDATE provider_pauses SET until_time=0", [])?;
        store.release_waits()?;
        assert!(store.run(id)?.status == RunStatus::Registered);
        assert_eq!(store.provider_waits(Checks::default())?.len(), 0);
    }
    Ok(())
}
