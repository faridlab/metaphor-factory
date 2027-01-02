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
            features: crate::provider::Features::default(),
            version: self.version.to_owned(),
            roles: vec![match self.provider {
                Provider::Codex => Role::Implement,
                Provider::Claude => Role::Review,
                Provider::Generic => unreachable!("built-in fixture"),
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
        let failure = match selection.model.as_str() {
            "missing-model" => "exit 9",
            "busy" => "echo 'rate limit private-detail' >&2; exit 1",
            "signed-out" => "echo 'not logged in private-detail' >&2; exit 1",
            "unsupported" => {
                r#"echo '{"event":"failed","code":"model_not_found","detail":"private-detail"}'"#
            }
            "slow" => "exec sleep 5",
            _ => return self.prepare(request),
        };
        let mut command = Command::new("/bin/sh");
        command.args(["-c", failure]);
        Ok(Invocation {
            command,
            stdin: Vec::new(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

fn selection(provider: Provider, model: &str) -> ModelSelection {
    ModelSelection {
        provider: provider.as_str().to_owned(),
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
    let mut required = policy("fixture-reviewer");
    required["gate_isolation"] = json!("container");
    let container = Policy::decode(&serde_json::to_vec(&required)?)?;
    assert!(
        container
            .check_providers(&mut implementer, &mut reviewer, &cancel)
            .is_err()
    );
    assert_eq!((implementer.calls.get(), reviewer.calls.get()), (0, 0));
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
            Duration::from_secs(120),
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

#[test]
fn baseline_plan_is_opt_in_and_preserves_the_policy_digest() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let mut document = json!({
        "version": 1, "write_paths": ["src"], "timeout_seconds": 30, "attempts": 1,
        "gates": [{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}]
    });
    let bytes = serde_json::to_vec_pretty(&document)?;
    let plan = serde_json::to_value(Policy::decode(&bytes)?.plan())?;
    let mut digest = String::new();
    for byte in Sha256::digest(&bytes) {
        write!(digest, "{byte:02x}")?;
    }
    assert_eq!(
        plan,
        json!({
            "version": 1, "policy": digest, "write_paths": ["src"], "blocking_severity":"minor",
            "gate_isolation": "trusted_local",
            "gate_guarantee": "Gates run on the host with the operator's file and network access. Environment filtering does not sandbox code.",
            "timeout_seconds": 30, "implementation_attempts": 1,
            "review_access": {"warnings": [], "reviewers": [{"reviewer":"main reviewer",
                "provider":"claude","access":"patch_only",
                "detail":"The reviewer receives the patch and has no file tools."}]},
            "steps": [
                {"id":"implement","kind":"implement","name":"Implement with Codex","depends_on":null},
                {"id":"gate-0","kind":"native_gate","name":"fixture","depends_on":"implement",
                 "environment":{"requested":[],"withheld_credentials":[]}},
                {"id":"review","kind":"review","name":"Review with Claude","depends_on":"gate-0"},
                {"id":"approve","kind":"human_approval","name":"Approve the tested revision","depends_on":"review"}
            ]
        })
    );
    document["gates"][0]["baseline"] = json!("must_pass");
    let plan = serde_json::to_value(Policy::decode(&serde_json::to_vec(&document)?)?.plan())?;
    assert_eq!(plan["steps"][0]["baseline"], "must_pass");
    assert_eq!(plan["steps"][1]["depends_on"], "baseline-0");
    document["gates"][0]["baseline"] = json!("ignore");
    assert!(Policy::decode(&serde_json::to_vec(&document)?).is_err());
    Ok(())
}

#[test]
fn version_nine_history_survives_checks_migration() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store.register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?;
    store.connection.execute_batch(
        "DROP TABLE gate_baselines;
         DROP TABLE provider_checks;
         PRAGMA user_version = 9;",
    )?;
    drop(store);
    let old = serde_json::to_value(Store::open_for_read(&path)?.audit(run.id)?)?;
    assert!(old.get("baseline").is_none());
    let migrated = Store::open_for_write(&path)?;
    assert_eq!(old, serde_json::to_value(migrated.audit(run.id)?)?);
    migrated
        .connection
        .prepare("SELECT * FROM gate_baselines")?;
    migrated
        .connection
        .prepare("SELECT * FROM provider_checks")?;
    Ok(())
}

#[test]
fn compatibility_reports_only_safe_causes_and_bounds_the_timeout() -> Result<()> {
    let fixture = |provider| Fixture {
        provider,
        version: "1.2.3",
        reported: None,
        calls: std::cell::Cell::default(),
    };
    let policy = |model, seconds| {
        Policy::decode(&serde_json::to_vec(&json!({
            "version": 1, "write_paths": ["src"], "timeout_seconds": 30, "attempts": 1,
            "gates": [{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],
            "providers": {"compatibility_timeout_seconds": seconds, "current": {
                "implement": selection(Provider::Codex, model),
                "review": selection(Provider::Claude, "fixture-reviewer"),
            }}
        }))?)
    };
    for invalid in [0, 3601] {
        assert!(policy("valid", invalid).is_err());
    }
    for (model, expected) in [
        ("slow", "timeout"),
        ("unsupported", "unknown model"),
        ("busy", "rate limit"),
        ("signed-out", "sign-in"),
        ("missing-model", "provider failure"),
    ] {
        let result = policy(model, 1)?.check_providers(
            &mut fixture(Provider::Codex),
            &mut fixture(Provider::Claude),
            &AtomicBool::new(false),
        );
        let error = result.expect_err("expected compatibility failure");
        let message = format!("{error:#}");
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("private-detail"));
    }
    Ok(())
}

#[test]
fn compatibility_reports_connection_loss_before_cli_diagnostics() {
    use crate::supervisor::ExecutionError;

    let error = selection(Provider::Codex, "fixture-model").compatibility_error(
        ProviderError::ConnectionLost.into(),
        b"",
        b"not logged in",
    );
    assert!(matches!(
        error,
        ExecutionError::Protocol(ProviderError::Compatibility {
            reason: "connection lost",
            ..
        })
    ));
}

#[test]
fn shared_adapter_requires_opt_in_and_distinct_resolved_models() -> Result<()> {
    use crate::registry::Registry;
    use crate::workflow::WorkflowError;
    let registry: Registry = serde_json::from_value(json!([
        {"id":"first","adapter":"codex","model":"a","roles":["implement"]},
        {"id":"second","adapter":"codex","model":"b","roles":["review"]}
    ]))?;
    let mut policy: super::ProviderPolicy = serde_json::from_value(json!({"current":{
        "implement":{"provider":"first","accepted_tool_version":"1"},
        "review":{"provider":"second","accepted_tool_version":"1"}
    }}))?;
    assert!(matches!(
        registry.resolve(Some(&mut policy)),
        Err(WorkflowError::ReviewIndependence)
    ));
    policy.allow_same_adapter = true;
    let [writer, reader] = registry.resolve(Some(&mut policy))?;
    assert!(
        writer
            .install(&crate::spaces::Account::default())
            .supports_role(Role::Implement)
    );
    assert!(
        reader
            .install(&crate::spaces::Account::default())
            .supports_role(Role::Review)
    );
    // The policy exception cannot grant a review permission profile to a dual listing.
    let registry: Registry = serde_json::from_value(json!([
        {"id":"first","adapter":"codex","model":"a","roles":["implement"]},
        {"id":"second","adapter":"codex","model":"b","roles":["implement","review"]}
    ]))?;
    assert!(matches!(
        registry.resolve(Some(&mut policy)),
        Err(WorkflowError::ProviderRole(_, Role::Review))
    ));
    policy.current.review.model = "a".into();
    assert!(matches!(
        registry.resolve(Some(&mut policy)),
        Err(WorkflowError::ReviewIndependence)
    ));
    policy.current.review.provider = "first".into();
    assert!(!policy.valid());
    Ok(())
}

#[test]
fn compatibility_keys_preserve_original_roles_only() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let executable = std::env::current_exe()?.canonicalize()?;
    let info = executable.metadata()?;
    let invocation = Invocation {
        command: Command::new(&executable),
        stdin: Vec::new(),
    };
    for (kind, original, other) in [
        (Provider::Claude, Role::Review, Role::Implement),
        (Provider::Codex, Role::Implement, Role::Review),
    ] {
        let model = selection(kind, "model");
        let adapter = Fixture {
            provider: kind,
            version: "1",
            reported: None,
            calls: std::cell::Cell::default(),
        };
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(&model)?);
        digest.update(executable.as_os_str().as_encoded_bytes());
        digest.update(info.dev().to_le_bytes());
        digest.update(info.ino().to_le_bytes());
        digest.update(info.ctime().to_le_bytes());
        digest.update(info.ctime_nsec().to_le_bytes());
        let old: [u8; 32] = digest.finalize().into();
        assert_eq!(model.cache_key(&adapter, &invocation, original), Some(old));
        assert_ne!(model.cache_key(&adapter, &invocation, other).unwrap(), old);
    }
    Ok(())
}
