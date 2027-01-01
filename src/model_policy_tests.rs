use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, ensure};
use serde_json::json;

use crate::model_policy::{ModelSelection, Provider};
use crate::provider::{
    Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError, Request, Role,
};
use crate::run::TaskRef;
use crate::store::Store;
use crate::workflow::Policy;

struct Fixture {
    provider: Provider,
    version: &'static str,
    reported: Option<&'static str>,
    calls: std::cell::Cell<u32>,
}

impl Adapter for Fixture {
    fn provider(&self) -> Option<Provider> {
        Some(self.provider)
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        Ok(Capabilities {
            version: self.version.to_owned(),
            roles: vec![match self.provider {
                Provider::Codex => Role::Implement,
                Provider::Claude => Role::Review,
            }],
            authentication: AuthStatus::Unknown,
        })
    }

    fn prepare(&self, _: &Request<'_>) -> Result<Invocation, ProviderError> {
        let started = match self.reported {
            Some(model) => {
                json!({"event":"started_with_model", "session":"fixture", "model":model})
            }
            None => json!({"event":"started", "session":"fixture"}),
        };
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "printf '%s\\n' \"$1\" '{\"event\":\"completed\",\"output\":\"ok\"}'",
            "fixture",
            &started.to_string(),
        ]);
        Ok(Invocation {
            command,
            stdin: Vec::new(),
        })
    }

    fn prepare_model(
        &self,
        request: &Request<'_>,
        selection: &ModelSelection,
        _: bool,
    ) -> Result<Invocation, ProviderError> {
        self.calls.set(self.calls.get() + 1);
        if selection.model == "missing-model" {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "exit 9"]);
            Ok(Invocation {
                command,
                stdin: Vec::new(),
            })
        } else {
            self.prepare(request)
        }
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

fn selection(provider: Provider, model: &str) -> ModelSelection {
    ModelSelection {
        provider,
        model: model.to_owned(),
        effort: Some("low".to_owned()),
        accepted_tool_version: "1.2.3".to_owned(),
    }
}

#[test]
fn version_mismatch_and_missing_models_hold_the_preflight() -> Result<()> {
    let mut implementer = Fixture {
        provider: Provider::Codex,
        version: "2.0.0",
        reported: None,
        calls: std::cell::Cell::default(),
    };
    let mut reviewer = Fixture {
        provider: Provider::Claude,
        version: "1.2.3",
        reported: None,
        calls: std::cell::Cell::default(),
    };
    let policy = |review_model| {
        json!({
            "version": 1, "write_paths": ["src"], "timeout_seconds": 30, "attempts": 1,
            "gates": [{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],
            "providers": {
                "current": {
                    "implement": selection(Provider::Codex, "fixture-model"),
                    "review": selection(Provider::Claude, review_model),
                },
                "previous": {
                    "implement": selection(Provider::Codex, "previous-model"),
                    "review": selection(Provider::Claude, "previous-reviewer"),
                }
            }
        })
    };
    let cancel = AtomicBool::new(false);
    let parsed = Policy::decode(&serde_json::to_vec(&policy("missing-model"))?)?;
    let drift = parsed.check_providers(&mut implementer, &mut reviewer, &cancel);
    let error = drift
        .err()
        .ok_or_else(|| anyhow::anyhow!("version drift was accepted"))?;
    assert!(error.to_string().contains("2.0.0"));
    implementer.version = "1.2.3";
    let unavailable = parsed.check_providers(&mut implementer, &mut reviewer, &cancel);
    let error = unavailable
        .err()
        .ok_or_else(|| anyhow::anyhow!("unknown model was accepted"))?;
    assert!(error.to_string().contains("missing-model"));
    let validated = policy("fixture-reviewer");
    Policy::decode(&serde_json::to_vec(&validated)?)?.check_providers(
        &mut implementer,
        &mut reviewer,
        &cancel,
    )?;
    let restored = Policy::rollback_providers(&serde_json::to_vec(&validated)?)?;
    assert_eq!(
        restored["providers"]["current"]["review"]["model"],
        "previous-reviewer"
    );
    Ok(())
}

#[test]
fn attempt_metadata_survives_missing_reports_and_old_data() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    let run = store.register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?;
    let connection = rusqlite::Connection::open(&db)?;
    connection.execute_batch(
        "INSERT INTO attempts (run_id,status,role) VALUES (1,'completed','implement');
         DROP TABLE attempt_models;
         DROP TRIGGER run_retention_status;
         DROP TRIGGER run_retention_replacement;
         DROP TABLE run_retention;
         PRAGMA user_version = 7;",
    )?;
    drop(connection);
    drop(store);
    assert_eq!(
        Store::open_for_read(&db)?.attempts(run.id)?[0].tool_version,
        "unknown"
    );
    let store = Store::open_for_write(&db)?;
    let request = Request {
        role: Role::Implement,
        checkout: Path::new("."),
        prompt: "fixture",
    };
    for reported in [Some("actual-model"), None] {
        let mut fixture = Fixture {
            provider: Provider::Codex,
            version: "1.2.3",
            reported,
            calls: std::cell::Cell::default(),
        };
        store.execute_selected(
            run.id,
            &mut fixture,
            &request,
            Duration::from_secs(2),
            &AtomicBool::new(false),
            Some(&selection(Provider::Codex, "requested-model")),
        )?;
    }
    let history = store.attempts(run.id)?;
    let [old, mismatch, no_report] = history.as_slice() else {
        anyhow::bail!("unexpected attempt history");
    };
    ensure!(old.reported_model == "unknown");
    assert_eq!(mismatch.tool_version, "1.2.3");
    assert_eq!(mismatch.provider, "codex");
    assert_eq!(mismatch.requested_model, "requested-model");
    assert_eq!(mismatch.reported_model, "actual-model");
    assert!(mismatch.model_mismatch);
    assert_eq!(no_report.reported_model, "unknown");
    assert!(!no_report.model_mismatch);
    Ok(())
}

#[test]
fn a_task_that_cannot_be_claimed_makes_no_provider_call() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source");
    let tracker = dir.path().join("tracker");
    std::fs::create_dir(&tracker)?;
    let git = |args: &[&str]| -> Result<String> {
        let output = Command::new("git").args(args).output()?;
        ensure!(output.status.success(), "fixture Git command failed");
        Ok(String::from_utf8(output.stdout)?)
    };
    let path = source.to_string_lossy().into_owned();
    git(&["init", "-q", &path])?;
    git(&[
        "-C",
        &path,
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "Create fixture",
    ])?;
    let base = git(&["-C", &path, "rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    let policy = Policy::decode(&serde_json::to_vec(&json!({
        "version": 1, "write_paths": ["src"], "timeout_seconds": 5, "attempts": 1,
        "gates": [{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],
        "providers": {"current": {
            "implement": selection(Provider::Codex, "fixture-model"),
            "review": selection(Provider::Claude, "fixture-reviewer"),
        }}
    }))?)?;
    let provider = |provider| Fixture {
        provider,
        version: "1.2.3",
        reported: None,
        calls: std::cell::Cell::default(),
    };
    let (mut implementer, mut reviewer) = (provider(Provider::Codex), provider(Provider::Claude));
    let store = Store::open_for_write(&dir.path().join("state/factory.sqlite3"))?;
    let run = store.register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?;
    let result = crate::workflow::execute(
        &store,
        &crate::dit::Tracker::Checkout(&tracker),
        &crate::workflow::Inputs {
            run: run.id,
            source: &source,
            workspace_root: &source,
            expected_base: &base,
            scope: Path::new("src"),
            state_dir: dir.path(),
            environment: "fixture",
            task: "Change the fixture",
            brief: None,
            policy: &policy,
            orcargo: None,
            worker: None,
        },
        &mut implementer,
        &mut reviewer,
        &AtomicBool::new(false),
    );
    assert!(matches!(
        result,
        Err(crate::workflow::WorkflowError::Dit(_))
    ));
    assert_eq!((implementer.calls.get(), reviewer.calls.get()), (0, 0));
    Ok(())
}
