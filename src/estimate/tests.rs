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
