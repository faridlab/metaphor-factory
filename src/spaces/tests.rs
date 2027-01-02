use super::*;
use crate::store::{HOTFIX_VERSION, SCHEMA_VERSION, schema_version};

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
    let count = || -> Result<_> { Ok(overview(Some(&store), None)?.unassigned.runs_moving) };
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
    let view = overview(Some(&store), None)?;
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
    assert_eq!(
        overview(Some(&store), None)?.workspaces[0]
            .counts
            .runs_moving,
        Some(0)
    );
    Ok(())
}
