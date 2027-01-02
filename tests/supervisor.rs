#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use metaphor_factory::approval::{ApprovalError, ReviewInput};
use metaphor_factory::gates::Gate;
use metaphor_factory::handoff::{Handoff, Revision};
use metaphor_factory::provider::{
    Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError, Request, Role,
};
use metaphor_factory::registry::Registry;
use metaphor_factory::review::{Finding, Severity};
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
            features: metaphor_factory::provider::Features::default(),
            version: "test".to_owned(),
            roles: vec![Role::Implement, Role::Review],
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
fn supervises_codex_reconnects_with_the_existing_waiting_and_failure_events() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?;
    let run = store.register(TaskRef::new("fixture".into(), 1.try_into()?)?)?;
    let executable = dir.path().join("codex");
    let registry: Registry = serde_json::from_value(serde_json::json!([{
        "id":"writer", "adapter":"codex", "roles":["implement"], "executable":executable
    }]))?;
    let request = fixture_request(dir.path());
    let execute = |script: &str, timeout| -> anyhow::Result<_> {
        fs::write(
            &executable,
            format!(
                "#!/bin/sh\ncase \"$1\" in --version) echo 'codex-cli 0.180.0'; exit 0;; login) exit 0;; esac\ncat >/dev/null\n{script}"
            ),
        )?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        Ok(store.execute(
            run.id,
            &mut registry.entries()[0].install(&metaphor_factory::spaces::Account::default()),
            &request,
            timeout,
            &AtomicBool::new(false),
        ))
    };

    let recovered =
        include_str!("fixtures/provider-events/codex-reconnect/dropped-recovered.jsonl");
    let gave_up = include_str!("fixtures/provider-events/codex-reconnect/dropped-gave-up.jsonl");
    let waiting =
        include_str!("fixtures/provider-events/codex-reconnect/network-wait-recovered.jsonl");
    let lines: Vec<_> = waiting.lines().take(3).collect();
    let script = format!(
        "printf '%s\\n' '{}'\nwhile :; do printf '%s\\n' '{}'; sleep 0.02; done\n",
        lines[0], lines[2]
    );
    // A busy computer can use the whole limit before the first notice arrives.
    // Every call must still time out while the notices continue.
    for limit in [500, 2_000, 8_000].map(Duration::from_millis) {
        let started = Instant::now();
        assert!(matches!(
            execute(&script, limit)?,
            Err(StoreError::Execution(ExecutionError::TimedOut))
        ));
        assert!(started.elapsed() < limit + Duration::from_millis(3_500));
        let calls = store.attempts(run.id)?;
        if calls
            .last()
            .is_some_and(|call| call.events.iter().any(|name| name == "waiting"))
        {
            break;
        }
    }
    let skipped = store.attempts(run.id)?.len() - 1;

    let budget = Duration::from_secs(120);
    assert_eq!(
        execute(&format!("cat <<'EVENTS'\n{recovered}EVENTS\n"), budget)??.output(),
        "fixture answer"
    );
    let result = execute(
        &format!("cat <<'EVENTS'\n{gave_up}EVENTS\nexit 1\n"),
        budget,
    )?;
    assert!(
        matches!(
            result,
            Err(StoreError::Execution(ExecutionError::Protocol(
                ProviderError::ConnectionLost
            )))
        ),
        "{:?}",
        result.err()
    );

    let history = store.attempts(run.id)?.split_off(skipped);
    let outcomes: Vec<_> = history
        .iter()
        .map(|attempt| attempt.status.as_str())
        .collect();
    assert_eq!(outcomes, ["timed_out", "completed", "failed"]);
    assert!(history[0].events.iter().any(|name| name == "waiting"));
    assert!(
        history[1]
            .events
            .iter()
            .any(|name| name == "provider_completed")
    );
    let events: Vec<_> = history[2].events.iter().map(String::as_str).collect();
    assert_eq!(
        events,
        ["provider_started", "waiting", "provider_failed", "error"]
    );
    Ok(())
}

#[test]
fn records_success_timeout_cancel_and_failure_without_raw_provider_content() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("state.sqlite3");
    let store = Store::open_for_write(&db)?;
    let run = store.register(TaskRef::new("metaphor-dit".to_owned(), 18.try_into()?)?)?;
    let request = fixture_request(dir.path());
    let cancel = AtomicBool::new(false);
    let budget = Duration::from_secs(120);
    let mut adapter = OfflineProvider {
        script: r#"cat >/dev/null; printf '%s\n' '{"event":"started","session":"test"}' '{"event":"completed","output":"synthetic-output-secret"}'; printf '%s\n' 'synthetic-stderr-secret' >&2"#,
        cancel_after_start: None,
    };
    assert_eq!(
        store
            .execute(run.id, &mut adapter, &request, budget, &cancel)?
            .output(),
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
    assert_eq!(store.audit(run.id)?.stop.unwrap().code, "interrupted");
    let independent = store.register(TaskRef::new("metaphor-dit".to_owned(), 19.try_into()?)?)?;
    adapter.script = r#"cat >/dev/null; printf '%s\n' '{"event":"started","session":"independent"}' '{"event":"completed","output":"ready"}'"#;
    let result = store.execute(
        independent.id,
        &mut adapter,
        &fixture_request(dir.path()),
        Duration::from_secs(120),
        &cancel,
    )?;
    assert_eq!(result.output(), "ready");
    let lease = store.lock_workflow(run.id)?;
    assert!(matches!(
        store.confirm_stopped(run.id),
        Err(StoreError::Lock(_))
    ));
    drop(lease);
    assert_eq!(store.confirm_stopped(run.id)?, 1);
    assert_eq!(
        store
            .attempts(run.id)?
            .first()
            .map(|attempt| attempt.status.as_str()),
        Some("recovered")
    );
    assert!(store.audit(run.id)?.stop.is_none());
    Ok(())
}

#[test]
fn approval_needs_a_successful_review_and_current_revision() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    fs::create_dir(&repo)?;
    let git = |args: &[&str]| -> anyhow::Result<String> {
        let result = Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        anyhow::ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    };
    git(&["init", "-q"])?;
    git(&["commit", "--allow-empty", "-qm", "Create test revision"])?;
    let revision: Revision = git(&["rev-parse", "HEAD"])?.trim().to_owned().try_into()?;
    let store = Store::open_for_write(&dir.path().join("state.sqlite3"))?;
    let run = store.register(TaskRef::new("metaphor-dit".to_owned(), 24.try_into()?)?)?;
    assert!(matches!(
        store.approve(run.id, revision.clone(), "owner"),
        Err(ApprovalError::MissingReview)
    ));
    let gate: Gate = serde_json::from_value(
        serde_json::json!({"name":"native","operation":{"kind":"native","program":"true","args":[]}}),
    )?;
    let cancel = AtomicBool::new(false);
    let budget = Duration::from_secs(120);
    let gates = [gate.run(&repo, &revision, "fixture", budget, &cancel)?];
    let draft = serde_json::json!({
        "version": 1, "run_id": run.id.get(), "source": "codex", "reviewer": "claude",
        "base": revision, "tested": revision, "environment": "fixture", "changed_files": [], "remaining_work": [],
        "evidence": [{"gate":"native", "revision":revision, "environment":"fixture", "outcome":"passed", "source":"runner", "artifact":"native.json"}]
    });
    let handoff = Handoff::decode(&serde_json::to_vec(&draft)?)?;

    let mut last_id = None;
    for (severity, threshold, expected_block) in [
        (None, Severity::Minor, false),
        (Some(Severity::Nit), Severity::Minor, false),
        (Some(Severity::Nit), Severity::Nit, true),
        (Some(Severity::Minor), Severity::Minor, true),
        (Some(Severity::Major), Severity::Minor, true),
        (Some(Severity::Critical), Severity::Critical, true),
        (Some(Severity::Critical), Severity::Nit, true),
    ] {
        let review =
            record_fixture_review(&store, run.id, &repo, &handoff, &gates, severity, threshold)?;
        assert_eq!(review.summary, "reviewed");
        assert_eq!(review.blocks_approval(), expected_block);
        if let Some(Finding::Structured(finding)) = review.findings.first() {
            assert!(!finding.anchored);
            if let Some(previous) = &last_id {
                assert_eq!(previous, &finding.id);
            }
            last_id = Some(finding.id.clone());
        }
        let approval = store.approve(run.id, revision.clone(), "owner");
        if expected_block {
            assert!(matches!(approval, Err(ApprovalError::Unresolved(1))));
        } else {
            assert_eq!(approval?.operator, "owner");
        }
    }
    let first = last_id.ok_or_else(|| anyhow::anyhow!("no recorded finding"))?;
    repeated_findings_stay_separate(&store, run.id, &repo, &handoff, &gates, &revision, &first)?;
    record_fixture_review(
        &store,
        run.id,
        &repo,
        &handoff,
        &gates,
        None,
        Severity::Minor,
    )?;
    git(&[
        "commit",
        "--allow-empty",
        "-qm",
        "Move past the reviewed revision",
    ])?;
    assert!(matches!(
        store.approve(run.id, revision, "owner"),
        Err(ApprovalError::Stale)
    ));
    Ok(())
}

fn repeated_findings_stay_separate(
    store: &Store,
    run: metaphor_factory::run::RunId,
    repo: &std::path::Path,
    handoff: &Handoff,
    gates: &[metaphor_factory::gates::GateRecord],
    revision: &Revision,
    first: &str,
) -> anyhow::Result<()> {
    let repeated = record_fixture_findings(
        store,
        run,
        repo,
        handoff,
        gates,
        &[
            fixture_finding(Severity::Minor, 12),
            fixture_finding(Severity::Major, 40),
        ],
        Severity::Minor,
    )?;
    assert_eq!(repeated.blocking_findings, Some(2));
    let ids: Vec<_> = repeated
        .findings
        .iter()
        .filter_map(|finding| match finding {
            Finding::Structured(finding) => Some(finding.id.clone()),
            Finding::Legacy(_) => None,
        })
        .collect();
    assert_eq!(ids.first().map(String::as_str), Some(first));
    assert_ne!(ids.first(), ids.last());
    assert!(matches!(
        store.approve(run, revision.clone(), "owner"),
        Err(ApprovalError::Unresolved(2))
    ));
    Ok(())
}

fn record_fixture_review(
    store: &Store,
    run: metaphor_factory::run::RunId,
    repo: &std::path::Path,
    handoff: &Handoff,
    gates: &[metaphor_factory::gates::GateRecord],
    severity: Option<Severity>,
    threshold: Severity,
) -> anyhow::Result<metaphor_factory::approval::Findings> {
    let findings: Vec<_> = severity
        .map(|severity| fixture_finding(severity, 12))
        .into_iter()
        .collect();
    record_fixture_findings(store, run, repo, handoff, gates, &findings, threshold)
}

fn fixture_finding(severity: Severity, line: u32) -> serde_json::Value {
    serde_json::json!({
        "severity": severity, "category": "bug", "file": "missing.rs", "line": line,
        "summary": "Fixture finding", "failure_scenario": "Synthetic input fails",
        "suggested_fix": "Correct the fixture",
    })
}

fn record_fixture_findings(
    store: &Store,
    run: metaphor_factory::run::RunId,
    repo: &std::path::Path,
    handoff: &Handoff,
    gates: &[metaphor_factory::gates::GateRecord],
    findings: &[serde_json::Value],
    threshold: Severity,
) -> anyhow::Result<metaphor_factory::approval::Findings> {
    let report = serde_json::json!({
        "summary": "reviewed",
        "findings": findings,
    });
    let event = serde_json::json!({"event":"completed","output":report.to_string()});
    let script = format!(
        r#"cat >/dev/null; printf '%s\n' '{{"event":"started","session":"fixture"}}' '{event}'"#,
    );
    let mut reviewer = OfflineProvider {
        script: &script,
        cancel_after_start: None,
    };
    let result = store.execute(
        run,
        &mut reviewer,
        &Request {
            role: Role::Review,
            checkout: repo,
            prompt: "synthetic",
        },
        Duration::from_secs(120),
        &AtomicBool::new(false),
    )?;
    let receipt = ReviewInput {
        checkout: repo,
        policy: "fixture-policy",
        handoff,
        gates,
        result: &result,
        blocking_severity: threshold,
        reviewed_context: &[],
    };
    Ok(store.record_review(run, &receipt)?)
}

#[test]
fn another_terminal_cancels_only_the_requested_provider_group() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"."}"#)?;
    let db = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    let run = store.register(TaskRef::new("fixture".into(), 1.try_into()?)?)?;
    let signal = AtomicBool::new(false);
    let mut adapter = OfflineProvider {
        script: "cat >/dev/null; sleep 20 & echo $$ $! > pids; wait",
        cancel_after_start: None,
    };
    let pids = dir.path().join("pids");
    let started = std::thread::scope(|scope| -> anyhow::Result<_> {
        let terminal = scope.spawn(|| -> anyhow::Result<_> {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !pids.exists() {
                anyhow::ensure!(
                    std::time::Instant::now() < deadline,
                    "provider never started"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let start = std::time::Instant::now();
            let result = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
                .arg("--config")
                .arg(&config)
                .args(["run", "cancel", "1", "--operator", "owner"])
                .output()?;
            anyhow::ensure!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&result.stdout)?["status"],
                "cancelling"
            );
            Ok(start)
        });
        let outcome = store.execute(
            run.id,
            &mut adapter,
            &fixture_request(dir.path()),
            Duration::from_secs(7),
            &signal,
        );
        let start = terminal.join().expect("terminal panicked")?;
        assert!(matches!(
            outcome,
            Err(StoreError::Execution(ExecutionError::Cancelled))
        ));
        Ok(start)
    })?;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!signal.load(Ordering::Relaxed));
    let processes = fs::read_to_string(pids)?;
    assert_eq!(processes.split_whitespace().count(), 2);
    for pid in processes.split_whitespace() {
        assert_eq!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid.parse()?), None),
            Err(nix::errno::Errno::ESRCH)
        );
    }
    let audit = serde_json::to_value(store.audit(run.id)?)?;
    assert_eq!(audit["run"]["status"], "cancelled");
    assert!(!audit.to_string().contains("owner"));
    assert!(audit["cancel_requested_at"].is_string());
    let operator: String = rusqlite::Connection::open(&db)?.query_row(
        "SELECT cancel_operator FROM run_controls WHERE run_id=1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(operator, "owner");
    Ok(())
}

#[test]
fn migration_preserves_a_stale_run_and_refuses_to_cancel_it() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    store.register(TaskRef::new("fixture".into(), 1.try_into()?)?)?;
    drop(store);
    let previous = rusqlite::Connection::open(&db)?;
    previous.execute_batch(
        "DROP TABLE run_controls; DROP TABLE queue_stop;
        UPDATE runs SET status='checking'; PRAGMA user_version=9;",
    )?;
    drop(previous);
    let id = "1".parse()?;
    assert_eq!(
        Store::open_for_read(&db)?.audit(id)?.run.status.as_str(),
        "checking"
    );
    let store = Store::open_for_write(&db)?;
    assert!(
        store
            .request_cancel(id, "owner")
            .unwrap_err()
            .to_string()
            .contains("run recover")
    );
    assert_eq!(store.run(id)?.status.as_str(), "checking");
    let lease = store.lock_workflow(id)?;
    store.request_cancel(id, "owner")?;
    assert_eq!(store.audit(id)?.run.status.as_str(), "cancelling");
    drop(lease);
    assert_eq!(store.audit(id)?.run.status.as_str(), "interrupted");
    assert_eq!(store.confirm_stopped(id)?, 1);
    Ok(())
}
