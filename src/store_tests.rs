use super::*;
use crate::provider::{Activity, Event};
use crate::{claude::Claude, codex::Codex};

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
                    Duration::from_secs(3),
                    &cancel
                )
                .is_err()
        );
    }
    let audit = Store::open_for_read(&path)?.audit(run.id)?;
    assert_eq!(audit.attempts[0].status, "failed");
    assert_eq!(audit.attempts[1].status, "cancelled");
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
            dir.path(),
            &redactor,
            supervisor::Observation {
                name,
                path,
                model: None,
                usage: None,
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
