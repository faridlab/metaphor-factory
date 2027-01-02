use super::*;
use crate::store::{HOTFIX_VERSION, SCHEMA_VERSION, schema_version};

fn view_for(store: &Store) -> Result<Overview> {
    overview(
        Some(store),
        Sources {
            settings: None,
            limits: &store.limits,
            providers: &crate::registry::Registry::default(),
        },
    )
}

#[test]
fn migration_keeps_runs_and_assignment_requires_unanimous_evidence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("factory.sqlite3");
    {
        let store = Store::open_for_write(&path)?;
        store.connection.execute_batch(
            "DROP TABLE space_connections; DROP TABLE spaces; DROP TABLE client_workspaces;
            INSERT INTO runs VALUES(1,'test',1,'registered');",
        )?;
        store
            .connection
            .pragma_update(None, "user_version", HOTFIX_VERSION)?;
    }
    let store = Store::open_for_write(&path)?;
    let db = &store.connection;
    assert_eq!(schema_version(db)?, SCHEMA_VERSION);
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0),('b',NULL,0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('a','one','w','p','/one','first',0),('b','two','w2','p','/two','second',0);
        INSERT INTO queue_entries(run_id,issue_id,request,dispatched) VALUES(1,'test','{}',1);",
    )?;
    let owner = || -> Result<Option<String>> { Ok(overview::assignments(db)?[0].identity.clone()) };
    assert_eq!(owner()?, None);
    db.execute("UPDATE queue_entries SET request=json_object('spec',json_object('target',json_object('workspace','w','project','p')))",[])?;
    assert_eq!(owner()?.as_deref(), Some("first"));
    db.execute_batch(
        "INSERT INTO attempts(id,run_id,status) VALUES(1,1,'failed'),(2,1,'failed');
        INSERT INTO attempt_usage(attempt_id,project) VALUES(1,'first'),(2,'first');",
    )?;
    assert_eq!(owner()?.as_deref(), Some("first"));
    db.execute(
        "UPDATE attempt_usage SET project='second' WHERE attempt_id=1",
        [],
    )?;
    assert_eq!(owner()?, None);
    db.execute("UPDATE attempt_usage SET project='second'", [])?;
    assert_eq!(owner()?, None);
    db.execute("UPDATE queue_entries SET request='{}'", [])?;
    assert_eq!(owner()?.as_deref(), Some("second"));
    db.execute("UPDATE attempt_usage SET project='unknown'", [])?;
    assert_eq!(owner()?, None);
    Ok(())
}

#[test]
fn dispatched_runs_need_a_live_lease() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
    store.connection.execute_batch(
        "INSERT INTO runs VALUES(1,'test',1,'registered');
        INSERT INTO queue_entries(run_id,issue_id,request,dispatched) VALUES(1,'test','{}',1);",
    )?;
    let count = || -> Result<_> { Ok(view_for(&store)?.unassigned.runs_moving) };
    let lease = store.lock_workflow(crate::run::RunId::new(1)?)?;
    assert_eq!(count()?, Some(1));
    drop(lease);
    assert_eq!(count()?, Some(0));
    Ok(())
}

#[test]
fn decisions_follow_spaces_and_held_runs_block_removal() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
    store.connection.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0),('b','Example',0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('a','one','w','one','/one','first',0),('a','two','w','two','/two','second',0),
              ('b','three','w','three','/three','third',0);
        INSERT INTO runs VALUES(1,'test',1,'awaiting_approval'),(2,'test',2,'awaiting_approval'),
        (3,'test',3,'awaiting_approval'),(4,'test',4,'awaiting_approval'),(5,'test',5,'checking');
        INSERT INTO run_controls(run_id,workspace,project) VALUES(1,'w','one'),(2,'w','two'),
            (3,'w','three'),(5,'w','one');",
    )?;
    let lease = store.lock_workflow(crate::run::RunId::new(5)?)?;
    let view = view_for(&store)?;
    assert_eq!(view.workspaces[0].counts.runs_moving, Some(1));
    assert_eq!(view.workspaces[0].counts.decisions_waiting, Some(2));
    assert_eq!(view.workspaces[1].counts.decisions_waiting, Some(1));
    assert_eq!(view.unassigned.decisions_waiting, Some(1));
    assert!(
        remove(&store, "a/one", true, "operator")
            .unwrap_err()
            .to_string()
            .contains('5')
    );
    drop(lease);
    let _waiting = store.lock_workflow(crate::run::RunId::new(1)?)?;
    assert!(
        remove(&store, "a/one", true, "operator")
            .unwrap_err()
            .to_string()
            .contains('1')
    );
    assert_eq!(view_for(&store)?.workspaces[0].counts.runs_moving, Some(0));
    Ok(())
}

#[test]
fn spend_follows_whole_runs_and_reconciles_with_the_local_day() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0),('b',NULL,0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('a','one','w','one','/one','first',0),('a','two','w','two','/two','second',0),
              ('b','three','w','three','/three','third',0);
        INSERT INTO runs VALUES(1,'test',1,'failed'),(2,'test',2,'failed'),(3,'test',3,'failed'),(4,'test',4,'failed');
        INSERT INTO run_controls(run_id,workspace,project) VALUES(4,'w','two');
        INSERT INTO attempts(id,run_id,status) VALUES(1,1,'failed'),(2,2,'running'),(3,3,'failed'),
             (4,4,'failed'),(5,1,'not_started'),(6,4,'failed');
        INSERT INTO attempts(id,run_id,status,started_at) VALUES(7,1,'failed',datetime('now','-2 days'));
        UPDATE attempts SET finished_at=datetime(started_at,'+10 seconds') WHERE status='failed';
        INSERT INTO attempt_usage(attempt_id,project,cost_usd) VALUES
            (1,'first',0.25),(2,'second',NULL),(3,'third',0.5),(4,'first',1.0),(7,'first',2.0);
        INSERT INTO attempt_models VALUES(1,'writer','v','unknown','unknown','unknown','v');
        INSERT INTO provider_waits(provider,since,selection,next_check,seconds) VALUES('claude',0,'{}',0,1);
        INSERT INTO provider_wait_checks(provider,started_at,finished_at,cost_usd)
            VALUES('claude',unixepoch(),unixepoch(),5.0);"
    )?;
    let providers = serde_json::from_value(
        json!([{"id":"writer","adapter":"codex","roles":["implement"],
        "limits":{"project":{"attempts":2,"tokens":100,"wall_seconds":30}}}]),
    )?;
    let limits = serde_json::from_value(json!({"project":{"cost_usd":10.0,"sessions":2}}))?;
    let sources = Sources {
        settings: None,
        limits: &limits,
        providers: &providers,
    };
    let view = serde_json::to_value(overview(Some(&store), sources)?)?;
    let report = crate::spend::report(Some(&store), None, None, &limits, &providers)?;
    let first = &view["workspaces"][0];
    assert_eq!(
        view["separation"]["cost"],
        "counted_per_space_account_shared"
    );
    assert_eq!(
        first["spend_today"],
        json!({"day":report["period"]["value"],"calls":2,"calls_without_cost":1,"cost_usd":0.25})
    );
    assert_eq!(first["spaces"][1]["spend_today"]["cost_usd"], Value::Null);
    assert_eq!(view["unassigned"]["spend_today"]["calls"], 2);
    let totals = || {
        view["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .chain([&view["unassigned"]])
            .map(|group| &group["spend_today"])
    };
    for (field, key) in [
        ("calls", "attempts"),
        ("calls_without_cost", "without_cost"),
    ] {
        assert_eq!(
            totals()
                .map(|row| row[field].as_u64().unwrap())
                .sum::<u64>(),
            report["total"][key]
        );
    }
    assert_eq!(
        json!(
            totals()
                .filter_map(|row| row["cost_usd"].as_f64())
                .sum::<f64>()
        ),
        report["total"]["cost_usd"]
    );
    let caps = &first["limits"];
    assert_eq!(caps["cost_usd"]["used"], json!(3.25));
    assert_eq!(caps["cost_usd"]["limit"], json!(20.0));
    assert_eq!(caps["cost_usd"]["complete"], false);
    assert!(caps["attempts"].is_null());
    assert_eq!(caps["sessions"]["limit"], 4);
    assert_eq!(caps["sessions"]["used"], 1);
    let writer = &caps["providers"][0];
    assert_eq!(writer["provider"], "writer");
    assert_eq!(writer["attempts"]["limit"], 4);
    assert_eq!(writer["attempts"]["used"], 1);
    assert_eq!(writer["wall_seconds"]["limit"], 60);
    assert_eq!(writer["wall_seconds"]["used"], 10);
    assert_eq!(writer["tokens"]["complete"], false);
    assert_eq!(writer["tokens"]["used"], Value::Null);
    Ok(())
}
