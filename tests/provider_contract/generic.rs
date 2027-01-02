use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::Result;
use metaphor_factory::{
    provider::{Adapter, AuthStatus, Completion, Request, Role},
    registry::Registry,
    supervisor::{self, ExecutionError},
    workflow::Policy,
};
use serde_json::{Value, json};

const CALL_LIMIT: Duration = Duration::from_secs(120);

fn fixture(dir: &Path) -> Result<Value> {
    let program = dir.join("test cli");
    fs::write(
        &program,
        r#"#!/bin/sh
if test "$1" = --version; then echo 1.17.9; exit; fi
if test "$1" = file; then
    test -z "$(cat)" && test "$(cat "$2")" = fixture || exit 1
else
    test "$(cat)" = fixture || exit 1
fi
case "$1" in
    run)
        echo '{"type":"step_start","sessionID":"script"}'
        echo '{"type":"unrecognized"}'
        echo '{"type":"step_finish","part":{"reason":"tool-calls"}}'
        echo '{"type":"step_start","sessionID":"script"}'
        echo '{"type":"text","part":{"text":"done"}}'
        echo '{"type":"step_finish","part":{"reason":"stop"}}';;
    bad) echo 'bad line';;
    large|large-final) head -c 1048577 /dev/zero;;
    hang) exec sleep 30;;
    fail) echo done; exit 1;;
    valid-review) echo '{"summary":"done","findings":[]}';;
    review) echo '{"summary":"done","findings":[],"unchecked":true}';;
    *) printf 'done\nsecond line';;
esac
"#,
    )?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    let mut entry: Value = serde_json::from_str(include_str!("../../docs/opencode.json"))?;
    entry["executable"] = json!(program);
    entry["cli"]["min_free_memory_bytes"] = Value::Null;
    Ok(entry)
}

fn plain(dir: &Path, action: &str) -> Result<Value> {
    let mut entry = fixture(dir)?;
    entry["cli"]["output"] = json!("final");
    entry["cli"]["events"] = Value::Null;
    entry["cli"]["arguments"]["implement"] = json!([action, "{model}"]);
    Ok(entry)
}

fn registry(entry: &Value) -> serde_json::Result<Registry> {
    serde_json::from_value(json!([entry, {"id":"claude","adapter":"claude","roles":["review"]}]))
}

fn run(
    adapter: &mut dyn Adapter,
    root: &Path,
    role: Role,
    events: &mut Vec<&'static str>,
    limit: Duration,
) -> Result<Completion, ExecutionError> {
    let invocation = adapter.prepare(&Request {
        role,
        checkout: root,
        prompt: "fixture",
    })?;
    if role == Role::Implement {
        assert_eq!(invocation.command.get_current_dir(), Some(root));
    }
    supervisor::execute(
        adapter,
        invocation,
        limit,
        &AtomicBool::new(false),
        |event, _| {
            events.push(event);
            Ok(())
        },
    )
}

#[test]
fn configured_cli_contract_in_both_modes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    for entry in [fixture(dir)?, plain(dir, "plain")?] {
        let providers = registry(&entry)?;
        let mut adapter =
            providers.entries()[0].install(&metaphor_factory::spaces::Account::default());
        let session = if entry["cli"]["output"] == "final" {
            "unknown"
        } else {
            "script"
        };
        assert_eq!(adapter.permission_profile(false), "unknown");
        let mut events = vec![];
        let result = super::scripted_contract(
            &mut adapter,
            Role::Implement,
            dir,
            ("1.17.9", AuthStatus::Unknown, session),
            &mut events,
        )?;
        assert!(result.usage.is_none());
        assert_eq!(events.first(), Some(&"provider_started"));
        assert_eq!(events.last(), Some(&"provider_completed"));
        if entry["cli"]["output"] == "final" {
            assert_eq!(events.len(), 2);
            assert_eq!(result.output, "done\nsecond line");
        } else {
            assert_eq!(result.session, "script");
            assert_eq!(result.output, "done");
            assert_eq!(adapter.unknown_events(), 1);
        }
    }
    Ok(())
}

#[test]
fn private_input_is_removed_after_exit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut entry = plain(root.path(), "file")?;
    entry["cli"]["input"] = json!("file");
    entry["cli"]["arguments"]["implement"] = json!(["file", "{prompt_file}", "{model}"]);
    let providers = registry(&entry)?;
    let mut adapter = providers.entries()[0].install(&metaphor_factory::spaces::Account::default());
    let invocation = adapter.prepare(&Request {
        role: Role::Implement,
        checkout: root.path(),
        prompt: "fixture",
    })?;
    let path = std::path::PathBuf::from(invocation.command.get_args().nth(1).unwrap());
    assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
    assert_eq!(invocation.stdin, b"");
    supervisor::execute(
        &mut adapter,
        invocation,
        CALL_LIMIT,
        &AtomicBool::new(false),
        |_, _| Ok(()),
    )?;
    assert!(!path.exists());
    Ok(())
}

#[test]
fn malformed_large_stalled_and_failed_calls_are_rejected() -> Result<()> {
    let root = tempfile::tempdir()?;
    for action in ["bad", "large", "large-final", "hang", "fail", "review"] {
        let mut entry = plain(root.path(), action)?;
        if action == "bad" || action == "large" {
            entry["cli"]["output"] = json!("json_lines");
            entry["cli"]["events"] = fixture(root.path())?["cli"]["events"].clone();
        }
        let role = if action == "review" {
            entry["roles"] = json!(["review"]);
            entry["cli"]["arguments"] = json!({"review":[action,"{model}"]});
            Role::Review
        } else {
            Role::Implement
        };
        let providers = registry(&entry)?;
        let error = run(
            &mut providers.entries()[0].install(&metaphor_factory::spaces::Account::default()),
            root.path(),
            role,
            &mut vec![],
            if action == "hang" {
                Duration::from_secs(4)
            } else {
                CALL_LIMIT
            },
        )
        .unwrap_err();
        match action {
            "large" | "large-final" => assert!(matches!(error, ExecutionError::OutputLimit)),
            "hang" => assert!(matches!(error, ExecutionError::TimedOut)),
            _ => assert!(matches!(error, ExecutionError::Protocol(_))),
        }
    }
    Ok(())
}

#[test]
fn operator_controls_cannot_be_relaxed_by_a_policy() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut entry = fixture(root.path())?;
    for (field, value) in [
        ("environment", json!(["SERVICE_API_KEY"])),
        ("arguments", json!({"implement":["{prompt}","{model}"]})),
        ("endpoint", json!("http://127.0.0.1@outside.invalid:80")),
        ("endpoint", json!("http://192.0.2.1:80")),
    ] {
        let mut invalid = entry.clone();
        if field == "endpoint" {
            invalid["cli"]["arguments"]["implement"] = json!(["run", "{model}", "{endpoint}"]);
            invalid["cli"]["min_free_memory_bytes"] = json!(1);
            invalid["cli"]["endpoint"] = json!("http://127.0.0.1:8080");
            registry(&invalid)?;
        }
        invalid["cli"][field] = value;
        assert!(registry(&invalid).is_err());
    }
    entry["cli"]["environment"] = json!([]);
    entry["cli"]["isolation"] = json!("container");
    let providers = registry(&entry)?;
    let mut policy = Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"timeout_seconds":5,"attempts":1,"write_paths":["guide.md"],
        "gates":[{"name":"test","operation":{"kind":"native","program":"true","args":[]}}],
        "require_provider_isolation":true,
        "providers":{"current":{
            "implement":{"provider":entry["id"],"accepted_tool_version":"1.17.9"},
            "review":{"provider":"claude","model":"reader","accepted_tool_version":"1"}
        }}
    }))?)?;
    assert!(matches!(
        policy.resolve_providers(&providers),
        Err(metaphor_factory::workflow::WorkflowError::ProviderIsolation)
    ));
    assert!(
        providers.entries()[0]
            .check_requirements(true, &metaphor_factory::limits::Limits::new())
            .is_err()
    );
    entry["cli"]["isolation"] = json!("unknown");
    entry["cli"]["versions"] = json!(["2"]);
    assert!(
        registry(&entry)?.entries()[0]
            .install(&metaphor_factory::spaces::Account::default())
            .probe()
            .is_err()
    );
    entry["cli"]["versions"] = json!(["1.17.9"]);
    entry["cli"]["min_free_memory_bytes"] = json!(u64::MAX);
    let providers = registry(&entry)?;
    assert!(
        run(
            &mut providers.entries()[0].install(&metaphor_factory::spaces::Account::default()),
            root.path(),
            Role::Implement,
            &mut vec![],
            CALL_LIMIT
        )
        .is_err()
    );
    Ok(())
}

#[test]
#[ignore = "requires approval, a configured local model and external network blocking"]
fn live_opencode_documentation() -> Result<()> {
    let mut entry: Value = serde_json::from_str(include_str!("../../docs/opencode.json"))?;
    entry["executable"] = json!(std::env::var("FACTORY_OPENCODE")?);
    let model = std::env::var("FACTORY_LOCAL_MODEL")?;
    entry["model"] = json!(model);
    entry["cli"]["models"] = json!([model]);
    entry["cli"]["min_free_memory_bytes"] =
        json!(std::env::var("FACTORY_MIN_MEMORY")?.parse::<u64>()?);
    let root = tempfile::tempdir()?;
    let providers = registry(&entry)?;
    let mut adapter = providers.entries()[0].install(&metaphor_factory::spaces::Account::default());
    let invocation = adapter.prepare(&Request {
        role: Role::Implement,
        checkout: root.path(),
        prompt: "Create guide.md with the single heading '# Guide'. Reply done when finished.",
    })?;
    let completion = supervisor::execute(
        &mut adapter,
        invocation,
        Duration::from_secs(180),
        &AtomicBool::new(false),
        |_, _| Ok(()),
    )?;
    assert_ne!(completion.output.trim(), "");
    assert_eq!(
        fs::read_to_string(root.path().join("guide.md"))?.trim(),
        "# Guide"
    );
    Ok(())
}

#[test]
fn usage_limits_refuse_unmeasured_calls() -> Result<()> {
    use metaphor_factory::{run::TaskRef, store::Store};
    let root = tempfile::tempdir()?;
    let entry = fixture(root.path())?;
    for metric in ["tokens", "cost_usd"] {
        let limits = json!({"day":{(metric):100}});
        let mut limited = entry.clone();
        limited["limits"] = limits.clone();
        assert!(registry(&limited).is_err());
        let store = Store::open_for_write(&root.path().join(metric))?
            .with_limits(serde_json::from_value(limits)?);
        let id = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        let providers = registry(&entry)?;
        let request = Request {
            role: Role::Implement,
            checkout: root.path(),
            prompt: "fixture",
        };
        assert!(
            store
                .execute(
                    id,
                    &mut providers.entries()[0]
                        .install(&metaphor_factory::spaces::Account::default()),
                    &request,
                    CALL_LIMIT,
                    &AtomicBool::new(false)
                )
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn repository_files_are_never_cli_registrations_or_executables() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs::create_dir(&repo)?;
    fs::create_dir(repo.join(".git"))?;
    let config = root.path().join("operator.json");
    fs::write(&config, "{}")?;
    let tracked = repo.join("operator.json");
    fs::copy(&config, &tracked)?;
    let mut providers = registry(&fixture(root.path())?)?;
    assert!(providers.bind_cli(&tracked, root.path(), None).is_err());
    providers.bind_cli(&config, root.path(), None)?;
    let mut unsafe_cli = registry(&fixture(&repo)?)?;
    assert!(unsafe_cli.bind_cli(&config, root.path(), None).is_err());
    assert!(
        unsafe_cli.entries()[0]
            .install(&metaphor_factory::spaces::Account::default())
            .probe()
            .is_err()
    );
    Ok(())
}

#[test]
fn receipt_requires_offline_probe_and_binds_definition() -> Result<()> {
    use metaphor_factory::isolation::WorkerConfig;
    let root = tempfile::tempdir()?;
    let state = root.path();
    let config = state.join("operator.json");
    fs::write(&config, "{}")?;
    let program = state.join("engine");
    fs::write(
        &program,
        r#"#!/bin/sh
shift 4
case "$1" in
    info) echo '{"OSType":"linux","SecurityOptions":["name=rootless"],"MemTotal":8589934592}';;
    image) for image do :; done; echo "$image";;
    ps) exit 0;;
    run)
        case " $* " in *" --network=none "*) ;; *) exit 1;; esac
        case " $* " in
            *" --entrypoint /bin/sh "*) printf '4294967296\n0\n400000 100000\n1024\n';;
            *" --entrypoint /bin/cat "*) printf 'header\nheader\nlo: 0\n'
                if test -f "${0%/*}/external"; then echo 'eth0: 0'; fi;;
            *" --version "*) echo 1.17.9;;
            *) exit 1;;
        esac;;
    *) exit 1;;
esac
"#,
    )?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    let worker: WorkerConfig = serde_json::from_value(json!({
        "runtime":program,"socket":state.join("engine.sock"),"image":format!("sha256:{}","1".repeat(64))
    }))?;
    let mut entry = fixture(state)?;
    entry["cli"]["isolation"] = json!("container");
    entry["cli"]["environment"] = json!([]);
    let mut providers = registry(&entry)?;
    providers.bind_cli(&config, state, Some(&worker))?;
    let cancel = AtomicBool::new(false);
    let external = state.join("external");
    fs::write(&external, "")?;
    assert!(
        providers
            .test_isolation("opencode", &worker, &cancel)
            .is_err()
    );
    fs::remove_file(external)?;
    entry["receipt"] = json!(providers.test_isolation("opencode", &worker, &cancel)?);
    let mut verified = registry(&entry)?;
    verified.bind_cli(&config, state, Some(&worker))?;
    let image = worker.open()?;
    let adapter = verified.entries()[0]
        .install_for_run(&metaphor_factory::spaces::Account::default(), Some(&image));
    assert_eq!(adapter.permission_profile(false), "offline-container");
    assert_eq!(adapter.probe()?.version, "1.17.9");
    image.finish()?;
    entry["cli"]["version_args"] = json!(["-v"]);
    assert!(
        registry(&entry)?
            .bind_cli(&config, state, Some(&worker))
            .is_err()
    );
    Ok(())
}

#[test]
#[ignore = "requires an approved offline worker image with a self-contained local CLI"]
fn live_network_blocked_documentation() -> Result<()> {
    use metaphor_factory::isolation::WorkerConfig;
    let config = std::path::PathBuf::from(std::env::var("FACTORY_OFFLINE_CONFIG")?);
    let settings: Value = serde_json::from_slice(&fs::read(&config)?)?;
    let worker: WorkerConfig = serde_json::from_value(settings["unattended_worker"].clone())?;
    let state = config
        .parent()
        .unwrap()
        .join(settings["state_dir"].as_str().unwrap());
    let mut providers: Registry = serde_json::from_value(settings["providers"].clone())?;
    providers.bind_cli(&config, &state, Some(&worker))?;
    let name = std::env::var("FACTORY_OFFLINE_PROVIDER")?;
    let entry = providers.entries().iter().find(|e| e.id == name).unwrap();
    let image = worker.open()?;
    let result = (|| -> Result<()> {
        let mut adapter =
            entry.install_for_run(&metaphor_factory::spaces::Account::default(), Some(&image));
        assert_eq!(adapter.permission_profile(false), "offline-container");
        assert!(adapter.local_model());
        let root = tempfile::tempdir()?;
        let invocation = adapter.prepare(&Request {
            role: Role::Implement,
            checkout: root.path(),
            prompt: "Create guide.md with the single heading '# Guide'. Reply done when finished.",
        })?;
        assert!(
            invocation
                .command
                .get_args()
                .any(|arg| arg == "--network=none")
        );
        supervisor::execute(
            &mut adapter,
            invocation,
            Duration::from_secs(180),
            &AtomicBool::new(false),
            |_, _| Ok(()),
        )?;
        assert_eq!(
            fs::read_to_string(root.path().join("guide.md"))?.trim(),
            "# Guide"
        );
        Ok(())
    })();
    image.finish()?;
    result
}

#[test]
fn configured_reviewer_receives_only_the_patch_and_must_meet_the_schema() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut entry = plain(root.path(), "valid-review")?;
    entry["roles"] = json!(["review"]);
    entry["cli"]["arguments"] = json!({"review":["valid-review","{model}","{review_schema}"]});
    let providers = registry(&entry)?;
    let mut reviewer =
        providers.entries()[0].install(&metaphor_factory::spaces::Account::default());
    let result = run(
        &mut reviewer,
        root.path(),
        Role::Review,
        &mut vec![],
        CALL_LIMIT,
    )?;
    assert!(result.output.contains("done"));
    reviewer.require_criteria(true);
    assert!(
        run(
            &mut reviewer,
            root.path(),
            Role::Review,
            &mut vec![],
            CALL_LIMIT
        )
        .is_err()
    );
    Ok(())
}
