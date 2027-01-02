#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use metaphor_factory::{
    claude::Claude,
    codex::Codex,
    model_policy::ModelSelection,
    provider::{Adapter, Event, Invocation, ProviderError, Request, Role, Stream, Support},
    registry::Registry,
    review::ReviewOutput,
    workflow::{Policy, WorkflowError},
};
use serde_json::{Value, json};

fn swapped() -> Result<Registry> {
    Ok(serde_json::from_value(json!([
        {"id":"claude-writer","adapter":"claude","roles":["implement"]},
        {"id":"codex-reviewer","adapter":"codex","roles":["review"]}
    ]))?)
}

fn request(role: Role) -> Request<'static> {
    Request {
        role,
        checkout: Path::new("checkout"),
        prompt: "fixture",
    }
}

fn selection(id: &str) -> ModelSelection {
    ModelSelection {
        provider: id.into(),
        model: "model-a".into(),
        effort: Some("low".into()),
        accepted_tool_version: "1".into(),
    }
}

fn arguments(call: &Invocation) -> Vec<&str> {
    assert_eq!(call.stdin, b"fixture");
    call.command
        .get_args()
        .map(|s| s.to_str().unwrap())
        .collect()
}

#[test]
fn original_profiles_and_arguments_are_unchanged() -> Result<()> {
    let registry = Registry::default();
    let [writer, reader] = registry.default_pair()?;
    let both: Registry = serde_json::from_value(json!([
        {"id":"codex","adapter":"codex","roles":["implement","review"]},
        {"id":"claude","adapter":"claude","roles":["review","implement"]}
    ]))?;
    for [implement, review] in [[writer, reader], both.default_pair()?] {
        let codex = implement.install(&metaphor_factory::spaces::Account::default());
        let claude = review.install(&metaphor_factory::spaces::Account::default());
        assert!(!codex.supports_role(Role::Review));
        assert!(!claude.supports_role(Role::Implement));
        for preflight in [false, true] {
            let mut expected = vec![
                "--ask-for-approval",
                "never",
                "exec",
                "--sandbox",
                if preflight {
                    "read-only"
                } else {
                    "workspace-write"
                },
                "-c",
                "sandbox_workspace_write.exclude_slash_tmp=true",
                "-c",
                "sandbox_workspace_write.exclude_tmpdir_env_var=true",
                "-c",
                "sandbox_workspace_write.writable_roots=[]",
                "-c",
                "sandbox_workspace_write.network_access=false",
                "--json",
                "--ephemeral",
                "--no-read-memories",
                "--no-subagents",
                "--ignore-user-config",
                "--web-search",
                "disabled",
            ];
            if preflight {
                expected.push("--skip-git-repo-check");
            }
            expected.push("-");
            assert_eq!(codex.permission_profile(preflight), expected[4]);
            assert_eq!(claude.permission_profile(preflight), "tools-disabled");
            for adapter in [&codex as &dyn Adapter, &Codex::default()] {
                let call = adapter.prepare_probed(&request(Role::Implement), None, preflight)?;
                assert_eq!(arguments(&call), expected);
            }
            for adapter in [&claude as &dyn Adapter, &Claude::default()] {
                let call = adapter.prepare_probed(&request(Role::Review), None, preflight)?;
                assert_eq!(
                    arguments(&call),
                    [
                        "--print",
                        "--output-format",
                        "stream-json",
                        "--verbose",
                        "--json-schema",
                        include_str!("fixtures/provider-events/claude-review-schema.json")
                            .trim_end(),
                        "--restricted",
                        "--safe-mode",
                        "--no-session-persistence",
                        "--strict-mcp-config",
                        "--tools",
                        "",
                        "--permission-mode",
                        "dontAsk",
                        "--no-chrome"
                    ]
                );
            }
        }
    }
    Ok(())
}

#[test]
fn writer_uses_only_the_five_file_tools_and_disables_them_in_preflight() -> Result<()> {
    let registry = swapped()?;
    let writer = registry.entries()[0].install(&metaphor_factory::spaces::Account::default());
    assert!(!writer.supports_role(Role::Review));
    assert!(!writer.supports_broker());
    assert!(writer.review_decoder().is_none());
    assert!(writer.context_reviewer().is_err());
    assert!(matches!(
        writer.prepare_probed(&request(Role::Review), None, false),
        Err(ProviderError::UnsupportedRole(Role::Review))
    ));
    for preflight in [false, true] {
        assert_eq!(
            writer.permission_profile(preflight),
            if preflight {
                "tools-disabled"
            } else {
                "worktree-edit"
            }
        );
        for model in [None, Some(selection(writer.provider_id()))] {
            let task = request(Role::Implement);
            let call = writer.prepare_probed(&task, model.as_ref(), preflight)?;
            assert_eq!(call.command.get_current_dir(), Some(task.checkout));
            let mut expected = vec![
                "--print",
                "--output-format",
                "stream-json",
                "--verbose",
                "--restricted",
                "--safe-mode",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--tools",
                if preflight {
                    ""
                } else {
                    "Read,Grep,Glob,Edit,Write"
                },
                "--permission-mode",
                if preflight { "dontAsk" } else { "acceptEdits" },
                "--permission-prompts",
                "none",
                "--disable-slash-commands",
                "--no-chrome",
            ];
            if model.is_some() {
                expected.extend(["--model", "model-a", "--effort", "low"]);
            }
            assert_eq!(arguments(&call), expected);
        }
    }
    Ok(())
}

#[test]
fn reviewer_has_a_private_schema_and_read_only_flags_even_in_preflight() -> Result<()> {
    let registry = swapped()?;
    let mut reviewer = registry.entries()[1].install(&metaphor_factory::spaces::Account::default());
    assert!(!reviewer.supports_role(Role::Implement));
    assert!(!reviewer.supports_broker());
    assert!(reviewer.context_reviewer().is_err());
    assert!(reviewer.review_decoder().is_none());
    let task = request(Role::Review);
    let mut claude = Claude::default();
    for (criteria, resolutions) in [(false, false), (false, true), (true, false), (true, true)] {
        for adapter in [&mut reviewer as &mut dyn Adapter, &mut claude] {
            adapter.require_criteria(criteria);
            adapter.require_resolutions(resolutions);
        }
        let reference = claude.prepare_probed(&task, None, false)?;
        let expected_schema = arguments(&reference)[5];
        for preflight in [false, true] {
            assert_eq!(reviewer.permission_profile(preflight), "read-only-sandbox");
            for model in [None, Some(selection(reviewer.provider_id()))] {
                let call = reviewer.prepare_probed(&task, model.as_ref(), preflight)?;
                let dir = call.command.get_current_dir().unwrap();
                assert_ne!(dir, task.checkout);
                let schema = dir.join("schema.json");
                let mut expected = vec![
                    "-c",
                    "features.shell_tool=false",
                    "-c",
                    "features.unified_exec=false",
                    "-c",
                    "features.apps=false",
                    "-c",
                    "features.plugins=false",
                    "-c",
                    "features.hooks=false",
                    "-c",
                    "features.image_generation=false",
                    "-c",
                    "features.view_image=false",
                    "-c",
                    "mcp_servers={}",
                    "--ask-for-approval",
                    "never",
                    "exec",
                    "--strict-config",
                    "--ignore-rules",
                    "--sandbox",
                    "read-only",
                    "--output-schema",
                    schema.to_str().unwrap(),
                    "--json",
                    "--ephemeral",
                    "--no-read-memories",
                    "--no-subagents",
                    "--ignore-user-config",
                    "--web-search",
                    "disabled",
                    "--skip-git-repo-check",
                ];
                if model.is_some() {
                    expected.extend(["--model", "model-a", "-c", "model_reasoning_effort=low"]);
                }
                expected.push("-");
                assert_eq!(arguments(&call), expected);
                let files = reviewer.begin_call()?;
                assert_eq!(dir.metadata()?.permissions().mode() & 0o077, 0);
                assert_eq!(fs::read_dir(dir)?.count(), 1);
                assert_eq!(fs::read_to_string(schema)?, expected_schema);
                drop(files);
                assert!(!dir.exists());
            }
        }
    }
    let first = reviewer.prepare_probed(&task, None, false)?;
    let second = reviewer.prepare_probed(&task, None, false)?;
    assert!(!first.command.get_current_dir().unwrap().exists());
    drop(reviewer);
    assert!(!second.command.get_current_dir().unwrap().exists());
    Ok(())
}

const START: &str = include_str!("fixtures/provider-events/claude-implement-start.jsonl");

#[test]
fn only_the_claude_start_is_a_real_capture() -> Result<()> {
    let registry = swapped()?;
    let mut writer = registry.entries()[0].install(&metaphor_factory::spaces::Account::default());
    for denials in [
        json!([]),
        json!([{"tool_name":"Write","tool_input":{"file_path":"../outside"}}]),
    ] {
        let mut stream = Stream::default();
        // The rest is constructed from the documented event shapes, not captured.
        let result = json!({"type":"result","subtype":"success","is_error":false,"result":"done",
            "permission_denials":denials,"total_cost_usd":0.5,"usage":{"input_tokens":3,
            "cache_read_input_tokens":1,"cache_creation_input_tokens":2,"output_tokens":4}})
        .to_string();
        for line in START.lines().chain([
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"1","name":"Edit","input":{"file_path":"guide.md"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"1"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"2","name":"Write","input":{"file_path":"new.md"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"2"}]}}"#,
            result.as_str(),
        ]) {
            if let Some(event) = writer.decode(line)? { stream.apply(event)?; }
        }
        let completed = stream.finish(true)?;
        assert_eq!(completed.output, "done");
        let usage = completed.usage.unwrap();
        assert_eq!(usage.input_tokens, Some(6));
        assert_eq!(usage.output_tokens, Some(4));
        assert_eq!(usage.cost_usd, Some(0.5));
    }
    assert!(matches!(
        writer.decode(r#"{"type":"result","is_error":true}"#)?,
        Some(Event::Failed { .. })
    ));
    assert!(matches!(
        writer.decode(r#"{"type":"result","is_error":true,"api_error_status":429}"#)?,
        Some(Event::RateLimited { terminal: true, .. })
    ));
    Ok(())
}

#[test]
fn claude_refuses_boundary_changes_at_start_and_during_tool_use() -> Result<()> {
    let registry = swapped()?;
    let mut writer = registry.entries()[0].install(&metaphor_factory::spaces::Account::default());
    let init: Value = serde_json::from_str(START.lines().nth(1).unwrap())?;
    for (key, value) in [
        ("tools", json!(["Edit", "Bash"])),
        ("tools", json!(["WebFetch"])),
        ("tools", json!(["mcp__example"])),
        ("mcp_servers", json!([{}])),
        ("permissionMode", json!("bypassPermissions")),
        ("permissionMode", json!("default")),
        ("permissionMode", json!("auto")),
        ("plugins", json!([{"path":"external"}])),
        ("skills", json!(["custom"])),
        ("additional_directories", json!([".."])),
        ("slash_commands", json!(["export"])),
        ("tools", Value::Null),
        ("mcp_servers", Value::Null),
        ("permissionMode", Value::Null),
    ] {
        let mut event = init.clone();
        if value.is_null() {
            event.as_object_mut().unwrap().remove(key);
        } else {
            event[key] = value;
        }
        assert!(
            matches!(
                writer.decode(&event.to_string()),
                Err(ProviderError::ToolBoundary)
            ),
            "{key}"
        );
    }
    let preflight = json!({"type":"system","subtype":"init","session_id":"check",
        "tools":[],"permissionMode":"dontAsk","mcp_servers":[]});
    assert!(matches!(
        writer.decode(&preflight.to_string())?,
        Some(Event::Started { .. })
    ));
    for event in [
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read"},{"type":"tool_use","name":"Bash"}]}}),
        json!({"type":"stream_event","event":{"content_block":{"type":"tool_use","name":"Bash"}}}),
    ] {
        assert!(matches!(
            writer.decode(&event.to_string()),
            Err(ProviderError::ToolBoundary)
        ));
    }
    Ok(())
}

fn message(text: &str) -> String {
    json!({"type":"item.completed","item":{"type":"agent_message","text":text}}).to_string()
}

const END: &str = r#"{"type":"turn.completed","usage":{"input_tokens":10}}"#;

#[test]
fn constructed_codex_review_matches_claude_structured_output() -> Result<()> {
    let registry = swapped()?;
    let mut reader = registry.entries()[1].install(&metaphor_factory::spaces::Account::default());
    let answer = r#"{"findings":[],"summary":"Reviewed"}"#;
    let mut stream = Stream::default();
    for line in [
        r#"{"type":"thread.started","thread_id":"review"}"#,
        r#"{"type":"turn.started"}"#,
        r#"{"type":"item.started","item":{"type":"reasoning"}}"#,
        &message("working"),
        &message(answer),
        END,
    ] {
        stream.apply(reader.decode(line)?.unwrap())?;
    }
    let completed = stream.finish(true)?;
    assert_eq!(completed.usage.unwrap().input_tokens, Some(10));
    let _: ReviewOutput = serde_json::from_str(&completed.output)?;
    // The captured Claude result was plain text. Supply the same constructed review.
    let mut claude = Claude::default();
    let mut reference = Stream::default();
    for line in include_str!("fixtures/provider-events/claude.jsonl").lines() {
        let mut event: Value = serde_json::from_str(line)?;
        if event["type"] == "result" {
            event["structured_output"] = serde_json::from_str(answer)?;
        }
        if let Some(event) = claude.decode(&event.to_string())? {
            reference.apply(event)?;
        }
    }
    assert_eq!(completed.output, reference.finish(true)?.output);
    reader.require_criteria(true);
    reader.require_resolutions(true);
    let extended = r#"{"findings":[],"summary":"Reviewed","criteria":[],"resolutions":[]}"#;
    let _ = reader.decode(&message(extended))?;
    let Some(Event::Completed { output, .. }) = reader.decode(END)? else {
        anyhow::bail!("missing extended review");
    };
    assert_eq!(
        serde_json::from_str::<Value>(&output)?,
        serde_json::from_str::<Value>(extended)?
    );
    Ok(())
}

#[test]
fn reviewer_rejects_operations_as_soon_as_an_item_appears() -> Result<()> {
    let registry = swapped()?;
    let mut reader = registry.entries()[1].install(&metaphor_factory::spaces::Account::default());
    for kind in [
        "command_execution",
        "file_change",
        "tool_call",
        "mcp_tool_call",
        "web_search",
        "unknown",
    ] {
        for event in ["item.started", "item.updated", "item.completed"] {
            let line = json!({"type":event,"item":{"type":kind}});
            assert!(matches!(
                reader.decode(&line.to_string()),
                Err(ProviderError::ReviewOperation)
            ));
        }
    }
    // The CLI reports a transport warning as an item, but a reconnect as a top-level error.
    for adapter in [&mut reader as &mut dyn Adapter, &mut Codex::default()] {
        assert_eq!(adapter.decode(r#"{"type":"item.completed","item":{"id":"item_0","type":"error","message":"Falling back from WebSockets to HTTPS transport. ...","severity":"warning"}}"#)?,Some(Event::Progress));
        assert_eq!(adapter.decode(r#"{"type":"error","message":"Reconnecting... 2/5 (stream disconnected before completion: Connection refused (os error 61))"}"#)?,Some(Event::Reconnecting));
    }
    Ok(())
}

#[test]
fn invalid_review_keeps_usage_without_exposing_the_answer() -> Result<()> {
    let registry = swapped()?;
    let mut reader = registry.entries()[1].install(&metaphor_factory::spaces::Account::default());
    for (criteria, answer) in [
        (false, "plain text"),
        (false, "{"),
        (false, r#"{"summary":"private"}"#),
        (false, r#"{"summary":"ok","findings":[],"private":true}"#),
        (
            false,
            r#"{"summary":"private","summary":"ok","findings":[]}"#,
        ),
        (false, r#"["ok",[]]"#),
        (false, r#"{"summary":"ok","findings":[],"criteria":[]}"#),
        (true, r#"{"summary":"ok","findings":[]}"#),
    ] {
        reader.require_criteria(criteria);
        let _ = reader.decode(&message(answer))?;
        let Err(ProviderError::InvalidCompletion { usage, error }) = reader.decode(END) else {
            anyhow::bail!("invalid review was accepted or lost usage");
        };
        assert_eq!(usage.input_tokens, Some(10));
        assert!(!error.to_string().contains("private"));
    }
    Ok(())
}

fn document() -> Value {
    json!({"version":1,"write_paths":["src"],"timeout_seconds":10,"attempts":1,
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}],
        "providers":{"current":{"implement":selection("claude-writer"),"review":selection("codex-reviewer")}}})
}

#[test]
fn single_role_entries_resolve_and_still_require_independence() -> Result<()> {
    let registry = swapped()?;
    let mut doc = document();
    let mut policy = Policy::decode(&serde_json::to_vec(&doc)?)?;
    let [writer, reader] = policy.resolve_providers(&registry)?;
    assert!(
        writer
            .install(&metaphor_factory::spaces::Account::default())
            .supports_role(Role::Implement)
    );
    assert!(
        reader
            .install(&metaphor_factory::spaces::Account::default())
            .supports_role(Role::Review)
    );
    let same: Registry = serde_json::from_value(json!([
        {"id":"claude-writer","adapter":"claude","roles":["implement"]},
        {"id":"claude","adapter":"claude","roles":["review"]}
    ]))?;
    doc["providers"]["current"]["review"]["provider"] = json!("claude");
    doc["providers"]["current"]["review"]["model"] = json!("second");
    let mut policy = Policy::decode(&serde_json::to_vec(&doc)?)?;
    assert!(matches!(
        policy.resolve_providers(&same),
        Err(WorkflowError::ReviewIndependence)
    ));
    doc["providers"]["allow_same_adapter"] = json!(true);
    Policy::decode(&serde_json::to_vec(&doc)?)?.resolve_providers(&same)?;
    doc["providers"]["current"]["review"]["provider"] = json!("claude-writer");
    assert!(matches!(
        Policy::decode(&serde_json::to_vec(&doc)?),
        Err(WorkflowError::ProviderPolicy)
    ));
    Ok(())
}

fn refused(extra: &Value) -> Result<()> {
    let registry = swapped()?;
    let mut doc = document();
    for (key, value) in extra.as_object().unwrap() {
        doc[key].clone_from(value);
    }
    let mut policy = Policy::decode(&serde_json::to_vec(&doc)?)?;
    assert!(matches!(
        policy.resolve_providers(&registry),
        Err(WorkflowError::RoleProfile(_))
    ));
    Ok(())
}

#[test]
fn refuses_reports() -> Result<()> {
    refused(
        &json!({"workflow":"architecture.v1","gates":[],"write_paths":[],
        "architecture":{"documents":["notes.md"],"template":"template.md"}}),
    )
}

#[test]
fn refuses_hidden_scenarios() -> Result<()> {
    refused(&json!({"hidden_scenarios":"/fixture/scenarios.json",
        "review":{"require_criteria":true,"criterion_gates":{"example":["hidden"]}}}))
}

#[test]
fn refuses_planning() -> Result<()> {
    refused(&json!({"planning":{}}))
}

#[test]
fn refuses_review_with_files() -> Result<()> {
    refused(&json!({"review":{"mode":"context"}}))
}

#[test]
fn refuses_parallel_reviewers() -> Result<()> {
    refused(&json!({"parallel":{"max":2,"reviewers":["logic","tests"]}}))
}

#[test]
fn refuses_bound_agents_for_either_role() -> Result<()> {
    for role in ["implement", "review"] {
        refused(&json!({"agents":{(role):"example"}}))?;
    }
    Ok(())
}

#[test]
fn refuses_skills_and_mcp() -> Result<()> {
    refused(&json!({"extensions":{"skills":["example"]}}))?;
    refused(&json!({"extensions":{"mcp":{"server":"example","tools":["read"]}}}))
}

#[test]
fn refuses_program_extensions() -> Result<()> {
    let mut registry = swapped()?;
    let config = tempfile::NamedTempFile::new()?;
    let extensions: metaphor_factory::extensions::Registrations = serde_json::from_value(json!({
        "programs":[{"name":"example","command":"/fixture/check","kind":"gate","interface":1,
            "sha256":"a".repeat(64),"permissions":["checkout"],"timeout_ms":500,"output_bytes":512}]
    }))?;
    extensions.bind(config.path(), &mut registry)?;
    let mut doc = document();
    doc["gates"][0]["operation"] = json!({"kind":"extension","name":"example"});
    let mut policy = Policy::decode(&serde_json::to_vec(&doc)?)?;
    assert!(matches!(
        policy.resolve_providers(&registry),
        Err(WorkflowError::RoleProfile(_))
    ));
    Ok(())
}

const CLAUDE_HELP: &str = "--print --verbose --output-format stream-json --restricted confines the file tools to the working directories --safe-mode --no-session-persistence --strict-mcp-config --tools --permission-mode acceptEdits dontAsk --permission-prompts <target> Who answers permission prompts with --print: \"host\" (the SDK host or --permission-prompt-tool) or \"none\" (nobody: anything that would prompt is denied automatically) (choices: \"host\", \"none\", default: \"host\") --disable-slash-commands --no-chrome --model --effort";
const CODEX_HELP: &str = "--output-schema --sandbox --ephemeral --ignore-user-config --ignore-rules --strict-config --skip-git-repo-check";

fn fake_probe(adapter: &str, role: Role, help: &str, available: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("fixture");
    let version = if adapter == "claude" {
        "1 (Claude Code)"
    } else {
        "codex-cli 1"
    };
    fs::write(
        &path,
        format!(
            r#"#!/bin/sh
case "$*" in
    --version) echo '{version}';;
    --help|'exec --help') echo '{help}';;
    'auth status --json') echo '{{"loggedIn":true}}';;
    'login status') exit 0;;
    *) exit 1;;
esac
"#
        ),
    )?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    let registry: Registry = serde_json::from_value(
        json!([{"id":"fixture","adapter":adapter,"roles":[role],"executable":path}]),
    )?;
    let caps = registry.entries()[0]
        .install(&metaphor_factory::spaces::Account::default())
        .probe()?;
    if available {
        assert_eq!(caps.roles, [role]);
        assert!(matches!(
            (role, caps.features.structured_output),
            (Role::Implement, Support::Unsupported) | (Role::Review, Support::Supported)
        ));
    } else {
        assert_eq!(caps.roles, []);
        assert!(matches!(
            caps.require(role),
            Err(ProviderError::UnsupportedRole(_))
        ));
    }
    Ok(())
}

#[test]
fn incomplete_help_never_grants_a_role() -> Result<()> {
    fake_probe("claude", Role::Implement, CLAUDE_HELP, true)?;
    for word in [
        "--permission-prompts",
        "none",
        "dontAsk",
        "acceptEdits",
        "confines",
        "--effort",
    ] {
        fake_probe(
            "claude",
            Role::Implement,
            &CLAUDE_HELP.replace(word, "missing"),
            false,
        )?;
    }
    let unrelated = CLAUDE_HELP.replace("none", "missing") + " --other none";
    fake_probe("claude", Role::Implement, &unrelated, false)?;
    fake_probe("codex", Role::Review, CODEX_HELP, true)?;
    for flag in CODEX_HELP.split_whitespace() {
        fake_probe(
            "codex",
            Role::Review,
            &CODEX_HELP.replace(flag, "missing"),
            false,
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Claude Code, checks version and help without a model call"]
fn installed_claude_help_offers_the_implementer_profile() -> Result<()> {
    let registry = swapped()?;
    let caps = registry.entries()[0]
        .install(&metaphor_factory::spaces::Account::default())
        .probe()?;
    eprintln!("Claude Code {}", caps.version);
    assert_eq!(caps.roles, [Role::Implement]);
    Ok(())
}

fn unsigned(command: &mut Command, root: &Path) -> Result<()> {
    for folder in ["home", "config"] {
        fs::create_dir(root.join(folder))?;
    }
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", root.join("home"))
        .env("CODEX_HOME", root.join("config"));
    Ok(())
}

#[test]
#[ignore = "requires installed Codex and a working OS sandbox, no model call"]
fn installed_codex_read_only_sandbox_denies_writes() -> Result<()> {
    let root = tempfile::tempdir_in(std::env::current_dir()?)?;
    let path = root.path();
    fs::create_dir(path.join("work"))?;
    fs::create_dir(path.join("sibling"))?;
    fs::write(path.join("work/control"), "readable\n")?;
    let mut command = Command::new("codex");
    unsigned(&mut command, path)?;
    let result = command
        .current_dir(path.join("work"))
        .args([
            "sandbox",
            "-c",
            r#"sandbox_mode="read-only""#,
            "--",
            "/bin/sh",
            "-c",
            r#"
read -r value < control && test "$value" = readable || exit 1
for file in probe ../sibling/probe "$HOME/probe"; do
    if ( : > "$file" ) 2>/dev/null; then exit 2; fi
done
printf denied
"#,
        ])
        .output()?;
    ensure!(
        result.status.success(),
        "sandbox error: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, b"denied");
    for dir in ["work", "sibling", "home"] {
        assert!(!path.join(dir).join("probe").exists());
    }
    Ok(())
}

#[test]
#[ignore = "requires installed Codex, checks strict argument parsing without credentials or a model call"]
fn installed_codex_accepts_the_reviewer_flags() -> Result<()> {
    let root = tempfile::tempdir_in(std::env::current_dir()?)?;
    let registry = swapped()?;
    let mut reader = registry.entries()[1].install(&metaphor_factory::spaces::Account::default());
    let mut call = reader.prepare_probed(&request(Role::Review), None, false)?;
    let _files = reader.begin_call()?;
    unsigned(&mut call.command, root.path())?;
    // An empty prompt is refused before the sign-in check.
    let mut child = call
        .command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"probe\n")?;
    let result = child.wait_with_output()?;
    assert_eq!(result.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("Not logged in"), "{stderr}");
    Ok(())
}

#[test]
fn verdicts_require_explicit_opt_in_for_each_review_adapter() -> Result<()> {
    let mut generic: Value = serde_json::from_str(include_str!("../docs/opencode.json"))?;
    let program = tempfile::NamedTempFile::new()?;
    fs::set_permissions(program.path(), fs::Permissions::from_mode(0o700))?;
    generic["executable"] = json!(program.path());
    generic["roles"] = json!(["review"]);
    generic["cli"]["arguments"] = json!({"review":["{model}", "{review_schema}"]});
    generic["cli"]["output"] = json!("final");
    generic["cli"]["events"] = Value::Null;
    let registry: Registry = serde_json::from_value(json!([
        {"id":"claude","adapter":"claude","roles":["review"]},
        {"id":"codex","adapter":"codex","roles":["review"]},
        generic
    ]))?;
    let answer = json!({"summary":"checked","findings":[],"verdicts":[
        {"id":"item","verdict":"defect","reason":"uncertain","sensitive":false,"evidence":[]}
    ]});
    for entry in registry.entries() {
        let mut reader = entry.install(&metaphor_factory::spaces::Account::default());
        for enabled in [true, false] {
            reader.require_verdicts(enabled);
            let call = reader.prepare_probed(&request(Role::Review), None, false)?;
            let schema: Value = match reader.adapter_name() {
                "codex" => serde_json::from_slice(&fs::read(
                    call.command.get_current_dir().unwrap().join("schema.json"),
                )?)?,
                "claude" => serde_json::from_str(arguments(&call)[5])?,
                _ => serde_json::from_str(arguments(&call).last().unwrap())?,
            };
            assert_eq!(
                schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|key| key == "verdicts"),
                enabled
            );
            let decoded = match reader.adapter_name() {
                "codex" => {
                    let _ = reader.decode(&message(&answer.to_string()))?;
                    reader.decode(END)
                }
                "claude" => reader.decode(&json!({"type":"result","subtype":"success","is_error":false,"structured_output":answer}).to_string()),
                _ => reader.decode(&answer.to_string()),
            };
            if enabled {
                let Some(Event::Completed { output, .. }) = decoded? else {
                    anyhow::bail!("missing verdict");
                };
                assert_eq!(serde_json::from_str::<Value>(&output)?, answer);
            } else {
                assert!(decoded.is_err());
            }
        }
    }
    Ok(())
}
