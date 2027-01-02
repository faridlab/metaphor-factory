use super::*;
use crate::model_policy::Provider;
use crate::provider::{Activity, Event, Role};
use crate::{claude::Claude, codex::Codex};

#[test]
fn interruption_guidance_requires_a_saved_workflow() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.set_status(id, RunStatus::Interrupted)?;
    assert!(
        store
            .audit(id)?
            .stop
            .unwrap()
            .next_step
            .contains("run recover 1 --confirmed-stopped")
    );
    store.connection.execute(
        "INSERT INTO run_checkpoints(run_id, actor, inputs, request) VALUES (?1, 'fixture', '{}', '{}')",
        [id.get()],
    )?;
    assert!(
        store
            .audit(id)?
            .stop
            .unwrap()
            .next_step
            .contains("run resume 1 --confirmed-stopped")
    );
    Ok(())
}

#[test]
fn lost_claim_blocks_even_a_stored_failure() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?;
    let id = store
        .register(crate::run::TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.enqueue_run(id, "fixture", r#"{"shared":{}}"#)?;
    store.connection.execute(
        "UPDATE queue_entries SET dispatched=1 WHERE run_id=?1",
        [id.get()],
    )?;
    store.set_status(id, RunStatus::TrackerHeld)?;
    store.connection.execute(
        "INSERT INTO held_results(run_id,actor,status) VALUES(?1,'fixture','failed')",
        [id.get()],
    )?;
    assert!(store.pending_failure(id)?);
    assert!(
        store
            .audit(id)?
            .stop
            .unwrap()
            .next_step
            .ends_with("queue work")
    );
    store.record_review_hold(id, Some(crate::queue::QueueHold::DitClaimLost))?;
    assert!(!store.pending_failure(id)?);
    let items = store.queue_items()?;
    assert!(!items[0].pending_failure);
    assert!(
        !items[0]
            .stop
            .as_ref()
            .unwrap()
            .next_step
            .contains("queue work")
    );
    assert!(store.queued_requests()?.is_empty());
    Ok(())
}

#[test]
fn provider_activity_excludes_text_and_arguments() -> anyhow::Result<()> {
    let mut codex = Codex::default();
    let mut claude = Claude::default();
    let command =
        r#"{"type":"item.started","item":{"type":"command_execution","command":"echo secret"}}"#;
    let edit = r#"{"type":"item.completed","item":{
        "type":"file_change","changes":[{"path":"src/main.rs","diff":"secret"}]
    }}"#;
    let read = r#"{"type":"assistant","message":{"content":[
        {"type":"tool_use","name":"Read","input":{"file_path":"notes","other":"secret"}}
    ]}}"#;
    let thought =
        r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"secret"}]}}"#;
    for (event, kind, path) in [
        (codex.decode(command)?, Activity::RunningCommand, None),
        (codex.decode(edit)?, Activity::Editing, Some("src/main.rs")),
        (claude.decode(read)?, Activity::Reading, Some("notes")),
        (claude.decode(thought)?, Activity::Thinking, None),
    ] {
        assert_eq!(
            event,
            Some(Event::Activity {
                kind,
                path: path.map(String::from)
            })
        );
    }
    Ok(())
}

#[test]
fn paths_are_relative_bounded_and_redacted() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let checkout = dir.path().join("repo");
    std::fs::create_dir(&checkout)?;
    std::os::unix::fs::symlink(dir.path(), checkout.join("escape"))?;
    let redactor = Redactor::for_process();
    let summary = |path: &str| file_summary(&checkout, path, &redactor);
    assert_eq!(summary("new/file.rs").as_deref(), Some("new/file.rs"));
    assert_eq!(
        summary(&checkout.join("file.rs").to_string_lossy()).as_deref(),
        Some("file.rs")
    );
    for path in [
        "../bad",
        "/outside",
        "/home/someone/notes.txt",
        "escape/file",
        "bad\nline",
        &"x".repeat(300),
    ] {
        assert_eq!(summary(path), None);
    }
    assert!(
        !summary("src/sk-private-canary")
            .unwrap_or_default()
            .contains("canary")
    );
    Ok(())
}

#[test]
fn migration_reservations_upgrade_without_changing_the_slot_prefix() -> anyhow::Result<()> {
    for version in [19, 20] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.sqlite3");
        let store = Store::open_for_write(&path)?;
        let run = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        let nonce = |db: &Store| {
            db.connection
                .query_row("SELECT nonce FROM slot_store", [], |row| {
                    row.get::<_, String>(0)
                })
        };
        let prefix = nonce(&store)?;
        store
            .connection
            .execute_batch("DROP TABLE overlap_overrides; DROP TABLE overlap_estimates; DROP TABLE migration_databases;")?;
        store
            .connection
            .pragma_update(None, "user_version", version)?;
        drop(store);
        let upgraded = Store::open_for_write(&path)?;
        assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
        upgraded
            .connection
            .prepare("SELECT report FROM overlap_estimates")?;
        upgraded
            .connection
            .prepare("SELECT base,revision,reason FROM overlap_overrides")?;
        assert_eq!(nonce(&upgraded)?, prefix);
        upgraded.ensure_resources_released(run)?;
        upgraded.connection.execute(
            "INSERT INTO migration_databases VALUES (?1,'{}')",
            [run.get()],
        )?;
        assert!(upgraded.ensure_resources_released(run).is_err());
    }
    Ok(())
}

#[test]
fn upgrades_install_limits_slots_dependencies_profiles_and_safety_in_order() -> anyhow::Result<()> {
    for version in 14..=21 {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.sqlite3");
        let store = Store::open_for_write(&path)?;
        let id = store
            .register(TaskRef::new("fixture".into(), 7.try_into()?)?)?
            .id;
        let db = &store.connection;
        assert_eq!(schema_version(db)?, SCHEMA_VERSION);
        db.execute_batch(
            "DROP TABLE run_questions; DROP TABLE change_sizes; DROP TABLE slice_runs; DROP TABLE plan_targets;
                          DROP TABLE run_checkpoints; DROP TABLE technical_plans;",
        )?;
        db.execute_batch("DROP TABLE overlap_overrides; DROP TABLE overlap_estimates; DROP TABLE criterion_gates; DROP TABLE local_reviews;")?;
        if version < 21 {
            db.execute_batch("DROP TABLE migration_databases;")?;
        }
        if version < 20 {
            db.execute_batch(
                "DROP TABLE watchdog_runs; DROP TABLE factory_creations; DROP TABLE held_results;",
            )?;
        }
        if version < 19 {
            db.execute_batch("DROP TABLE attempt_profiles;")?;
        }
        if version < 18 {
            db.execute_batch("DROP TABLE dependency_holds;")?;
        }
        if version < 17 {
            db.execute_batch("DROP TABLE finding_rules; DROP TABLE finding_proposals;")?;
        }
        if version < 16 {
            db.execute_batch(
                "DROP TABLE slot_store; DROP TABLE run_slots;
                 DROP TABLE gate_resources; DROP TABLE initial_waits;",
            )?;
        }
        if version == 14 {
            db.execute_batch(
                "DROP TABLE limit_holds; DROP TABLE limit_notices; DROP TABLE limit_raises;
                 DROP TABLE provider_pauses; DROP TABLE attempt_timeouts;",
            )?;
        } else {
            store.record_limit_hold(id, "provider budget")?;
        }
        db.pragma_update(None, "user_version", version)?;
        drop(store);
        let before = Store::open_for_read(&path)?.audit(id)?;
        let upgraded = Store::open_for_write(&path)?;
        assert_eq!(schema_version(&upgraded.connection)?, super::SCHEMA_VERSION);
        assert!(!upgraded.has_dependency_hold(id)?);
        assert!(!upgraded.held_result(id)?);
        upgraded.created_issue(1)?;
        upgraded
            .connection
            .prepare("SELECT gates FROM criterion_gates")?;
        upgraded
            .connection
            .prepare("SELECT progress, receipts, review_digest FROM run_checkpoints")?;
        upgraded
            .connection
            .prepare("SELECT digest FROM local_reviews")?;
        upgraded
            .connection
            .prepare("SELECT signature FROM watchdog_runs")?;
        upgraded
            .connection
            .prepare("SELECT adapter FROM attempt_profiles")?;
        let after = upgraded.audit(id)?;
        assert!(after.technical_plan.is_none());
        assert_eq!(after.limit_hold, before.limit_hold);
        assert!(after.slot.is_none() && after.held_resources.is_empty());
        upgraded.check_providers_available([Some(Provider::Codex), Some(Provider::Claude)])?;
    }
    Ok(())
}

#[test]
fn upgrading_an_early_slots_store_preserves_its_identity() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    store.connection.execute_batch(
        "DROP TABLE limit_holds; DROP TABLE limit_notices; DROP TABLE limit_raises;
         DROP TABLE provider_pauses; DROP TABLE attempt_timeouts;
         UPDATE slot_store SET nonce='1234567890abcdef12345678';
         PRAGMA user_version = 15;",
    )?;
    drop(store);
    let upgraded = Store::open_for_write(&path)?;
    upgraded.check_providers_available([Some(Provider::Codex), Some(Provider::Claude)])?;
    let nonce: String =
        upgraded
            .connection
            .query_row("SELECT nonce FROM slot_store", [], |row| row.get(0))?;
    assert_eq!(nonce, "1234567890abcdef12345678");
    Ok(())
}

#[test]
fn released_hold_stays_registered_while_cleanup_is_pending() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute(
        "INSERT INTO run_slots VALUES (?1,32000,32000,'{}')",
        [id.get()],
    )?;
    assert!(store.audit(id)?.run.status == RunStatus::Interrupted);
    store.record_limit_hold(id, "provider budget")?;
    store.release_limit(id)?;
    let audit = store.audit(id)?;
    assert!(audit.run.status == RunStatus::Registered);
    assert!(audit.slot.is_some_and(|slot| slot.recovery_required));
    Ok(())
}

#[test]
fn version_nine_history_survives_upgrade() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store.register(TaskRef::new("fixture".into(), 7.try_into()?)?)?;
    store.connection.execute_batch(
        "DROP TRIGGER approval_event;
         DROP TABLE event_details;
         DROP TABLE attempt_usage;
         INSERT INTO attempts(run_id, status, role) VALUES (1, 'completed', 'implement');
         INSERT INTO attempt_events(attempt_id, name) VALUES (1, 'provider_progress');
         PRAGMA user_version = 9;",
    )?;
    drop(store);
    for reader in [Store::open_for_read, Store::open_for_write] {
        let store = reader(&path)?;
        let audit = store.audit(run.id)?;
        assert!(audit.cost.is_none() && audit.token_usage.is_none());
        assert!(audit.attempts[0].usage.is_none());
        let history = store.events_after(run.id, 0)?;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].name, "provider_progress");
        assert_eq!(history[0].stage, "implement");
        assert!(store.events_after(run.id, history[0].id)?.is_empty());
    }
    Ok(())
}

#[test]
fn optional_usage_ignores_unknown_and_invalid_fields() -> anyhow::Result<()> {
    let mut claude = Claude::default();
    let event = claude.decode(r#"{"type":"result","subtype":"error","usage":{"input_tokens":0,"cache_read_input_tokens":2,"output_tokens":-1,"unknown":3},"total_cost_usd":0.125}"#)?;
    let Some(Event::Failed { usage: Some(usage) }) = event else {
        anyhow::bail!("lost failed usage")
    };
    assert!(usage.input_tokens.is_none());
    assert_eq!(usage.cached_input_tokens, Some(2));
    assert!(usage.output_tokens.is_none());
    assert_eq!(usage.cost_usd, Some(0.125));
    assert_eq!(
        claude.decode(r#"{"type":"result","subtype":"error","usage":{"unknown":8}}"#)?,
        Some(Event::Failed { usage: None })
    );

    let mut codex = Codex::default();
    for usage in [
        "null",
        r#"{"input_tokens":9,"reasoning_output_tokens":1,"new":4}"#,
    ] {
        let _ = codex.decode(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ready"}}"#,
        )?;
        let event = codex.decode(&format!(r#"{{"type":"turn.completed","usage":{usage}}}"#))?;
        if usage == "null" {
            assert!(matches!(event, Some(Event::Completed { usage: None, .. })));
        } else {
            let Some(Event::Completed {
                usage: Some(usage), ..
            }) = event
            else {
                anyhow::bail!("lost completed usage")
            };
            assert_eq!(usage.input_tokens, Some(9));
            assert_eq!(usage.reasoning_tokens, Some(1));
            assert!(usage.cached_input_tokens.is_none() && usage.cost_usd.is_none());
        }
    }
    Ok(())
}

struct Offline<'a> {
    decoder: Codex,
    cancel: Option<&'a AtomicBool>,
}

impl Adapter for Offline<'_> {
    fn probe(&self) -> Result<crate::provider::Capabilities, crate::provider::ProviderError> {
        Ok(crate::provider::Capabilities {
            features: crate::provider::Features::default(),
            version: "fixture".into(),
            roles: vec![crate::provider::Role::Implement],
            authentication: crate::provider::AuthStatus::Unknown,
        })
    }

    fn prepare(
        &self,
        _: &Request<'_>,
    ) -> Result<crate::provider::Invocation, crate::provider::ProviderError> {
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            r#"cat >/dev/null
echo '{"type":"thread.started","thread_id":"fixture"}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":3}}'
exit 1"#,
        ]);
        Ok(crate::provider::Invocation {
            command,
            stdin: vec![],
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, crate::provider::ProviderError> {
        let event = self.decoder.decode(line)?;
        if matches!(event, Some(Event::Completed { usage: Some(_), .. }))
            && let Some(cancel) = self.cancel
        {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(event)
    }
}

#[test]
fn reported_usage_survives_exit_failure_and_cancellation() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store.register(TaskRef::new("fixture".into(), 1.try_into()?)?)?;
    let request = Request {
        role: crate::provider::Role::Implement,
        checkout: dir.path(),
        prompt: "",
    };
    let cancel = AtomicBool::new(false);
    for flag in [None, Some(&cancel)] {
        let mut adapter = Offline {
            decoder: Codex::default(),
            cancel: flag,
        };
        assert!(
            store
                .execute(
                    run.id,
                    &mut adapter,
                    &request,
                    Duration::from_secs(120),
                    &cancel
                )
                .is_err()
        );
    }
    let audit = Store::open_for_read(&path)?.audit(run.id)?;
    assert_eq!(audit.attempts[0].status, "failed");
    assert_eq!(audit.attempts[1].status, "cancelled");
    assert_eq!(audit.stop.as_ref().unwrap().code, "cancelled");
    assert_eq!(
        audit.token_usage.and_then(|usage| usage.input_tokens),
        Some(6)
    );
    assert!(audit.cost.is_none());
    Ok(())
}

#[test]
fn bounded_pages_preserve_the_terminal_event_and_gate_names() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store.register(TaskRef::new("fixture".into(), 1.try_into()?)?)?;
    store.connection.execute_batch(
        "INSERT INTO attempts (run_id, status, role) VALUES (1, 'running', 'implement');",
    )?;
    let mut progress = Progress::default();
    let redactor = Redactor::for_process();
    let mut record = |name: &'static str, path: Option<&str>| {
        progress.record(
            &store,
            1,
            &Request {
                role: Role::Implement,
                checkout: dir.path(),
                prompt: "",
            },
            &redactor,
            supervisor::Observation {
                reset: None,
                name,
                path,
                model: None,
                usage: None,
                at_least: 0,
            },
        )
    };
    for _ in 0..300 {
        record("editing", Some("file.rs"))?;
    }
    let first_page = store.events_after(run.id, 0)?;
    assert_eq!(first_page.len(), 1);
    assert_eq!(first_page[0].summary.as_deref(), Some("file.rs"));
    for _ in 0..300 {
        record("thinking", None)?;
        record("running_command", None)?;
    }
    record("provider_completed", None)?;
    store.gate_event(run.id, "gate_started", "lint")?;
    store.gate_event(run.id, "gate_finished", "lint")?;
    let reader = Store::open_for_read(&path)?;
    let mut cursor = first_page[0].id;
    let mut names = Vec::new();
    loop {
        let page = reader.events_after(run.id, cursor)?;
        if page.is_empty() {
            break;
        }
        for event in page {
            assert!(event.id > cursor);
            cursor = event.id;
            names.push(event.name);
        }
    }
    assert_eq!(names.len(), 255);
    assert_eq!(
        &names[252..],
        ["provider_completed", "gate_started", "gate_finished"]
    );
    let tx = store.connection.unchecked_transaction()?;
    for _ in 0..800 {
        append_event(&tx, 1, "gate_started", Some("test"))?;
    }
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM attempt_events", [], |row| row.get(0))?;
    assert_eq!(count, 767);
    Ok(())
}

#[test]
fn usage_groups_distinguish_projects_trackers_and_utc_weeks() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?;
    store.connection.execute_batch(
        "INSERT INTO runs VALUES (1, 'a', 1, 'failed'), (2, 'a', 1, 'cancelled'), (3, 'b', 1, 'failed');
         INSERT INTO attempts(run_id,status,started_at) VALUES
           (1,'failed','2026-12-27 23:59:59'), (2,'cancelled','2026-12-28 00:00:00'),
           (3,'failed','2027-01-01 00:00:00');
         INSERT INTO attempt_usage(attempt_id,project,source,input_tokens) VALUES
           (1,'alpha','reported',2), (2,'alpha','reported',3), (3,'beta',NULL,NULL);")?;
    let totals = serde_json::to_value(store.usage_totals()?)?;
    assert_eq!(totals["run"][1]["token_usage"]["input_tokens"], 3);
    assert_eq!(totals["issue"][0]["key"], "a#1");
    assert_eq!(totals["issue"][0]["token_usage"]["input_tokens"], 5);
    assert_eq!(totals["project"][0]["attempts"], 2);
    assert!(totals["project"][1]["token_usage"].is_null());
    assert_eq!(totals["week"][1]["key"], "2026-12-28");
    assert_eq!(totals["week"][1]["reporting_attempts"], 1);
    assert_eq!(totals["week"][1]["attempts"], 2);
    Ok(())
}

#[test]
fn a_refused_review_creates_no_attempt_and_the_exception_only_applies_to_one_run()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let limits = serde_json::from_str(r#"{"day":{"attempts":1}}"#)?;
    let store = Store::open_for_write(&path)?.with_limits(limits);
    let task = || TaskRef::new("fixture".into(), std::num::NonZeroU32::MIN);
    let id = store.register(task()?)?.id;
    let other = store.register(task()?)?.id;
    let call = |run, role| {
        store.execute(
            run,
            &mut Offline {
                decoder: Codex::default(),
                cancel: None,
            },
            &Request {
                role,
                checkout: dir.path(),
                prompt: "",
            },
            Duration::from_secs(120),
            &AtomicBool::new(false),
        )
    };
    assert!(matches!(
        call(id, Role::Implement),
        Err(StoreError::Execution(_))
    ));
    assert!(matches!(call(id, Role::Review), Err(StoreError::Limit(_))));
    assert_eq!(store.attempts(id)?.len(), 1);
    assert!(store.audit(id)?.limit_hold.is_some());
    assert_eq!(store.queue_decisions()?[0].reason, "limit");
    for (value, reason) in [("1", "no increase"), ("2", " ")] {
        assert!(
            store
                .raise_limit(
                    id,
                    crate::limits::Scope::Day,
                    "attempts",
                    value,
                    "owner",
                    reason
                )
                .is_err()
        );
    }
    store.raise_limit(
        id,
        crate::limits::Scope::Day,
        "attempts",
        "2",
        "owner",
        "allow review",
    )?;
    assert!(store.queue_decisions()?.is_empty());
    assert!(store.audit(id)?.limit_hold.is_none());
    assert!(matches!(
        call(other, Role::Implement),
        Err(StoreError::Limit(_))
    ));
    assert!(store.attempts(other)?.is_empty());
    assert!(matches!(
        call(id, Role::Implement),
        Err(StoreError::Execution(_))
    ));
    assert_eq!(store.audit(id)?.limit_raises.len(), 1);
    Ok(())
}

#[test]
fn parallel_runs_share_the_last_attempt() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let db = Store::open_for_write(&path)?;
    let task = || TaskRef::new("fixture".into(), std::num::NonZeroU32::MIN);
    let ids = [db.register(task()?)?.id, db.register(task()?)?.id];
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        let (barrier, path, dir) = (&barrier, &path, &dir);
        let workers = ids.map(|id| {
            threads.spawn(move || -> anyhow::Result<bool> {
                barrier.wait();
                let db = Store::open_for_write(path)?
                    .with_limits(serde_json::from_str(r#"{"issue":{"attempts":1}}"#)?);
                let outcome = db.execute(
                    id,
                    &mut Offline {
                        decoder: Codex::default(),
                        cancel: None,
                    },
                    &Request {
                        role: crate::provider::Role::Implement,
                        checkout: dir.path(),
                        prompt: "",
                    },
                    Duration::from_secs(120),
                    &AtomicBool::new(false),
                );
                Ok(matches!(outcome, Err(StoreError::Limit(_))))
            })
        });
        let [first, second] = workers.map(|worker| worker.join().expect("worker panicked"));
        assert_ne!(first?, second?);
        anyhow::Ok(())
    })?;
    assert_eq!(db.attempts(ids[0])?.len() + db.attempts(ids[1])?.len(), 1);
    Ok(())
}

#[test]
fn failed_spawn_releases_slot_and_a_rate_rejection_defers_the_next_process() -> anyhow::Result<()> {
    use crate::provider::Invocation;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?.with_limits(serde_json::from_str(
        r#"{"run":{"attempts":1,"cost_usd":10}}"#,
    )?);
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let request = Request {
        role: Role::Implement,
        checkout: dir.path(),
        prompt: "",
    };
    let call = |db: &Store, command| {
        db.execute_prepared(
            &mut Codex::default(),
            Duration::from_secs(120),
            &AtomicBool::new(false),
            PreparedCall {
                id,
                request: &request,
                project: dir.path(),
                selection: None,
                agent: None,
                templates: Vec::new(),
                round: None,
                kind: crate::store::AttemptKind::Role,
                review_pass: None,
                version: "fixture",
                invocation: Ok(Invocation {
                    command,
                    stdin: Vec::new(),
                }),
            },
        )
    };
    assert!(matches!(
        call(
            &store,
            std::process::Command::new(dir.path().join("missing"))
        ),
        Err(StoreError::Execution(ExecutionError::Io(_)))
    ));
    let mut reject = std::process::Command::new("sh");
    reject.args(["-c",r#"echo '{"type":"turn.failed","error":{"code":"rate_limit_exceeded"},"usage":{"input_tokens":9}}'"#]);
    assert!(matches!(
        call(&store, reject),
        Err(StoreError::Paused { .. })
    ));
    let other = Store::open_for_write(&path)?;
    assert!(matches!(
        call(&other, std::process::Command::new("false")),
        Err(StoreError::Paused { .. })
    ));
    let audit = other.audit(id)?;
    assert_eq!(audit.attempts.len(), 2);
    assert_eq!(audit.attempts[0].status, "not_started");
    assert_eq!(
        audit.token_usage.and_then(|usage| usage.input_tokens),
        Some(9)
    );
    assert!(
        audit
            .limit_warning
            .is_some_and(|text| text.contains("cost_usd"))
    );
    Ok(())
}

#[test]
fn provider_profiles_migrate_without_rewriting_legacy_attempts() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store.register(TaskRef::new("fixture".into(), 1.try_into()?)?)?;
    store.connection.execute_batch(
        "DROP TABLE attempt_profiles;
         INSERT INTO attempts(run_id,status,role) VALUES(1,'completed','implement');
         INSERT INTO attempt_models(attempt_id,provider,tool_version,requested_model,effort,prompt_version)
         VALUES(1,'codex','1','legacy','unknown','1');
         PRAGMA user_version=18;",
    )?;
    drop(store);
    for reader in [Store::open_for_read, Store::open_for_write] {
        let store = reader(&path)?;
        let audit = store.audit(run.id)?;
        let attempt = &audit.attempts[0];
        assert_eq!(attempt.provider.as_deref(), Some("codex"));
        assert_eq!(attempt.adapter.as_deref(), Some("codex"));
        assert_eq!(attempt.requested_model.as_deref(), Some("legacy"));
        assert!(attempt.permission_profile.is_none());
        assert_eq!(store.attempts(run.id)?[0].permission_profile, "unknown");
    }
    let store = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&store.connection)?, SCHEMA_VERSION);
    Ok(())
}

#[test]
fn health_upgrade_preserves_version_25_audit() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.sqlite3");
    let db = Store::open_for_write(&path)?;
    let run = db
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    db.connection.execute_batch(
        "DROP TABLE health_runs; DROP TABLE health_weeks; DROP TABLE health_samples; DROP TABLE run_explanations; PRAGMA user_version=25;",
    )?;
    drop(db);
    let before = serde_json::to_value(Store::open_for_read(&path)?.audit(run)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(run)?)?);
    upgraded
        .connection
        .prepare("SELECT revision FROM health_samples")?;
    upgraded
        .connection
        .prepare("SELECT document,choice,merged_at FROM run_explanations")?;
    Ok(())
}

#[test]
fn versions_25_and_28_upgrade_without_losing_runs_or_checkpoints() -> anyhow::Result<()> {
    for version in [25, 28] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.sqlite3");
        let store = Store::open_for_write(&path)?;
        let run = store
            .register(TaskRef::new("fixture".into(), 7.try_into()?)?)?
            .id;
        let db = &store.connection;
        db.execute_batch(
            "DROP TABLE run_questions; DROP TABLE change_sizes; DROP TABLE slice_runs; DROP TABLE plan_targets;",
        )?;
        if version == 25 {
            db.execute_batch("DROP TABLE run_checkpoints;")?;
        } else {
            db.execute("INSERT INTO run_checkpoints(run_id,actor,inputs,request) VALUES(?1,'owner','{}','saved')",
                [run.get()])?;
        }
        db.pragma_update(None, "user_version", version)?;
        drop(store);
        assert!(
            Store::open_for_read(&path)?
                .audit(run)?
                .change_size
                .is_none()
        );
        let upgraded = Store::open_for_write(&path)?;
        assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
        let after = upgraded.audit(run)?;
        assert!(after.change_size.is_none() && after.slice.is_none());
        assert!(after.questions.is_empty() && upgraded.questions(run)?.is_empty());
        upgraded
            .connection
            .prepare("SELECT progress, receipts, review_digest FROM run_checkpoints")?;
        if version == 28 {
            assert_eq!(upgraded.resume_request(run)?, "saved");
        }
    }
    Ok(())
}

#[test]
fn instruction_upgrade_keeps_old_audits_unchanged() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let db = Store::open_for_write(&path)?;
    let run = db
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    db.connection.execute_batch(
        "DROP TABLE instruction_reports; DROP TABLE instruction_decisions; PRAGMA user_version=34;",
    )?;
    drop(db);
    let before = serde_json::to_value(Store::open_for_read(&path)?.audit(run)?)?;
    let db = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&db.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(db.audit(run)?)?);
    db.connection
        .prepare("SELECT conflict FROM instruction_decisions")?;
    Ok(())
}

#[test]
fn local_report_upgrade_preserves_an_ordinary_run() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store
        .connection
        .execute_batch("DROP TABLE local_reports;")?;
    store
        .connection
        .pragma_update(None, "user_version", INSTRUCTIONS_VERSION)?;
    drop(store);
    let before = serde_json::to_value(Store::open_for_read(&path)?.audit(id)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(id)?)?);
    upgraded
        .connection
        .prepare("SELECT document FROM local_reports")?;
    Ok(())
}

#[test]
fn gate_decisions_upgrade_keeps_the_original_audit() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store
        .connection
        .execute_batch("DROP TABLE gate_decisions;")?;
    store
        .connection
        .pragma_update(None, "user_version", REPORTS_VERSION)?;
    drop(store);
    let before = serde_json::to_value(Store::open_for_read(&path)?.audit(id)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(id)?)?);
    Ok(())
}

#[test]
fn rewrite_upgrade_preserves_previous_audit() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute_batch("DROP TABLE rewrite_runs;")?;
    store
        .connection
        .pragma_update(None, "user_version", REPORTS_VERSION)?;
    drop(store);
    let before = serde_json::to_value(Store::open_for_read(&path)?.audit(run)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(run)?)?);
    upgraded
        .connection
        .prepare("SELECT report_id, ids FROM rewrite_runs")?;
    Ok(())
}

#[test]
fn solution_upgrade_preserves_the_previous_audit() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store
        .connection
        .execute_batch("DROP TABLE solution_uses; DROP TABLE solutions;")?;
    store
        .connection
        .pragma_update(None, "user_version", SELECTION_VERSION)?;
    drop(store);
    let previous = serde_json::to_value(Store::open_for_read(&path)?.audit(run)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(previous, serde_json::to_value(upgraded.audit(run)?)?);
    upgraded.connection.prepare(
        "SELECT solution_id FROM solution_uses JOIN solutions ON solutions.id=solution_id",
    )?;
    Ok(())
}

#[test]
fn fault_upgrade_keeps_existing_audits_unchanged() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute_batch(
        "DROP TABLE fault_fixes; DROP TABLE fault_groups; DROP TABLE fault_receipts;",
    )?;
    store
        .connection
        .pragma_update(None, "user_version", SELECTION_VERSION)?;
    drop(store);
    let before = serde_json::to_value(Store::open_for_read(&path)?.audit(id)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(id)?)?);
    Ok(())
}

#[test]
fn upgrade_preserves_unsigned_approvals() -> anyhow::Result<()> {
    for version in [SOLUTIONS_VERSION, RECHECK_VERSION, PRESENCE_VERSION] {
        check_approval_upgrade(version)?;
    }
    Ok(())
}

fn check_approval_upgrade(version: u32) -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    if version < RECHECK_VERSION {
        store
            .connection
            .execute_batch("DROP TABLE integration_rechecks")?;
    }
    if version < PRESENCE_VERSION {
        store
            .connection
            .execute_batch("DROP TABLE approval_proofs")?;
    }
    store.connection.execute_batch("DROP TABLE provider_switches;
        INSERT INTO runs VALUES (1,'fixture',1,'approved');
        INSERT INTO attempts(id,run_id,status,role) VALUES (1,1,'completed','review');
        INSERT INTO approvals(run_id,attempt_id,revision,policy,operator) VALUES (1,1,'rev','policy','owner');")?;
    store
        .connection
        .pragma_update(None, "user_version", version)?;
    drop(store);
    let id = RunId::new(1)?;
    let previous = serde_json::to_value(Store::open_for_read(&path)?.audit(id)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    let audit = serde_json::to_value(upgraded.audit(id)?)?;
    assert_eq!(audit, previous);
    assert_eq!(audit["run"]["id"], 1);
    assert_eq!(audit["approvals"][0]["revision"], "rev");
    assert_eq!(audit["approvals"][0]["method"], "unsigned");
    for table in [
        "integration_rechecks",
        "approval_proofs",
        "provider_switches",
    ] {
        upgraded
            .connection
            .prepare(&format!("SELECT count(*) FROM {table}"))?;
    }
    Ok(())
}

#[test]
fn upgrade_from_the_recheck_schema_adds_approval_proofs() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    store
        .connection
        .execute_batch("DROP TABLE approval_proofs; DROP TABLE provider_switches;")?;
    store
        .connection
        .pragma_update(None, "user_version", RECHECK_VERSION)?;
    drop(store);
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    upgraded
        .connection
        .prepare("SELECT method, statement FROM approval_proofs")?;
    upgraded
        .connection
        .prepare("SELECT outcome, final_revision FROM integration_rechecks")?;
    Ok(())
}

#[test]
fn recheck_upgrade_keeps_old_audits_unchanged() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store
        .connection
        .execute_batch("DROP TABLE integration_rechecks; DROP TABLE approval_proofs; DROP TABLE provider_switches;")?;
    store
        .connection
        .pragma_update(None, "user_version", SOLUTIONS_VERSION)?;
    drop(store);
    let before = serde_json::to_value(Store::open_for_read(&path)?.audit(run)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(run)?)?);
    upgraded
        .connection
        .prepare("SELECT outcome, final_revision FROM integration_rechecks")?;
    Ok(())
}

#[test]
fn stops_are_safe_and_clear_on_dispatch() -> anyhow::Result<()> {
    use crate::supervisor::ExecutionError;
    use crate::workflow::WorkflowError;
    use crate::worktree::WorktreeError;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let scanner = crate::secret_scan::Scanner::default();
    store.stop_with_error(
        id,
        RunStatus::Failed,
        &WorkflowError::ProviderSwitched,
        scanner,
    )?;
    assert_eq!(store.run(id)?.status.as_str(), "registered");
    assert_eq!(
        store
            .connection
            .query_row("SELECT COUNT(*) FROM run_stops", [], |r| r.get::<_, u32>(0))?,
        0
    );
    let marker = format!("private-marker ghp_{}", "A7".repeat(16));
    for (error, code) in [
        (
            WorkflowError::ProviderCompatibility(ExecutionError::Io(std::io::Error::other(
                marker.clone(),
            ))),
            "provider",
        ),
        (WorkflowError::GateHeld(marker.clone()), "gate"),
        (
            WorkflowError::TrackerUpdate {
                run: Box::new(WorkflowError::GateHeld(marker.clone())),
                tracker: crate::dit::DitError::StaleClaim,
            },
            "gate",
        ),
        (
            WorkflowError::Worktree(WorktreeError::OutOfScope(marker.clone().into())),
            "outside_paths",
        ),
        (
            WorkflowError::Secret(scanner.check("fixture", &marker).unwrap_err()),
            "secret",
        ),
        (
            WorkflowError::Dit(crate::dit::DitError::StaleClaim),
            "tracker",
        ),
    ] {
        store.stop_with_error(id, RunStatus::Failed, &error, scanner)?;
        let audit = serde_json::to_value(store.audit(id)?)?;
        assert_eq!(audit["stop"]["code"], code);
        let next = audit["stop"]["next_step"].as_str().unwrap();
        assert!(
            next.contains("run register --tracker fixture --issue 1"),
            "{next}"
        );
        if code == "outside_paths" {
            assert!(next.contains("write_paths"));
        }
        assert!(!audit.to_string().contains("private-marker"));
        assert!(!audit.to_string().contains("ghp_"));
        let saved: String =
            store
                .connection
                .query_row("SELECT reason FROM run_stops", [], |r| r.get(0))?;
        assert_eq!(audit["stop"]["reason"], saved);
        assert!(saved.len() <= 300 && !saved.chars().any(char::is_control));
        assert!(store.queue_decisions()?.is_empty());
        store.set_status(id, RunStatus::Implementing)?;
        assert!(store.audit(id)?.stop.is_none());
        assert_eq!(
            store
                .connection
                .query_row("SELECT COUNT(*) FROM run_stops", [], |r| r.get::<_, u32>(0))?,
            0
        );
    }
    store.connection.execute_batch(
        "UPDATE runs SET status='failed'; DROP TRIGGER clear_run_stop; DROP TABLE run_stops;",
    )?;
    store
        .connection
        .pragma_update(None, "user_version", RECHECK_VERSION)?;
    drop(store);
    let bytes = std::fs::read(&path)?;
    assert!(!String::from_utf8_lossy(&bytes).contains("private-marker"));
    let old = Store::open_for_read(&path)?;
    assert_eq!(old.audit(id)?.stop.unwrap().code, "not_recorded");
    drop(old);
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(upgraded.audit(id)?.stop.unwrap().code, "not_recorded");
    Ok(())
}

#[test]
fn switch_upgrade_keeps_old_audits_unchanged() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store
        .connection
        .execute_batch("DROP TABLE provider_switches")?;
    store
        .connection
        .pragma_update(None, "user_version", PRESENCE_VERSION)?;
    drop(store);
    let before = serde_json::to_value(Store::open_for_read(&path)?.audit(id)?)?;
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(id)?)?);
    Ok(())
}

#[test]
fn stop_upgrade_preserves_confirmation_and_switch_history() -> anyhow::Result<()> {
    for version in [PRESENCE_VERSION, SWITCH_VERSION] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.sqlite3");
        let store = Store::open_for_write(&path)?;
        store.connection.execute_batch(r#"DROP TRIGGER clear_run_stop;
            DROP TABLE run_stops;
            INSERT INTO runs VALUES(1,'fixture',1,'approved'),(2,'fixture',2,'failed');
            INSERT INTO attempts(id,run_id,status,role) VALUES(1,1,'completed','review');
            INSERT INTO approvals(run_id,attempt_id,revision,policy,operator) VALUES(1,1,'rev','policy','owner');
            INSERT INTO approval_proofs(run_id,attempt_id,method,statement) VALUES(1,1,'terminal',
            '{"purpose":"metaphor-factory approval","version":1,"operation":"approve-run","run":1,"attempt":1,"issue":null,"revision":"rev","policy":"policy","accepted_findings":[],"skipped_gates":[],"operator":"owner","method":"terminal","key":null,"signed_at":1234}');"#)?;
        if version == PRESENCE_VERSION {
            store
                .connection
                .execute_batch("DROP TABLE provider_switches")?;
        } else {
            store.connection.execute(
                "INSERT INTO provider_switches(run_id, role, from_provider,to_provider,reason)
                VALUES(2,'implement','writer','next-writer','unavailable')",
                [],
            )?;
        }
        store
            .connection
            .pragma_update(None, "user_version", version)?;
        drop(store);
        let bytes = std::fs::read(&path)?;
        let old = Store::open_for_read(&path)?;
        let audits = |db: &Store| -> anyhow::Result<_> {
            Ok(serde_json::to_value([
                db.audit(RunId::new(1)?)?,
                db.audit(RunId::new(2)?)?,
            ])?)
        };
        let before = audits(&old)?;
        assert_eq!(before[0]["approvals"][0]["verified"], true);
        assert_eq!(before[0]["approvals"][0]["covers_providers"], false);
        assert_eq!(before[1]["stop"]["code"], "not_recorded");
        if version == SWITCH_VERSION {
            assert_eq!(
                before[1]["provider_switches"][0]["to_provider"],
                "next-writer"
            );
        }
        drop(old);
        assert_eq!(std::fs::read(&path)?, bytes);
        let upgraded = Store::open_for_write(&path)?;
        assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
        assert_eq!(audits(&upgraded)?, before);
        upgraded.connection.prepare("SELECT code FROM run_stops")?;
        upgraded
            .connection
            .prepare("SELECT role FROM provider_switches")?;
    }
    Ok(())
}

#[test]
fn watch_upgrade_preserves_audit_and_does_not_enable_watching() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute_batch(
        "DROP TABLE watch_evidence; DROP TABLE incidents;
        DROP TABLE watch_targets; DROP TABLE watcher; DROP TABLE watch_gaps;",
    )?;
    store
        .connection
        .pragma_update(None, "user_version", HISTORY_VERSION)?;
    drop(store);
    let old = Store::open_for_read(&path)?;
    assert!(old.watch_summary()?.is_none());
    let before = serde_json::to_value(old.audit(run)?)?;
    drop(old);
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(run)?)?);
    assert!(upgraded.watch_summary()?.is_none());
    Ok(())
}

#[test]
fn upgrade_preserves_initial_wait_and_attempt_cursors() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute_batch(
        "DROP TABLE initial_steps; DROP TABLE event_results;
         INSERT INTO initial_waits(run_id,position,summary) VALUES(1,1,'busy');
         INSERT INTO attempts(run_id,status,role) VALUES(1,'completed','implement');
         INSERT INTO attempt_events(id,attempt_id,name) VALUES(7,1,'provider_completed');",
    )?;
    store
        .connection
        .pragma_update(None, "user_version", WATCH_VERSION)?;
    drop(store);
    let old = Store::open_for_read(&path)?;
    let events = old.events_after(run, 0)?;
    assert_eq!(events[0].name, "resource_wait");
    assert_eq!(events[1].id, 8);
    drop(old);
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(
        serde_json::to_value(events)?,
        serde_json::to_value(upgraded.events_after(run, 0)?)?
    );
    upgraded.gate_event(run, "gate_started", "tests")?;
    let tail = upgraded.events_after(run, 8)?;
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].id, 9);
    assert_eq!(upgraded.progress_cursor(run, None)?, (9, 1, false));
    upgraded.set_status(run, RunStatus::Implementing)?;
    upgraded.gate_event(run, "baseline_started", "tests")?;
    assert!(upgraded.baseline_open(&upgraded.run(run)?)?);
    upgraded.gate_checkpoint(
        run,
        "baseline_finished",
        "tests",
        StepResult {
            result: Some("passed"),
            duration_ms: Some(125),
        },
        None,
    )?;
    assert!(!upgraded.baseline_open(&upgraded.run(run)?)?);
    let steps = upgraded.events_after(run, 9)?;
    assert_eq!(steps[0].stage, "baseline");
    assert_eq!(steps[1].result.as_deref(), Some("passed"));
    assert_eq!(steps[1].summary.as_deref(), Some("tests"));
    assert_eq!(steps[1].duration_ms, Some(125));
    Ok(())
}

#[test]
fn outcome_upgrade_preserves_an_older_read_only_audit() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store
        .connection
        .execute_batch("DROP TABLE finding_outcomes")?;
    store
        .connection
        .pragma_update(None, "user_version", WAIT_VERSION)?;
    drop(store);
    let old = Store::open_for_read(&path)?;
    let before = serde_json::to_value(old.audit(run)?)?;
    assert!(before.get("finding_outcomes").is_none());
    assert!(old.finding_details(run)?.open.is_empty());
    drop(old);
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(before, serde_json::to_value(upgraded.audit(run)?)?);
    upgraded
        .connection
        .prepare("SELECT document FROM finding_outcomes")?;
    Ok(())
}

#[test]
fn upgrade_from_settle_preserves_runs_and_protects_messages() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("history.db");
    let store = Store::open_for_write(&path)?;
    let id = store
        .register(crate::run::TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let db = &store.connection;
    db.execute_batch("DROP TABLE team_messages")?;
    db.pragma_update(None, "user_version", SETTLE_VERSION)?;
    assert_eq!(store.messages(id)?.len(), 0);
    drop(store);
    let upgraded = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&upgraded.connection)?, SCHEMA_VERSION);
    assert_eq!(upgraded.run(id)?.id.get(), id.get());
    upgraded.connection.execute(
        "INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reason,evidence)
        VALUES(?1,'agreement','tester','implementer','handover','Complete','{}')",
        [id.get()],
    )?;
    assert!(
        upgraded
            .connection
            .execute("UPDATE team_messages SET reason='Changed'", [])
            .is_err()
    );
    assert!(
        upgraded
            .connection
            .execute("DELETE FROM team_messages", [])
            .is_err()
    );
    Ok(())
}

#[test]
fn spaces_race_for_the_last_workspace_attempt() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let db = Store::open_for_write(&path)?;
    let roots = ["one", "two", "three", "four"].map(|name| dir.path().join(name));
    for name in ["a", "a.b"] {
        crate::spaces::add_workspace(&db, name, None, "operator")?;
    }
    for (root, group) in roots.iter().zip(["a", "a", "a.b"]) {
        std::fs::create_dir(root)?;
        let key = crate::spaces::identity(&db.connection, root)?;
        db.connection.execute(
            "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
             VALUES(?1,?2,'configured',?2,?3,?2,0)",
            params![group, key, root.to_str()],
        )?;
    }
    std::fs::create_dir(&roots[3])?;
    let ids = [1_u32, 2, 3, 4].map(|number| -> anyhow::Result<_> {
        Ok(db
            .register(TaskRef::new("fixture".into(), number.try_into()?)?)?
            .id)
    });
    let [one, two, three, four] = ids;
    let pair = [one?, two?];
    let call = |id, root: &Path| -> anyhow::Result<bool> {
        let store = Store::open_for_write(&path)?
            .with_workspace_limits(serde_json::from_str(r#"{"a":{"total":{"attempts":1}}}"#)?);
        let outcome = store.execute(
            id,
            &mut Offline {
                decoder: Codex::default(),
                cancel: None,
            },
            &Request {
                role: Role::Implement,
                checkout: root,
                prompt: "",
            },
            Duration::from_secs(120),
            &AtomicBool::new(false),
        );
        match outcome {
            Err(StoreError::Execution(_)) => Ok(true),
            Err(StoreError::Limit(_)) => Ok(false),
            _ => anyhow::bail!("unexpected call outcome"),
        }
    };
    let barrier = std::sync::Barrier::new(2);
    let start = |index: usize| {
        barrier.wait();
        call(pair[index], &roots[index])
    };
    std::thread::scope(|threads| -> anyhow::Result<()> {
        let left = threads.spawn(|| start(0));
        let right = threads.spawn(|| start(1));
        assert_ne!(left.join().unwrap()?, right.join().unwrap()?);
        Ok(())
    })?;
    assert_eq!(db.attempts(pair[0])?.len() + db.attempts(pair[1])?.len(), 1);
    assert!(call(three?, &roots[2])?);
    assert!(call(four?, &roots[3])?);
    Ok(())
}

#[test]
fn workspace_sessions_span_spaces_and_failed_spawns_free_the_attempt() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?.with_workspace_limits(
        serde_json::from_str(r#"{"studio":{"total":{"sessions":1,"attempts":2}}}"#)?,
    );
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('studio',NULL,0);
         INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
         VALUES('studio','one','w','p','/one','first',0),('studio','two','w','q','/two','second',0);
         INSERT INTO runs VALUES(1,'test',1,'implementing'),(2,'test',2,'registered');
         INSERT INTO attempts(id,run_id,status) VALUES(1,1,'running');
         INSERT INTO attempt_usage(attempt_id,project) VALUES(1,'first');",
    )?;
    let id = RunId::new(2)?;
    let call = || {
        store.execute_prepared(
            &mut Codex::default(),
            Duration::from_secs(120),
            &AtomicBool::new(false),
            PreparedCall {
                id,
                request: &Request {
                    role: Role::Implement,
                    checkout: dir.path(),
                    prompt: "",
                },
                project: Path::new("/two"),
                selection: None,
                agent: None,
                templates: Vec::new(),
                round: None,
                kind: AttemptKind::Role,
                review_pass: None,
                version: "fixture",
                invocation: Ok(crate::provider::Invocation {
                    command: std::process::Command::new(dir.path().join("missing")),
                    stdin: Vec::new(),
                }),
            },
        )
    };
    let Err(StoreError::Limit(hold)) = call() else {
        anyhow::bail!("expected a shared session limit");
    };
    assert_eq!(
        hold.to_string(),
        "provider limit reached for workspace studio sessions (used 1, limit 1)"
    );
    assert_eq!(store.attempts(id)?.len(), 0);
    db.execute(
        "UPDATE attempts SET status='completed',finished_at=CURRENT_TIMESTAMP WHERE id=1",
        [],
    )?;
    store.release_limit(id)?;
    assert!(matches!(
        call(),
        Err(StoreError::Execution(ExecutionError::Io(_)))
    ));
    assert_eq!(store.audit(id)?.attempts[0].status, "not_started");
    store
        .admission(id, "second", &Codex::default())?
        .rollback()?;
    Ok(())
}

#[test]
fn a_killed_writer_does_not_block_read_only_commands() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let live = root.path().join("live.sqlite3");
    let store = Store::open_for_write(&live)?;
    store.register(TaskRef::new("fixture".into(), 1.try_into()?)?)?;
    // A small cache spills changed pages before the commit. A copy made then
    // looks like the files that a killed process leaves behind.
    store.connection.execute_batch(
        "PRAGMA cache_size=1; BEGIN IMMEDIATE;
         WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i<5000)
         INSERT INTO runs(tracker,issue,status) SELECT 'interrupted',i,'registered' FROM n;",
    )?;
    let killed = root.path().join("killed.sqlite3");
    std::fs::copy(&live, &killed)?;
    std::fs::copy(
        root.path().join("live.sqlite3-journal"),
        root.path().join("killed.sqlite3-journal"),
    )?;
    let plain = Connection::open_with_flags(&killed, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let error = schema_version(&plain).unwrap_err();
    assert_eq!(
        error.sqlite_error().map(|error| error.extended_code.get()),
        Some(rusqlite::ffi::SQLITE_READONLY_ROLLBACK)
    );
    drop(plain);

    let reader = Store::open_for_read(&killed)?;
    let runs: i64 = reader
        .connection
        .query_row("SELECT count(*) FROM runs", [], |row| row.get(0))?;
    assert_eq!(runs, 1);
    assert!(reader.connection.execute("DELETE FROM runs", []).is_err());
    Ok(())
}
