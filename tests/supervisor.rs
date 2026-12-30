#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use metaphor_factory::provider::{
    Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError, Request, Role,
};
use metaphor_factory::run::TaskRef;
use metaphor_factory::store::{Store, StoreError};
use metaphor_factory::supervisor::ExecutionError;

struct OfflineProvider<'a> {
    script: &'a str,
    cancel_after_start: Option<&'a AtomicBool>,
}

impl Adapter for OfflineProvider<'_> {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        Ok(Capabilities {
            version: "test".to_owned(),
            roles: vec![Role::Implement],
            authentication: AuthStatus::Unknown,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        let mut command = Command::new("sh");
        command
            .args(["-c", self.script])
            .current_dir(request.checkout);
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        let event = serde_json::from_str(line)?;
        if matches!(event, Event::Started { .. })
            && let Some(cancel) = self.cancel_after_start
        {
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(Some(event))
    }
}

fn fixture_request(path: &Path) -> Request<'_> {
    Request {
        role: Role::Implement,
        checkout: path,
        prompt: "synthetic-input-secret",
    }
}

#[test]
fn records_success_timeout_cancel_and_failure_without_raw_provider_content() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&db)?;
    let run = store.register(TaskRef::new("metaphor-dit".to_owned(), 18.try_into()?)?)?;
    let request = fixture_request(dir.path());
    let cancel = AtomicBool::new(false);
    let budget = Duration::from_secs(2);
    let mut adapter = OfflineProvider {
        script: r#"cat >/dev/null; printf '%s\n' '{"event":"started","session":"test"}' '{"event":"completed","output":"synthetic-output-secret"}'; printf '%s\n' 'synthetic-stderr-secret' >&2"#,
        cancel_after_start: None,
    };
    assert_eq!(
        store
            .execute(run.id, &mut adapter, &request, budget, &cancel)?
            .output,
        "synthetic-output-secret"
    );

    adapter.script = "cat >/dev/null; sleep 10";
    assert!(matches!(
        store.execute(
            run.id,
            &mut adapter,
            &request,
            Duration::from_millis(40),
            &cancel
        ),
        Err(StoreError::Execution(ExecutionError::TimedOut))
    ));

    adapter.script =
        r#"cat >/dev/null; printf '%s\n' '{"event":"started","session":"test"}'; sleep 10"#;
    adapter.cancel_after_start = Some(&cancel);
    assert!(matches!(
        store.execute(run.id, &mut adapter, &request, budget, &cancel),
        Err(StoreError::Execution(ExecutionError::Cancelled))
    ));

    cancel.store(false, Ordering::Relaxed);
    adapter.cancel_after_start = None;
    adapter.script = "cat >/dev/null; echo malformed";
    let error = store
        .execute(run.id, &mut adapter, &request, budget, &cancel)
        .err()
        .ok_or_else(|| anyhow::anyhow!("malformed stream succeeded"))?;
    assert!(
        matches!(
            error,
            StoreError::Execution(ExecutionError::Protocol(ProviderError::Malformed(_)))
        ),
        "{error:?}"
    );
    drop(store);

    let reopened = Store::open_for_read(&db)?;
    let history = reopened.attempts(run.id)?;
    let outcomes: Vec<_> = history
        .iter()
        .map(|attempt| attempt.status.as_str())
        .collect();
    assert_eq!(outcomes, ["completed", "timed_out", "cancelled", "failed"]);
    assert!(history.iter().all(|attempt| attempt.finished_at.is_some()));
    assert_eq!(
        history.first().map(|attempt| attempt.events.as_slice()),
        Some(
            [
                "provider_started".to_owned(),
                "provider_completed".to_owned()
            ]
            .as_slice()
        )
    );
    assert!(!String::from_utf8_lossy(&fs::read(db)?).contains("synthetic-"));
    Ok(())
}

#[test]
fn earlier_schema_survives_and_restart_holds_a_stale_attempt() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("state.sqlite3");
    let legacy = rusqlite::Connection::open(&db)?;
    legacy.execute_batch("CREATE TABLE runs (id INTEGER PRIMARY KEY, tracker TEXT, issue INTEGER, status TEXT); INSERT INTO runs VALUES (1, 'metaphor-dit', 18, 'registered'); PRAGMA user_version = 1;")?;
    drop(legacy);
    assert!(
        Store::open_for_read(&db)?
            .attempts("1".parse()?)?
            .is_empty()
    );

    let store = Store::open_for_write(&db)?;
    let run = store.run("1".parse()?)?;
    let connection = rusqlite::Connection::open(&db)?;
    connection.execute(
        "INSERT INTO attempts(run_id, status) VALUES (1, 'running')",
        [],
    )?;
    drop(connection);
    let cancel = AtomicBool::new(false);
    let mut adapter = OfflineProvider {
        script: "exit 0",
        cancel_after_start: None,
    };
    assert!(matches!(
        store.execute(
            run.id,
            &mut adapter,
            &fixture_request(dir.path()),
            Duration::from_secs(1),
            &cancel
        ),
        Err(StoreError::RecoveryRequired)
    ));
    assert_eq!(
        store
            .attempts(run.id)?
            .first()
            .map(|attempt| attempt.status.as_str()),
        Some("interrupted")
    );
    assert_eq!(store.confirm_stopped(run.id)?, 1);
    assert_eq!(
        store
            .attempts(run.id)?
            .first()
            .map(|attempt| attempt.status.as_str()),
        Some("recovered")
    );
    Ok(())
}
