use super::*;
use crate::store::Store;
use anyhow::Result;

const START: i64 = 1_000_000_000;

fn fixture(count: i64) -> Result<(tempfile::TempDir, Store)> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let db = &store.connection;
    for id in 1..=count {
        db.execute(
            "INSERT INTO runs VALUES(?1,'tasks',?1,'awaiting_approval')",
            [id],
        )?;
        db.execute(
            r#"INSERT INTO run_checkpoints(run_id,actor,inputs)
        VALUES(?1,'test','{"workflow definition":"{\"id\":\"feature.v1\"}"}')"#,
            [id],
        )?;
        for (role, provider, offset, duration, cost) in [
            ("implement", "codex", 0, id, None),
            ("review", "claude", 100, 10, Some(0.1)),
            ("review", "claude", 105, 10, Some(0.2)),
            ("implement", "codex", 150, 8, None),
        ] {
            db.execute(
                "INSERT INTO attempts(run_id,status,role,started_at,finished_at)
            VALUES(?1,'completed',?2,datetime(?3,'unixepoch'),datetime(?3+?4,'unixepoch'))",
                (id, role, START + offset, duration),
            )?;
            let attempt = db.last_insert_rowid();
            db.execute(
                "INSERT INTO attempt_usage(attempt_id,project,input_tokens,output_tokens,cost_usd)
            VALUES(?1,'here',2,1,?2)",
                (attempt, cost),
            )?;
            db.execute(
                "INSERT INTO attempt_models VALUES(?1,?2,'v','unknown','reported','unknown','v')",
                (attempt, provider),
            )?;
        }
        for (position, name, offset) in [(1, "baseline_started", -10), (2, "baseline_finished", -7)]
        {
            db.execute("INSERT INTO initial_waits(run_id,position,summary,observed_at) VALUES(?1,?2,'test',datetime(?3,'unixepoch'))",(id,position,START+offset))?;
            db.execute(
                "INSERT INTO initial_steps(run_id,position,name) VALUES(?1,?2,?3)",
                (id, position, name),
            )?;
        }
        for (name, offset) in [("gate_started", 80), ("gate_finished", 82)] {
            db.execute("INSERT INTO attempt_events(attempt_id,name,observed_at) VALUES(?1,?2,datetime(?3,'unixepoch'))",(4*id-3,name,START+offset))?;
            db.execute(
                "INSERT INTO event_details(event_id,summary) VALUES(?1,'check')",
                [db.last_insert_rowid()],
            )?;
        }
    }
    Ok((dir, store))
}

fn target() -> Target {
    Target {
        workflow: "feature.v1".into(),
        digest: "hash".into(),
        project: Some("here".into()),
        models: BTreeMap::from([
            ("implement".into(), Selection::new("codex", None)),
            ("review".into(), Selection::new("claude", None)),
        ]),
    }
}

fn preview(store: &Store, limits: &str) -> Result<Value> {
    let limits = serde_json::from_str(limits)?;
    Ok(calculate(
        &store.connection,
        START + 200,
        &target(),
        &limits,
        &Registry::default(),
    )?)
}

#[test]
fn sample_filters_mixed_models_workflows_and_statuses_and_falls_back() -> Result<()> {
    let (_dir, store) = fixture(10)?;
    let db = &store.connection;
    db.execute_batch(r#"UPDATE runs SET status='failed' WHERE id=6;
      UPDATE runs SET status='cancelled' WHERE id=7;
      UPDATE attempt_models SET requested_model='different' WHERE attempt_id=29 OR attempt_id IN (33,36);
      UPDATE run_checkpoints SET inputs='{"workflow definition":"{\"id\":\"other\"}"}' WHERE run_id=10;
      UPDATE attempt_usage SET project='away' WHERE attempt_id BETWEEN 17 AND 20;"#)?;
    let answer = preview(&store, "{}")?;
    assert_eq!(answer["basis"]["projects"], "all");
    assert_eq!(answer["basis"]["runs"], 5);
    assert_eq!(
        answer["basis"]["left_out"],
        json!({"failed":1,"stopped_early":1})
    );
    assert_eq!(
        answer["active_seconds"],
        json!({"low":29,"typical":31,"high":33,"runs":5})
    );
    assert_eq!(answer["provider_seconds"]["low"], 29);
    assert_eq!(answer["tokens"]["low"], 12);
    assert_eq!(answer["cost_usd"]["high"], 0.3);
    assert_eq!(answer["cost_usd"]["complete"], false);
    assert_eq!(answer["roles"].as_array().unwrap().len(), 2);
    assert!(answer["roles"][0]["cost_usd"].is_null());
    assert_eq!(
        answer["roles"][0]["reason"],
        "No call in this role reported a cost."
    );
    assert_eq!(answer["roles"][1]["cost_usd"]["runs"], 5);
    db.execute_batch(
        "UPDATE attempt_usage SET cost_usd=NULL WHERE attempt_id=2;
        DELETE FROM initial_steps WHERE run_id=2 AND position=2;",
    )?;
    let partial = preview(&store, "{}")?;
    assert!(partial["roles"][1]["cost_usd"].is_null());
    assert_eq!(
        partial["roles"][1]["reason"],
        "Fewer than five runs have complete costs for this role."
    );
    assert!(partial["cost_usd"].is_null() && partial["active_seconds"].is_null());
    assert_eq!(partial["provider_seconds"]["runs"], 5);
    db.execute("UPDATE runs SET status='implementing' WHERE id=5", [])?;
    let few = preview(&store, "{}")?;
    assert_eq!(few["known"], false);
    assert!(few["active_seconds"].is_null());
    assert_eq!(few["basis"]["runs"], 4);
    Ok(())
}

#[test]
fn only_not_reproduced_can_skip_review_and_its_cost_is_positive_zero() -> Result<()> {
    let (_dir, store) = fixture(5)?;
    let db = &store.connection;
    db.execute_batch(
        "UPDATE attempts SET status='not_started' WHERE id % 4 != 1;
         UPDATE attempt_usage SET cost_usd=0.1;
         UPDATE runs SET status='not_reproduced' WHERE id<5;",
    )?;
    assert_eq!(preview(&store, "{}")?["basis"]["runs"], 4);
    db.execute("UPDATE runs SET status='not_reproduced' WHERE id=5", [])?;
    let answer = preview(&store, "{}")?;
    assert_eq!(answer["basis"]["runs"], 5);
    assert_eq!(answer["roles"][1]["role"], "review");
    assert_eq!(answer["roles"][1]["cost_usd"]["typical"], 0.0);
    assert_eq!(answer["cost_usd"]["complete"], true);
    assert_eq!(answer["cost_usd"]["typical"], 0.1);
    assert!(!serde_json::to_string(&answer)?.contains("-0.0"));
    assert_eq!(serde_json::to_string(&money(-0.0))?, "0.0");
    Ok(())
}

#[test]
fn percentiles_limits_and_daily_balance() -> Result<()> {
    let (_dir, store) = fixture(20)?;
    let result = preview(
        &store,
        r#"{"run":{"wall_seconds":35,"tokens":13,"cost_usd":0.1},
      "day":{"tokens":245,"cost_usd":20},"issue":{"attempts":1}}"#,
    )?;
    assert_eq!(result["basis"]["projects"], "same");
    assert_eq!(
        result["provider_seconds"],
        json!({"low":30,"typical":38,"high":46,"runs":20})
    );
    let warnings = result["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 3);
    assert!(
        warnings
            .iter()
            .any(|w| w["metric"] == "wall_seconds" && w["level"] == "may_exceed")
    );
    assert!(warnings.iter().any(|w| w["metric"] == "cost_usd"
        && w["level"] == "above"
        && w["text"].as_str().unwrap().contains("known")));
    assert!(
        warnings
            .iter()
            .any(|w| w["scope"] == "day" && w["left"] == 5)
    );
    assert_eq!(result["not_compared"].as_array().unwrap().len(), 2);
    Ok(())
}

#[test]
fn remaining_subtracts_active_work_at_the_same_group() -> Result<()> {
    let (_dir, store) = fixture(6)?;
    let db = &store.connection;
    db.execute("UPDATE runs SET status='implementing' WHERE id=6", [])?;
    db.execute(
        "UPDATE attempts SET status='running',finished_at=NULL WHERE id=24",
        [],
    )?;
    let current = || -> Result<Value> {
        let history = History::load(db)?;
        Ok(history.remaining(6, RunStatus::Implementing, START + 155, None))
    };
    let second = current()?;
    assert_eq!(second["step"]["number"], 2);
    assert_eq!(second["seconds"]["low"], 3);
    db.execute_batch(
        "DELETE FROM attempt_models WHERE attempt_id=24;
      DELETE FROM attempt_usage WHERE attempt_id=24; DELETE FROM attempts WHERE id=24;",
    )?;
    let parallel = current()?;
    assert_eq!(parallel["step"]["number"], 1);
    assert_eq!(parallel["step"]["active_seconds"], 15);
    assert_eq!(parallel["seconds"]["low"], 8);
    db.execute_batch(
        "DELETE FROM attempt_models WHERE attempt_id>=22;
      DELETE FROM attempt_usage WHERE attempt_id>=22; DELETE FROM attempts WHERE id>=22;
      UPDATE attempts SET status='running',finished_at=NULL WHERE id=21;
      INSERT INTO attempt_timeouts VALUES(21,4);",
    )?;
    let first = current()?;
    assert_eq!(first["step"]["active_seconds"], 6);
    assert_eq!(first["seconds"]["low"], 20);
    assert!(first["basis"]["models"].get("review").is_none());
    db.execute("UPDATE attempt_timeouts SET timeout_seconds=150", [])?;
    assert!(current()?["reason"].as_str().unwrap().contains("slower"));
    let history = History::load(db)?;
    let released = history.remaining(6, RunStatus::Registered, START + 155, Some(&target()));
    assert_eq!(released["state"], "not_started");
    assert_eq!(released["seconds"]["low"], 29);
    for (status, state) in [
        (RunStatus::NeedsInput, "waiting"),
        (RunStatus::GateHeld, "waiting"),
        (RunStatus::TrackerHeld, "waiting"),
        (RunStatus::Interrupted, "waiting"),
        (RunStatus::ReportReady, "waiting"),
        (RunStatus::ChangesRequired, "waiting"),
        (RunStatus::AwaitingApproval, "waiting"),
        (RunStatus::Approved, "finished"),
        (RunStatus::Failed, "finished"),
        (RunStatus::Recovered, "finished"),
        (RunStatus::NotReproduced, "finished"),
        (RunStatus::Cancelled, "finished"),
    ] {
        let rest = history.remaining(6, status, START + 155, None);
        assert_eq!(rest["state"], state);
        assert!(rest["seconds"].is_null());
    }
    Ok(())
}

#[test]
fn reports_use_saved_digest_and_both_agent_assignments() -> Result<()> {
    let (_dir, store) = fixture(5)?;
    let db = &store.connection;
    db.execute_batch(r#"DELETE FROM run_checkpoints;
        UPDATE runs SET status='report_ready';
        INSERT INTO local_reports(run_id,source,document) SELECT id,'source','{"workflow":"hash"}' FROM runs;
        INSERT INTO attempt_events(attempt_id,name) SELECT id,'agent' FROM attempts;
        INSERT INTO event_details(event_id,summary) SELECT e.id,json_object('id',
        CASE WHEN a.role='implement' THEN 'lead-architect' ELSE 'architecture-critic' END)
        FROM attempt_events e JOIN attempts a ON e.attempt_id=a.id WHERE e.name='agent';
        UPDATE attempts SET role='report';"#)?;
    let answer = preview(&store, "{}")?;
    assert_eq!(answer["known"], true);
    assert_eq!(answer["roles"].as_array().unwrap().len(), 3);
    assert_eq!(answer["roles"][2]["role"], "report");
    db.execute("UPDATE local_reports SET document='{}' WHERE run_id=1", [])?;
    assert_eq!(preview(&store, "{}")?["known"], false);
    Ok(())
}

#[test]
fn latest_fifty_and_complete_costs_only() -> Result<()> {
    let (_dir, store) = fixture(52)?;
    let db = &store.connection;
    db.execute_batch(
        "UPDATE attempt_usage SET cost_usd=0.01 WHERE cost_usd IS NULL;
      UPDATE attempt_usage SET cost_usd=NULL WHERE attempt_id=12;
      UPDATE attempts SET finished_at=NULL WHERE id=13;",
    )?;
    let value = preview(&store, "{}")?;
    assert_eq!(value["basis"]["oldest_run"], 3);
    assert_eq!(value["basis"]["newest_run"], 52);
    assert_eq!(value["tokens"]["runs"], 50);
    assert_eq!(value["provider_seconds"]["runs"], 49);
    assert_eq!(value["active_seconds"]["runs"], 49);
    assert_eq!(value["cost_usd"]["runs"], 49);
    assert_eq!(value["cost_usd"]["complete"], true);
    assert_eq!(value["cost_usd"]["typical"], 0.32);
    Ok(())
}

#[test]
fn preview_and_remaining_do_not_change_the_audit_or_the_plan() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state"))?;
    let id = store
        .register(crate::run::TaskRef::new("tasks".into(), 1.try_into()?)?)?
        .id;
    let snapshot = store.audit(id)?;
    let before = json!(snapshot);
    let bytes = br#"{"version":1,"write_paths":["src"],"attempts":1,"timeout_seconds":20,
      "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]}"#;
    let registry = Registry::default();
    let (plan, selection) = crate::workflow::definition::preview_with_target(
        bytes,
        None,
        &[],
        &registry,
        &[],
        (None, false),
        (dir.path(), "HEAD"),
    )?;
    let target = selection.unwrap();
    assert_eq!(plan, json!(crate::workflow::Policy::decode(bytes)?.plan()));
    let estimate = target.estimate(Ok(&store), &Limits::new(), &registry);
    assert_eq!(estimate["known"], false);
    let remaining = rest::Remaining::load(&store).for_run(&snapshot.run, || Some(target));
    assert_eq!(remaining["state"], "not_started");
    assert_eq!(before, json!(store.audit(id)?));
    Ok(())
}

#[test]
fn open_gate_and_owner_plan_decision() -> Result<()> {
    let (_dir, store) = fixture(6)?;
    let db = &store.connection;
    db.execute_batch("UPDATE runs SET status='checking' WHERE id=6;
        INSERT INTO attempt_events(attempt_id,name,observed_at) VALUES(24,'gate_started',datetime(1000000160,'unixepoch'));
        INSERT INTO event_details(event_id,summary) VALUES(last_insert_rowid(),'check');
        INSERT INTO attempt_events(attempt_id,name,observed_at) VALUES(1,'gate_finished',datetime(1000000090,'unixepoch'));
        INSERT INTO event_details(event_id,summary) VALUES(last_insert_rowid(),'previous (reused)');")?;
    let history = History::load(db)?;
    let running = history.remaining(6, RunStatus::Checking, START + 163, None);
    assert_eq!(running["step"]["active_seconds"], 11);
    assert_eq!(running["basis"]["runs"], 5);
    assert!(running["reason"].as_str().unwrap().contains("slower"));
    db.execute_batch("INSERT INTO technical_plans(run_id,attempt_id,base,policy,context_hash,document,digest,decision)
        VALUES(6,24,'base','policy','context','{}','digest','pending');")?;
    let held = History::load(db)?.remaining(6, RunStatus::GateHeld, START + 164, None);
    assert_eq!(held["state"], "waiting");
    assert!(held["reason"].as_str().unwrap().contains("plan"));
    Ok(())
}

#[test]
fn one_snapshot_spans_audits_while_another_connection_writes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let writer = Store::open_for_write(&path)?;
    let mode: String = writer
        .connection
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    assert_eq!(mode, "wal");
    let id = writer
        .register(crate::run::TaskRef::new("tasks".into(), 1.try_into()?)?)?
        .id;
    let reader = Store::open_for_read(&path)?;
    reader.read_snapshot(|| {
        assert_eq!(reader.audit(id)?.run.status.as_str(), "registered");
        writer
            .connection
            .execute("UPDATE runs SET status='failed'", [])?;
        assert_eq!(reader.audit(id)?.run.status.as_str(), "registered");
        Ok(())
    })?;
    assert_eq!(reader.audit(id)?.run.status.as_str(), "failed");
    Ok(())
}

#[test]
fn lifted_estimate_uses_only_complete_tails() -> Result<()> {
    use crate::workflow::LimitStep;
    let (_dir, store) = fixture(6)?;
    let db = &store.connection;
    db.execute("UPDATE runs SET status='gate_held' WHERE id=6", [])?;
    let bad = rest::Remaining::load(&store).after_limit(6, &target(), Some((LimitStep::Review, 1)));
    assert!(bad.contains("recorded calls"));
    db.execute("INSERT INTO runs VALUES(7,'tasks',7,'gate_held')", [])?;
    db.execute(
        "INSERT INTO attempts(run_id,status,role) VALUES(7,'completed','implement')",
        [],
    )?;
    let estimate =
        || rest::Remaining::load(&store).after_limit(7, &target(), Some((LimitStep::Review, 1)));
    assert!(estimate().contains("remaining cost is unknown"));
    db.execute(
        "UPDATE attempt_usage SET cost_usd=0.2+0.1*(attempt_id/4) WHERE attempt_id%4=0",
        [],
    )?;
    let full = rest::Remaining::load(&store).after_limit(7, &target(), None);
    assert!(
        full.contains("typically 31 seconds, from 29 seconds to 33 seconds")
            && full.contains("12 tokens")
            && full.contains("remaining cost is unknown"),
        "{full}"
    );
    let text = estimate();
    for part in [
        "23 seconds",
        "9 tokens",
        "typically $0.80, from $0.60 to $1.00, in 5 earlier runs",
    ] {
        assert!(text.contains(part), "{text}");
    }
    db.execute("UPDATE attempt_usage SET cost_usd=0.001", [])?;
    db.execute(
        "UPDATE attempts SET finished_at=datetime(started_at,'+165 seconds') WHERE id%4=0",
        [],
    )?;
    let small = estimate();
    assert!(small.contains("typically less than $0.01"), "{small}");
    assert!(small.contains("typically 3 minutes"), "{small}");
    db.execute(
        "UPDATE attempt_usage SET cost_usd=NULL WHERE attempt_id=2",
        [],
    )?;
    assert!(estimate().contains("remaining cost is unknown"));
    Ok(())
}
