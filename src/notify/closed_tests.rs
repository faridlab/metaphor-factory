use super::{Fixture, Store, fs};
use anyhow::Result;

fn incident(production: bool) -> Result<Fixture> {
    let f = Fixture::new()?;
    let db = &f.store.connection;
    db.execute_batch("INSERT INTO watcher(session,started,beat,stale_after) VALUES(1,1,1,200000)")?;
    db.execute(
        r#"INSERT INTO incidents(target,production,tracker,details,deployment,marker)
           VALUES('sample',?1,'fixture','{"started_at":60,"opened_at":150}','{}','sample')"#,
        [production],
    )?;
    Ok(f)
}

fn close(f: &Fixture) -> Result<()> {
    f.store.connection.execute_batch(
        "UPDATE incidents SET details=json_set(details,'$.recovered_at',2580),closed_at=2700,finished=1",
    )?;
    Ok(())
}

#[test]
fn one_recovery_survives_watcher_shutdown_and_dispatcher_restarts() -> Result<()> {
    let mut f = incident(true)?;
    f.tick(150, 0)?;
    close(&f)?;
    f.store
        .connection
        .execute_batch("UPDATE watcher SET off_at=2701,reason='retired'")?;
    f.tick(2701, 0)?;
    f.store = Store::open_for_write(&f.dir.path().join("factory.sqlite3"))?;
    for at in [2702, 2821, 4000, 5000, 90000] {
        f.tick(at, 600)?;
    }
    assert_eq!(
        f.messages(),
        "sample Incident open. metaphor-factory watch show 1|\n\
        sample Healthy again after 42 min. metaphor-factory watch show 1|\n"
    );
    let notices = f.store.notices()?;
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[1].kind, "incident_closed");
    assert_eq!(notices[1].sent_at, Some(2701));
    assert_eq!(notices[1].reminded_at, None);
    assert!(notices[1].closed_at.is_some());
    Ok(())
}

#[test]
fn recovery_duration_uses_whole_units_from_the_first_failure() -> Result<()> {
    let f = incident(true)?;
    f.tick(150, 600)?;
    close(&f)?;
    for (seconds, expected) in [
        (59, "less than a minute"),
        (60, "1 min"),
        (3600, "1 h"),
        (7440, "2 h 4 min"),
        (86400, "1 day"),
        (183_601, "2 days 3 h"),
    ] {
        let at: i64 = 60 + seconds;
        f.store.connection.execute(
            "UPDATE incidents SET details=json_set(details,'$.recovered_at',?1),closed_at=max(2700,?1)",
            [at],
        )?;
        let facts = f.store.facts(at.max(2700))?;
        assert_eq!(
            facts["incident_closed:1"].text,
            format!("sample Healthy again after {expected}. metaphor-factory watch show 1")
        );
    }
    Ok(())
}

#[test]
fn a_return_during_settling_keeps_the_opening_and_its_one_reminder() -> Result<()> {
    let f = incident(true)?;
    let db = &f.store.connection;
    f.tick(150, 600)?;
    for (at, recovery) in [(300, Some(200)), (500, None), (2600, Some(2580))] {
        db.execute(
            "UPDATE incidents SET details=json_set(details,'$.recovered_at',?1)",
            [recovery],
        )?;
        f.tick(at, 600)?;
    }
    assert_eq!(
        f.messages(),
        "sample Incident open. metaphor-factory watch show 1|\n\
        sample Incident settling. metaphor-factory watch show 1|\n"
    );
    close(&f)?;
    for at in [2700, 2900, 3100] {
        f.tick(at, 600)?;
    }
    assert_eq!(f.messages().matches('|').count(), 3);
    assert_eq!(
        f.messages().matches("Healthy again after 42 min").count(),
        1
    );
    Ok(())
}

#[test]
fn recovery_requires_a_confirmed_opening_and_a_measured_end() -> Result<()> {
    for state in [
        None,
        Some("waiting"),
        Some("retry"),
        Some("dropped"),
        Some("failed"),
        Some("unknown"),
    ] {
        let f = incident(true)?;
        if let Some(state) = state {
            f.store.connection.execute(
                "INSERT INTO notices(fact,kind,run_id,state,created_at)
                 VALUES('incident:1','incident',0,?1,150)",
                [state],
            )?;
        }
        close(&f)?;
        f.tick(2700, 600)?;
        assert_eq!(f.messages(), "", "{state:?}");
    }
    for reason in ["watch off", "target removed"] {
        let f = incident(true)?;
        f.tick(150, 600)?;
        close(&f)?;
        f.store
            .connection
            .execute("UPDATE incidents SET reason=?1", [reason])?;
        f.tick(2700, 600)?;
        assert_eq!(f.messages().matches('|').count(), 1);
    }
    Ok(())
}

#[test]
fn only_production_recovery_bypasses_quiet_hours_and_grouping() -> Result<()> {
    for production in [false, true] {
        let f = incident(production)?;
        f.tick(150, 600)?;
        f.tick(160, 600)?;
        close(&f)?;
        f.tick(2700, 0)?;
        assert_eq!(f.messages().contains("Healthy again"), production);
        f.tick(2709, 600)?;
        assert_eq!(f.messages().contains("Healthy again"), production);
        f.tick(2710, 0)?;
        assert_eq!(f.messages().contains("Healthy again"), production);
        f.tick(2711, 600)?;
        assert_eq!(f.messages().matches("Healthy again").count(), 1);
    }
    Ok(())
}

#[test]
fn recovery_retries_on_the_incident_schedule_for_at_most_a_day() -> Result<()> {
    for resume in [3420, 2700 + 86400] {
        let f = incident(true)?;
        f.tick(150, 600)?;
        close(&f)?;
        let fail = f.dir.path().join("messages.fail");
        fs::write(&fail, "")?;
        for (at, next) in [(2700, 2760), (2760, 2820), (2820, 3420)] {
            f.tick(at, 0)?;
            f.tick(next - 1, 0)?;
            let notices = f.store.notices()?;
            assert_eq!(notices[1].retry_at, Some(next));
            let status = f.store.watch_status()?;
            assert_eq!(status["undelivered"][0]["fact"], "incident_closed:1");
            assert_eq!(status["undelivered"][0]["state"], "retry");
        }
        fs::remove_file(fail)?;
        f.tick(resume, 0)?;
        f.tick(resume + 600, 0)?;
        let notices = f.store.notices()?;
        if resume == 3420 {
            assert_eq!(notices[1].sent_at, Some(resume));
            assert_eq!(notices[1].attempts, 4);
        } else {
            assert_eq!(notices[1].state, "dropped");
            assert_eq!(notices[1].attempts, 3);
        }
    }
    Ok(())
}

#[test]
fn old_incidents_and_uncertain_recovery_handoffs_stay_silent() -> Result<()> {
    let f = incident(true)?;
    f.tick(150, 600)?;
    close(&f)?;
    assert!(
        !f.store
            .facts(2700 + 86401)?
            .contains_key("incident_closed:1")
    );
    f.store.connection.execute_batch(
        "INSERT INTO notices(fact,kind,run_id,state,created_at)
         VALUES('incident_closed:1','incident_closed',0,'unknown',2700)",
    )?;
    for at in [2701, 2800, 3000] {
        f.tick(at, 600)?;
    }
    assert_eq!(f.messages().matches('|').count(), 1);
    assert_eq!(f.store.notices()?.len(), 2);
    Ok(())
}

#[test]
fn healed_incident_with_open_hotfix_sends_one_closure() -> Result<()> {
    let mut f = Fixture::new()?;
    crate::hotfix::tests::seed(&f.store, f.dir.path(), "base")?;
    f.store.connection.execute_batch(
        "INSERT INTO watcher(session,started,beat,stale_after) VALUES(1,1,1,200000);
        UPDATE incidents SET details=json_object('started_at',60,'opened_at',150);
        UPDATE runs SET status='awaiting_approval' WHERE id=2;
        INSERT INTO hotfix_events(run,stage,reason) VALUES(2,'approval','review');",
    )?;
    f.tick(150, 600)?;
    f.tick(160, 600)?;
    assert_eq!(f.messages().matches("run audit 2").count(), 1);
    f.store
        .connection
        .execute_batch("UPDATE incidents SET details=json_set(details,'$.recovered_at',2580)")?;
    assert!(
        f.store.facts(2600)?["incident:1"]
            .text
            .contains("Incident settling.")
    );
    f.store
        .connection
        .execute_batch("UPDATE incidents SET closed_at=2700")?;
    f.tick(2701, 600)?;
    f.store = Store::open_for_write(&f.dir.path().join("factory.sqlite3"))?;
    f.tick(2900, 600)?;
    f.tick(3100, 600)?;
    assert_eq!(
        f.messages().matches("Healthy again after 42 min").count(),
        1
    );
    assert_eq!(
        f.store
            .notices()?
            .iter()
            .filter(|n| n.kind == "incident_closed")
            .count(),
        1
    );
    assert_eq!(
        f.store
            .connection
            .query_row("SELECT finished FROM incidents", [], |row| row
                .get::<_, u32>(0))?,
        0
    );
    Ok(())
}
