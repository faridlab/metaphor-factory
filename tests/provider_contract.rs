use std::path::Path;
use std::process::Command;

use metaphor_factory::provider::{
    Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError, Request, Role, Stream,
};

struct FakeProvider {
    available: bool,
    authentication: AuthStatus,
}

impl Adapter for FakeProvider {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        if !self.available {
            return Err(ProviderError::Unavailable {
                name: "fake",
                source: std::io::ErrorKind::NotFound.into(),
            });
        }
        Ok(Capabilities {
            features: metaphor_factory::provider::Features::default(),
            version: "1".to_owned(),
            roles: vec![Role::Implement],
            authentication: self.authentication,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        self.probe()?.require(request.role)?;
        let mut command = Command::new(request.checkout.join("scripted cli"));
        command.current_dir(request.checkout);
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

#[test]
fn run_contract_combines_events_and_exit_status() -> anyhow::Result<()> {
    let mut adapter = FakeProvider {
        available: true,
        authentication: AuthStatus::ReportedAvailable,
    };
    let mut stream = Stream::default();
    for line in [
        r#"{"event":"started","session":"test-session"}"#,
        r#"{"event":"progress"}"#,
        r#"{"event":"completed","output":"ready"}"#,
    ] {
        if let Some(event) = adapter.decode(line)? {
            stream.apply(event)?;
        }
    }
    assert!(matches!(
        adapter.decode("not JSON"),
        Err(ProviderError::Malformed(_))
    ));
    let complete = stream.finish(true)?;
    assert_eq!(complete.session, "test-session");
    assert_eq!(complete.output, "ready");
    assert!(complete.usage.is_none());
    assert_eq!(
        adapter.decode(r#"{"event":"failed"}"#)?,
        Some(Event::Failed { usage: None })
    );
    assert!(matches!(
        Stream::Failed {
            usage: None,
            disconnected: false
        }
        .finish(true),
        Err(ProviderError::Failed)
    ));
    assert!(matches!(
        Stream::default().finish(true),
        Err(ProviderError::Incomplete)
    ));
    assert!(matches!(
        Stream::Completed {
            session: "test".to_owned(),
            output: "ready".to_owned(),
            usage: None
        }
        .finish(false),
        Err(ProviderError::Failed)
    ));
    Ok(())
}

#[test]
fn invocation_respects_availability_and_capabilities() -> anyhow::Result<()> {
    let mut adapter = FakeProvider {
        available: false,
        authentication: AuthStatus::Unknown,
    };
    let mut request = Request {
        role: Role::Implement,
        checkout: Path::new("approved"),
        prompt: "synthetic task",
    };
    assert!(matches!(
        adapter.prepare(&request),
        Err(ProviderError::Unavailable { .. })
    ));
    adapter.available = true;
    request.role = Role::Review;
    assert!(matches!(
        adapter.prepare(&request),
        Err(ProviderError::UnsupportedRole(Role::Review))
    ));
    request.role = Role::Implement;
    adapter.authentication = AuthStatus::ReportedUnavailable;
    assert!(matches!(
        adapter.prepare(&request),
        Err(ProviderError::AuthenticationUnavailable)
    ));
    adapter.authentication = AuthStatus::ReportedAvailable;
    let invocation = adapter.prepare(&request)?;
    assert_eq!(invocation.command.get_current_dir(), Some(request.checkout));
    assert_eq!(invocation.stdin, request.prompt.as_bytes());
    Ok(())
}

#[cfg(unix)]
fn scripted_contract(
    adapter: &mut dyn Adapter,
    role: Role,
    root: &Path,
    (version, authentication, session): (&str, AuthStatus, &str),
    events: &mut Vec<&'static str>,
) -> anyhow::Result<metaphor_factory::provider::Completion> {
    let caps = adapter.probe()?;
    assert_eq!(caps.roles, [role]);
    assert_eq!(caps.version, version);
    assert_eq!(caps.authentication, authentication);
    let report = serde_json::to_value(&caps)?;
    for feature in ["structured_output", "resume", "usage", "model_selection"] {
        assert!(matches!(
            report[feature].as_str(),
            Some("supported" | "unsupported" | "unknown")
        ));
    }
    if !adapter.final_output() {
        assert!(adapter.decode("invalid").is_err());
    }
    let mut request = Request {
        role: if role == Role::Review {
            Role::Implement
        } else {
            Role::Review
        },
        checkout: root,
        prompt: "fixture",
    };
    assert!(matches!(
        adapter.prepare(&request),
        Err(ProviderError::UnsupportedRole(_))
    ));
    request.role = role;
    let invocation = adapter.prepare(&request)?;
    assert_eq!(invocation.command.get_current_dir(), Some(root));
    assert_eq!(invocation.stdin, b"fixture");
    let result = metaphor_factory::supervisor::execute(
        adapter,
        invocation,
        std::time::Duration::from_secs(120),
        &std::sync::atomic::AtomicBool::new(false),
        |name, _| {
            events.push(name);
            Ok(())
        },
    )?;
    assert_eq!(result.session, session);
    assert!(result.output.contains("done"));
    Ok(result)
}

#[cfg(unix)]
#[test]
fn every_adapter_obeys_the_scripted_contract() -> anyhow::Result<()> {
    use metaphor_factory::registry::Registry;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn exercise(adapter: &mut dyn Adapter, role: Role, root: &Path) -> anyhow::Result<()> {
        assert!(!adapter.final_output());
        scripted_contract(
            adapter,
            role,
            root,
            ("1", AuthStatus::ReportedAvailable, "script"),
            &mut vec![],
        )?;
        Ok(())
    }
    let root = tempfile::tempdir()?;
    let executable = root.path().join("scripted cli");
    std::fs::write(
        &executable,
        r#"#!/bin/sh
case "$1" in
 --version) case "$0" in *codex) echo 'codex-cli 1';; *) echo '1 (Claude Code)';; esac; exit;;
 --help) echo '--restricted --safe-mode --strict-mcp-config --no-session-persistence --json-schema --tools stream-json'; exit;;
 auth) echo '{"loggedIn":true}'; exit;;
 login) exit 0;;
esac
test "$(cat)" = fixture || exit 1
case "$1" in
 --ask-for-approval)
 echo '{"type":"thread.started","thread_id":"script"}'
 echo '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}'
 echo '{"type":"turn.completed"}';;
 --print)
 echo '{"type":"system","subtype":"init","session_id":"script"}'
 echo '{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"done","findings":[]}}';;
 *)
 echo '{"event":"started","session":"script"}'
 echo '{"event":"completed","output":"done"}';;
esac
"#,
    )?;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))?;
    let codex = root.path().join("test-codex");
    std::fs::copy(&executable, &codex)?;
    let registry: Registry = serde_json::from_value(json!([
        {"id":"writer","adapter":"codex","executable":codex,"roles":["implement"]},
        {"id":"reader","adapter":"claude","executable":executable,"roles":["review"]}
    ]))?;
    assert_eq!(
        registry.entries().len(),
        Registry::default().entries().len()
    );
    for (entry, role) in registry
        .entries()
        .iter()
        .zip([Role::Implement, Role::Review])
    {
        exercise(
            &mut entry.install(&metaphor_factory::spaces::Account::default()),
            role,
            root.path(),
        )?;
    }
    exercise(
        &mut FakeProvider {
            available: true,
            authentication: AuthStatus::ReportedAvailable,
        },
        Role::Implement,
        root.path(),
    )?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn registry_rejects_credentials_invalid_paths_and_ambiguous_ids() {
    use metaphor_factory::registry::Registry;
    use serde_json::json;
    let good = json!({"id":"west","adapter":"codex","roles":["implement"]});
    let token = format!("ghp_{}", "A7".repeat(16));
    for (key, value) in [
        ("token", json!("hidden")),
        ("adapter", json!("other")),
        ("id", json!(token)),
        ("model", json!(token)),
        ("executable", json!(format!("/bin/{token}"))),
        ("executable", json!("./script")),
        ("roles", json!(["owner"])),
        ("limits", json!({"run":{"key":"bad"}})),
    ] {
        let mut entry = good.clone();
        entry[key] = value;
        assert!(
            serde_json::from_value::<Registry>(json!([entry])).is_err(),
            "{key}"
        );
    }
    assert!(serde_json::from_value::<Registry>(json!([good, good])).is_err());
}

#[cfg(unix)]
#[test]
fn registered_context_reviewer_forwards_both_schema_switches() -> anyhow::Result<()> {
    use metaphor_factory::registry::Registry;
    use serde_json::{Value, json};

    let registry: Registry = serde_json::from_value(json!([{
        "id":"reader", "adapter":"claude", "executable":"/fixture/claude",
        "roles":["review"], "limits":{"run":{"attempts":1}}
    }]))?;
    let mut reviewer = registry.entries()[0].install(&metaphor_factory::spaces::Account::default());
    for enabled in [true, false] {
        reviewer.require_criteria(true);
        reviewer.require_resolutions(enabled);
        let context = reviewer.context_reviewer()?;
        assert_eq!(context.provider_id(), "reader");
        assert_eq!(context.adapter_name(), "claude");
        assert_eq!(context.permission_profile(false), "filtered-read-only");
        assert!(context.extra_limits().is_some());
        let call = context.prepare_probed(
            &Request {
                role: Role::Review,
                checkout: Path::new("."),
                prompt: "fixture",
            },
            None,
            false,
        )?;
        assert_eq!(call.command.get_program(), "/fixture/claude");
        let mut args = call.command.get_args();
        args.find(|arg| *arg == "--json-schema").unwrap();
        let schema: Value = serde_json::from_str(args.next().unwrap().to_str().unwrap())?;
        let required = schema["required"].as_array().unwrap();
        assert!(required.iter().any(|key| key == "criteria"));
        assert_eq!(required.iter().any(|key| key == "resolutions"), enabled);
    }
    Ok(())
}

#[cfg(unix)]
#[path = "provider_contract/generic.rs"]
mod generic;
