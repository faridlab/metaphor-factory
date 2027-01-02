use super::*;
use crate::run::RunStatus;
use crate::store::{
    PRESENCE_VERSION, SCHEMA_VERSION, STOP_VERSION, SWITCH_VERSION, Store, schema_version,
};
use anyhow::Result;
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

fn sample() -> Entry {
    Entry::factory("branch-push", "factory")
}

#[test]
fn documented_hash() {
    let row = Row {
        seq: 1,
        at: 1_700_000_000,
        actor: "factory".into(),
        action: "history-started".into(),
        target: "factory".into(),
        decision: "recorded".into(),
        reason: "new-database".into(),
        policy: None,
        details: None,
        previous: ZERO.into(),
        hash: String::new(),
    };
    assert_eq!(
        row.digest(),
        "4375abd4451d6c50e236737c32c1101ed0c9574ed6a90bff0057ac4ed3ef7c2c"
    );
}

#[test]
fn migration_and_old_reader() -> Result<()> {
    for version in [PRESENCE_VERSION, SWITCH_VERSION, STOP_VERSION] {
        let root = tempfile::tempdir()?;
        let file = root.path().join("runs.db");
        let Store { connection: db, .. } = Store::open_for_write(&file)?;
        assert_eq!(latest(&db)?.seq, 1);
        assert_eq!(latest(&db)?.reason, "new-database");
        db.execute_batch(
            "INSERT INTO runs VALUES(1,'tracker',1,'failed');
            DROP TABLE history_details; DROP TABLE history_entries; DROP TABLE history_refusals;",
        )?;
        if version < STOP_VERSION {
            db.execute_batch("DROP TRIGGER clear_run_stop; DROP TABLE run_stops")?;
        } else {
            db.execute_batch(
                "INSERT INTO run_stops(run_id,code,reason) VALUES(1,'gate','A required gate failed.')",
            )?;
        }
        if version < SWITCH_VERSION {
            db.execute_batch("DROP TABLE provider_switches")?;
        } else {
            db.execute_batch(
                "INSERT INTO provider_switches(run_id,role,from_provider,to_provider,reason)
                 VALUES(1,'implement','writer','next-writer','unavailable')",
            )?;
        }
        db.pragma_update(None, "user_version", version)?;
        assert!(
            verify(&file, &[])
                .unwrap_err()
                .to_string()
                .contains("history")
        );
        failed_command(&file, "cancel", None, &anyhow::anyhow!("unavailable"));
        assert_eq!(schema_version(&db)?, version);
        Store::open_for_write(&file)?;
        assert_eq!(schema_version(&db)?, SCHEMA_VERSION);
        assert_eq!(latest(&db)?.reason, "earlier-actions-not-covered");
        // Earlier switches stay in their own table. They do not become entries.
        assert_eq!(verify(&file, &[])?["entries"], 1);
        for (table, introduced) in [
            ("provider_switches", SWITCH_VERSION),
            ("run_stops", STOP_VERSION),
        ] {
            let rows: u32 =
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
            assert_eq!(rows, u32::from(version >= introduced), "{version} {table}");
        }
    }
    Ok(())
}

#[test]
fn stop_reasons_and_entries_share_transactions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("factory.sqlite3");
    let store = Store::open_for_write(&file)?;
    let id = store
        .register(crate::run::TaskRef::new("example".into(), 1.try_into()?)?)?
        .id;
    let db = &store.connection;
    let codes = || -> Result<Vec<String>> {
        Ok(db
            .prepare("SELECT code FROM run_stops")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let tx = immediate(db)?;
    append(&tx, &sample())?;
    store.stop_cancelled(id, RunStatus::Cancelled)?;
    tx.rollback()?;
    assert_eq!(codes()?.len(), 0);
    assert_eq!(latest(db)?.seq, 1);
    let tx = immediate(db)?;
    store.stop_cancelled(id, RunStatus::Interrupted)?;
    append(&tx, &sample())?;
    tx.commit()?;
    assert_eq!(codes()?.len(), 1);
    assert_eq!(latest(db)?.seq, 2);
    db.execute(
        "INSERT INTO attempts(run_id,status,role) VALUES(?,'running','implement')",
        [id.get()],
    )?;
    // Recovery updates attempts and the run in its own transactions between two entries.
    store.confirm_stopped(id)?;
    assert_eq!(codes()?.len(), 0);
    assert_eq!(latest(db)?.seq, 4);
    assert_eq!(latest(db)?.decision, "succeeded");
    assert_eq!(verify(&file, &[])?["state"], "intact");
    Ok(())
}

const DROP: &str = "DROP TRIGGER history_no_update; DROP TRIGGER history_no_delete;
    DROP TRIGGER history_append; DROP TRIGGER details_no_delete; DROP TRIGGER details_update;";

#[test]
fn protects_rows_and_reports_the_first_damage() -> Result<()> {
    let root = tempfile::tempdir()?;
    let original = root.path().join("original");
    let copy = root.path().join("copy");
    let store = Store::open_for_write(&original)?;
    let db = &store.connection;
    append(db, &sample())?;
    append(db, &sample().details(json!({"text":"private"})))?;
    append(db, &sample())?;
    for sql in [
        "INSERT OR REPLACE INTO history_entries SELECT * FROM history_entries WHERE seq=2",
        "INSERT OR REPLACE INTO history_entries SELECT 5,at,actor,action,target,decision,reason,policy,details,hash,hash FROM history_entries WHERE seq=4",
        "UPDATE history_entries SET at=0",
        "DELETE FROM history_entries",
        "DELETE FROM history_details",
        "UPDATE history_details SET document=NULL",
        "INSERT OR REPLACE INTO history_details VALUES(3,NULL,'{}',NULL)",
    ] {
        assert!(db.execute(sql, []).is_err(), "{sql}");
    }
    let end = latest(db)?;
    let reference = format!("{}:{}", end.seq, end.hash);
    drop(store);
    for field in [
        "seq=8",
        "at=1",
        "actor='operator'",
        "action='test'",
        "target='queue'",
        "decision='failed'",
        "reason='other'",
        "policy='a'",
        "details='a'",
        "previous='a'",
        "hash='a'",
    ] {
        damaged(
            &original,
            &copy,
            &format!("UPDATE history_entries SET {field} WHERE seq=2"),
            2,
        )?;
    }
    for (sql,seq) in [
        ("DELETE FROM history_entries WHERE seq=2",2),
        ("UPDATE history_entries SET seq=5 WHERE seq=4; UPDATE history_entries SET seq=4 WHERE seq=3;
          INSERT INTO history_entries SELECT 3,at,actor,action,target,decision,reason,policy,NULL,previous,'extra' FROM history_entries WHERE seq=2",3),
        ("UPDATE history_entries SET seq=-2 WHERE seq=2; UPDATE history_entries SET seq=2 WHERE seq=3;
          UPDATE history_entries SET seq=3 WHERE seq=-2",2),
        ("UPDATE history_details SET document='{}'",3),
        ("DELETE FROM history_details",3),
    ] {
        damaged(&original,&copy,sql,seq)?;
    }
    std::fs::copy(&original, &copy)?;
    let conn = Connection::open(&copy)?;
    conn.execute_batch(DROP)?;
    conn.execute("DELETE FROM history_entries WHERE seq=4", [])?;
    assert_eq!(verify(&copy, &[])?["state"], "intact");
    let result = verify(&copy, &[reference])?;
    assert_eq!(result["state"], "cut");
    assert_eq!(result["first_wrong"]["seq"], 4);
    conn.execute("UPDATE history_entries SET at=0 WHERE seq=2", [])?;
    let changed = conn.query_row("SELECT * FROM history_entries WHERE seq=2", [], Row::read)?;
    conn.execute(
        "UPDATE history_entries SET hash=? WHERE seq=2",
        [changed.digest()],
    )?;
    assert_eq!(verify(&copy, &[])?["first_wrong"]["seq"], 3);
    Ok(())
}

fn damaged(source: &Path, copy: &Path, sql: &str, seq: i64) -> Result<()> {
    std::fs::copy(source, copy)?;
    let db = Connection::open(copy)?;
    db.execute_batch("PRAGMA foreign_keys=OFF;")?;
    db.execute_batch(DROP)?;
    db.execute_batch(sql)?;
    let result = verify(copy, &[])?;
    assert_eq!(result["state"], "changed", "{sql}");
    assert_eq!(result["first_wrong"]["seq"], seq, "{sql}");
    Ok(())
}

#[test]
fn rollback_and_fail_closed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("runs.db");
    let store = Store::open_for_write(&file)?;
    let db = &store.connection;
    let tx = db.unchecked_transaction()?;
    tx.execute("INSERT INTO runs VALUES(1,'tracker',1,'registered')", [])?;
    append(&tx, &sample())?;
    tx.rollback()?;
    assert_eq!(latest(db)?.seq, 1);
    assert_eq!(
        db.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0))?,
        0
    );
    db.execute_batch("CREATE TRIGGER deny BEFORE INSERT ON history_entries BEGIN SELECT RAISE(ABORT,'full'); END;")?;
    let result: rusqlite::Result<()> = effect(db, &sample(), || panic!("push ran"));
    assert!(result.is_err());
    assert!(store.stop_queue("operator", false).is_err());
    assert!(!store.queue_stopped()?);
    Ok(())
}

#[test]
fn queue_changes_and_recovery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("factory.sqlite3");
    let store = Store::open_for_write(&file)?;
    let id = store
        .register(crate::run::TaskRef::new("example".into(), 1.try_into()?)?)?
        .id;
    store.enqueue_run(id, "00000000000000000000000001", "request")?;
    for paused in [true, true, false, false] {
        store.set_queue_paused(id, paused)?;
    }
    let lease = store.lock_workflow(id)?;
    store.dispatch_queued(id)?;
    store.request_cancel(id, "operator")?;
    store.request_cancel(id, "operator")?;
    drop(lease);
    store.confirm_stopped(id)?;
    let mut query = store
        .connection
        .prepare("SELECT action,decision FROM history_entries WHERE seq>1 ORDER BY seq")?;
    let actions = query
        .query_map([], |row| {
            Ok(format!(
                "{} {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        actions,
        [
            "queue-pause recorded",
            "queue-resume recorded",
            "cancel recorded",
            "recover started",
            "recover succeeded"
        ]
    );
    assert_eq!(verify(&file, &[])?["state"], "intact");
    Ok(())
}

#[test]
fn pending_stop_precedes_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("factory.sqlite3");
    let store = Store::open_for_write(&file)?;
    let tx = immediate(&store.connection)?;
    crate::safety::stop(root.path(), "storage low")?;
    tx.rollback()?;
    assert_eq!(latest(&store.connection)?.seq, 1);
    restart(root.path(), "operator")?;
    assert_eq!(latest(&store.connection)?.action, "start-all");
    let previous: String =
        store
            .connection
            .query_row("SELECT action FROM history_entries WHERE seq=2", [], |r| {
                r.get(0)
            })?;
    assert_eq!(previous, "stop-all");
    assert_eq!(
        crate::safety::reason(root.path()).as_deref(),
        Some("storage low")
    );
    assert_eq!(verify(&file, &[])?["entries"], 3);
    Ok(())
}

#[test]
fn child_writer() -> Result<()> {
    let Some(file) = std::env::var_os("HISTORY_TEST_DB") else {
        return Ok(());
    };
    let store = Store::open_for_write(Path::new(&file))?;
    if let Some(marker) = std::env::var_os("HISTORY_TEST_EFFECT") {
        effect(&store.connection, &sample(), || -> Result<()> {
            std::fs::write(marker, b"done")?;
            std::thread::sleep(Duration::from_secs(30));
            Ok(())
        })?;
    } else {
        for _ in 0..25 {
            append(&store.connection, &sample())?;
        }
    }
    Ok(())
}

fn child(file: &Path) -> Result<Command> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["--exact", "history::tests::child_writer"])
        .env("HISTORY_TEST_DB", file);
    Ok(cmd)
}

#[test]
fn killed_between_effect_and_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("runs.db");
    let marker = root.path().join("done");
    let mut process = child(&file)?.env("HISTORY_TEST_EFFECT", &marker).spawn()?;
    for _ in 0..500 {
        if marker.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    process.kill()?;
    process.wait()?;
    assert!(marker.exists());
    let result = verify(&file, &[])?;
    assert_eq!(result["state"], "intact");
    assert_eq!(result["unfinished"][0]["problem"], "result unknown");
    Ok(())
}

#[test]
fn concurrent_processes_and_deferred_reader() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("runs.db");
    let store = Store::open_for_write(&file)?;
    let mut writers = Vec::new();
    for _ in 0..4 {
        writers.push(child(&file)?.spawn()?);
    }
    for mut writer in writers {
        assert!(writer.wait()?.success());
    }
    let reader = store.connection.unchecked_transaction()?;
    assert_eq!(latest(&reader)?.seq, 101);
    let other = Connection::open(&file)?;
    let tx = immediate(&other)?;
    append(&tx, &sample())?;
    assert!(append(&reader, &sample()).is_err());
    reader.rollback()?;
    tx.commit()?;
    let result = verify(&file, &[])?;
    assert_eq!(result["entries"], 102);
    assert_eq!(result["state"], "intact");
    Ok(())
}

#[test]
fn bounded_refusals() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("runs.db");
    let store = Store::open_for_write(&file)?;
    let db = &store.connection;
    for _ in 0..1000 {
        refusal(db, &sample(), Some("confirmation"))?;
    }
    assert_eq!(latest(db)?.seq, 11);
    assert_eq!(verify(&file, &[])?["unwritten_refusals"][0]["count"], 990);
    refusal(db, &Entry::factory("other", "factory"), None)?;
    assert_eq!(latest(db)?.seq, 12);
    append(db, &sample())?;
    assert_eq!(latest(db)?.seq, 14);
    assert_eq!(
        db.query_row("SELECT target FROM history_entries WHERE seq=13", [], |r| r
            .get::<_, String>(0))?,
        "refusals:990"
    );
    assert_eq!(verify(&file, &[])?["unwritten_refusals"], json!([]));
    Ok(())
}

#[test]
fn private_export_and_retention() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("runs.db");
    let store = Store::open_for_write(&file)?;
    let db = &store.connection;
    let private_text = "example-operator /tmp/example private-prompt";
    let token = format!("ghp_{}", "A7".repeat(16));
    let sensitive = format!("{private_text} {token}");
    for (project, text) in [("demo/one", sensitive.as_str()), ("demo/two", private_text)] {
        let mut event = sample().details(
            json!({"operator":text,"reason":text,"finding":text,"answer":text,"attempt":1}),
        );
        event.project = Some(project.into());
        append(db, &event)?;
    }
    let private: String = db.query_row(
        "SELECT document FROM history_details WHERE seq=2",
        [],
        |r| r.get(0),
    )?;
    assert!(!private.contains("private-prompt"));
    let fields: Value = serde_json::from_str(&private)?;
    assert_eq!(fields["fields"]["attempt"], 1);
    assert_eq!(fields["salt"].as_array().map(Vec::len), Some(16));
    assert!(fields["note"].is_string());
    let retained: String = db.query_row(
        "SELECT document FROM history_details WHERE seq=3",
        [],
        |row| row.get(0),
    )?;
    assert!(retained.contains(private_text));
    let mut bytes = Vec::new();
    export(&file, &mut bytes)?;
    let output = String::from_utf8(bytes)?;
    for word in sensitive.split_whitespace() {
        assert!(!output.contains(word));
    }
    assert_eq!(output.lines().count(), 3);
    let settings: Retention =
        serde_json::from_value(json!({"details_days":30,"projects":{"demo/one":0}}))?;
    assert_eq!(retain(db, &settings, false)?, 1);
    assert_eq!(latest(db)?.seq, 3);
    assert_eq!(retain(db, &settings, true)?, 1);
    let result = verify(&file, &[])?;
    assert_eq!(result["state"], "intact");
    assert_eq!(result["removed_details"], 1);
    db.execute_batch(DROP)?;
    db.execute(
        "UPDATE history_details SET document=NULL,removed_by=4 WHERE seq=3",
        [],
    )?;
    assert_eq!(verify(&file, &[])?["state"], "changed");
    Ok(())
}

#[test]
fn compares_only_a_complete_reference_suffix() {
    let original = "Approved.";
    let first = format!("{original} History 1:{ZERO}.");
    let retry = format!("{original} History 2:{ZERO}.");
    assert!(same_comment(&first, &retry));
    assert!(same_comment(original, &retry));
    assert!(!same_comment("Approved. History 1:bad.", &retry));
}

#[test]
fn records_only_changed_inputs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("runs.db");
    let store = Store::open_for_write(&file)?;
    let db = &store.connection;
    let id = store
        .register(crate::run::TaskRef::new("example".into(), 1.try_into()?)?)?
        .id;
    let audit = serde_json::to_value(store.audit(id)?)?;
    let config = |value: &str| Configuration::new(Path::new("factory.json"), value.as_bytes());
    for (input, seq) in [("one", 3), ("one", 3), ("two", 5)] {
        observe(db, "demo/project", &digest(input), &config(input), None)?;
        assert_eq!(latest(db)?.seq, seq);
    }
    for (key, seq) in [("first", 6), ("first", 6), ("next", 7)] {
        observe(
            db,
            "demo/project",
            &digest("two"),
            &config("two"),
            Some(&Configuration::new(Path::new("keys.json"), key.as_bytes())),
        )?;
        assert_eq!(latest(db)?.seq, seq);
    }
    let other = Configuration::new(Path::new("other.json"), b"other");
    observe(db, "demo/project", &digest("two"), &other, None)?;
    observe(db, "demo/project", &digest("two"), &config("two"), None)?;
    assert_eq!(latest(db)?.seq, 8);
    append(
        db,
        &Entry::run("cancel", id).details(json!({"operator":"example"})),
    )?;
    assert_eq!(serde_json::to_value(store.audit(id)?)?, audit);
    Ok(())
}

#[test]
#[ignore = "prints disk timings"]
fn cost() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("runs.db"))?;
    let db = &store.connection;
    let tx = immediate(db)?;
    for _ in 0..10_000 {
        append(&tx, &sample())?;
    }
    let start = Instant::now();
    append(&tx, &sample())?;
    eprintln!("inside transaction {:?}", start.elapsed());
    tx.commit()?;
    let start = Instant::now();
    append(db, &sample())?;
    eprintln!("alone {:?}", start.elapsed());
    let start = Instant::now();
    observe(
        db,
        "demo/project",
        ZERO,
        &Configuration::new(Path::new("factory.json"), b"{}"),
        None,
    )?;
    eprintln!("run start {:?}", start.elapsed());
    Ok(())
}

#[test]
fn delivery_refusals_keep_nested_causes() {
    use crate::{
        approval::ApprovalError as Approval, integration::IntegrationError as Delivery,
        store::StoreError,
    };
    for (error, code) in [
        (Delivery::Approval, Some("approval-required")),
        (Delivery::Unpublished, Some("approval-required")),
        (Delivery::Policy, Some("policy")),
        (Delivery::Branch, Some("branch")),
        (Delivery::Remote, Some("remote")),
        (Delivery::Conflict, Some("conflict")),
        (Delivery::Evidence, Some("evidence")),
        (Delivery::InvalidMarker, Some("evidence")),
        (Delivery::ApprovalState(Approval::Stale), Some("stale")),
        (
            Delivery::Store(StoreError::Superseded(2)),
            Some("run-unavailable"),
        ),
        (
            Delivery::ApprovalState(Approval::Store(StoreError::Superseded(2))),
            Some("run-unavailable"),
        ),
        (
            Delivery::ApprovalState(Approval::Presence(Refused::Terminal.into())),
            Some("operator-required"),
        ),
        (Delivery::GitHub, None),
        (Delivery::Io(std::io::Error::other("offline")), None),
    ] {
        let cause = anyhow::Error::new(error).context("delivery");
        assert_eq!(refusals::classify(&cause), code, "{cause:#}");
        let wrapped = Delivery::Retry {
            message: "retry".into(),
            error: cause,
        }
        .into();
        assert_eq!(refusals::classify(&wrapped), code);
        assert_eq!(wrapped.to_string(), "retry");
    }
    let error = Approval::Store(StoreError::Superseded(1)).into();
    assert_eq!(refusals::classify(&error), Some("run-unavailable"));
    let workflow = crate::workflow::WorkflowError::Approval(Approval::Stale).into();
    assert_eq!(refusals::classify(&workflow), Some("stale"));
}

#[test]
fn damage_at_either_end_blocks_appends_but_middle_damage_remains_visible() -> Result<()> {
    for change in [
        "DELETE FROM history_entries",
        "DELETE FROM history_entries WHERE seq=1",
        "UPDATE history_entries SET at=0 WHERE seq=1",
        "UPDATE history_entries SET at=0 WHERE seq=3",
        "UPDATE history_entries SET hash='bad' WHERE seq=3",
    ] {
        let root = tempfile::tempdir()?;
        let store = Store::open_for_write(&root.path().join("runs.db"))?;
        let db = &store.connection;
        append(db, &sample())?;
        append(db, &sample())?;
        db.execute_batch(DROP)?;
        db.execute_batch(change)?;
        let error = append(db, &sample()).unwrap_err().to_string();
        assert!(error.contains("audit verify"), "{change}: {error}");
    }
    let root = tempfile::tempdir()?;
    let file = root.path().join("runs.db");
    let store = Store::open_for_write(&file)?;
    let db = &store.connection;
    append(db, &sample().details(json!({"note":"example"})))?;
    append(db, &sample())?;
    db.execute_batch(DROP)?;
    db.execute_batch("UPDATE history_details SET document='{}' WHERE seq=2")?;
    let retention = serde_json::from_value(json!({"details_days":0}))?;
    let error = retain(db, &retention, true).unwrap_err().to_string();
    assert!(error.contains("audit verify before cleaning"), "{error}");
    db.execute_batch("UPDATE history_entries SET at=0 WHERE seq=2")?;
    append(db, &sample())?;
    assert_eq!(verify(&file, &[])?["first_wrong"]["seq"], 2);
    Ok(())
}

#[test]
fn hidden_verification_errors_distinguish_evidence_from_io() {
    let message = "production approval required";
    let missing: anyhow::Error = Refused::Evidence("missing receipt").into();
    let io: anyhow::Error = std::io::Error::other("disk failure").into();
    for (error, expected) in [(missing, Some("evidence")), (io, None)] {
        let public = verification_error(&error, message);
        assert_eq!(public.to_string(), message);
        assert_eq!(refusals::classify(&public), expected);
    }
}

#[test]
fn requirement_failure_keeps_its_policy_classification() {
    let policy = anyhow::Error::from(Refused::Policy("administrator requirement".into()));
    let public = verification_error(&policy, "missing release");
    assert_eq!(public.to_string(), "administrator requirement");
    let wrapped = anyhow::Error::from(crate::approval::ApprovalError::Presence(public));
    assert_eq!(refusals::classify(&wrapped), Some("policy"));
}

#[test]
fn removal_target_preserves_workspace_totals_after_cleanup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("state");
    let store = Store::open_for_write(&path)?.with_workspace_limits(serde_json::from_value(
        json!({"a_b":{"total":{"attempts":5}},"axb":{"total":{"attempts":5}}}),
    )?);
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('a_b',NULL,0),('axb',NULL,0);
         INSERT INTO runs VALUES(1,'test',1,'failed');
         INSERT INTO attempts(id,run_id,status) VALUES(1,1,'failed'),(2,1,'failed');
         INSERT INTO attempt_usage(attempt_id,project) VALUES(1,'first'),(2,'second');",
    )?;
    let calls = |name: &str| -> Result<Value> {
        let report = serde_json::to_value(store.workspace_usage()?)?;
        Ok(report[name]["total"]["calls"].clone())
    };
    assert_eq!(calls("a_b")?, 0);
    db.execute_batch(
        "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('a_b','one','w','p','/one','first',0);",
    )?;
    assert_eq!(calls("a_b")?, 1);
    db.execute("UPDATE spaces SET root='/moved'", [])?;
    assert_eq!(calls("a_b")?, 1);
    crate::spaces::remove(&store, "a_b/one", true, "operator")?;
    db.execute_batch("INSERT INTO attempts(id,run_id,status,started_at) VALUES(3,1,'failed',datetime('now','+1 hour'));
        INSERT INTO attempt_usage(attempt_id,project) VALUES(3,'first');")?;
    assert_eq!(calls("a_b")?, 1);
    assert_eq!(calls("axb")?, 0);
    let check_export = || -> Result<()> {
        let mut bytes = Vec::new();
        export(&path, &mut bytes)?;
        let exported = String::from_utf8(bytes)?;
        assert!(exported.contains(&format!("space:{}:first", digest("a_b"))));
        assert!(!exported.contains("a_b"));
        assert!(!exported.contains("/moved"));
        Ok(())
    };
    check_export()?;
    retain(
        db,
        &serde_json::from_value(json!({"details_days":0}))?,
        true,
    )?;
    assert_eq!(calls("a_b")?, 1);
    check_export()?;
    assert_eq!(verify(&path, &[])?["state"], "intact");
    let tx = immediate(db)?;
    append(
        &tx,
        &Entry::registry(
            "space-remove",
            json!({"space":{"workspace":"a_b","identity":"second"}}),
        ),
    )?;
    tx.commit()?;
    assert_eq!(calls("a_b")?, 2);
    Ok(())
}
