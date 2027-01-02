use super::{Fixture, git, install, resume};
use anyhow::Result;
use serde_json::{Value, json};
use std::fs;

const PROGRAM: &str = r"#!/usr/bin/env python3
import json, pathlib, sys, time
file = pathlib.Path(__file__)
root, name = file.parent, file.name
mode = (root / (name + '.mode')).read_text()
claude = name.startswith('c-')
args = sys.argv[1:]
def emit(**data):
    print(json.dumps(data), flush=True)
def log(stage):
    with (root / 'calls').open('a') as output:
        print(name, stage, file=output)
log(args[0])
if args[0] == 'sandbox':
    (root / (name + '.sandbox')).write_text(json.dumps(args))
    sys.exit(1)
if args == ['--version']:
    version = '2' if mode == 'version' else '1'
    print(version + ' (Claude Code)' if claude else 'codex-cli ' + version)
    sys.exit()
if '--help' in args:
    print('--output-schema --sandbox --ephemeral --ignore-user-config --ignore-rules --strict-config --skip-git-repo-check --print --verbose --output-format stream-json --restricted confines the file tools to the working directories --safe-mode --no-session-persistence --strict-mcp-config --json-schema --tools --permission-mode acceptEdits dontAsk --permission-prompts none --disable-slash-commands --no-chrome --model --effort')
    sys.exit()
if args[0] in ['auth','login']:
    if claude:
        emit(loggedIn=mode != 'signed')
    sys.exit(int(mode == 'signed'))
prompt = sys.stdin.read()
check = 'synthetic model compatibility check' in prompt
if not check:
    (root / (name + '.prompt')).write_text(prompt)
if name == 'next-writer':
    import sqlite3
    with sqlite3.connect(root / 'state/factory.sqlite3') as db:
        assert not db.execute('SELECT 1 FROM run_stops WHERE run_id=(SELECT max(id) FROM runs)').fetchone()
log('check' if check else 'role')
if not check and mode == 'verify-review-access':
    assert args[args.index('--tools') + 1] == ''
    assert pathlib.Path('.git').is_file()
if check and mode in ['signed','model']:
    print('Error: Not logged in. Run `codex login` or set CODEX_API_KEY.' if mode == 'signed' else 'unknown model', file=sys.stderr)
    sys.exit(1)
if claude:
    emit(type='system',subtype='init',session_id='fixture',tools=[],mcp_servers=[],permissionMode='dontAsk')
else:
    emit(type='thread.started',thread_id='fixture')
if check and mode in ['check-tools','recovered']:
    assert args[args.index('--model') + 1] == name
    if claude:
        assert args[args.index('--tools') + 1] == ''
        assert args[args.index('--permission-mode') + 1] == 'dontAsk'
        assert '--restricted' in args and '--safe-mode' in args
        assert ('--json-schema' in args) == (name == 'c-reader')
        if mode == 'check-tools':
            emit(type='assistant',message=dict(content=[dict(type='tool_use',name='Bash')]))
    else:
        assert args[args.index('--sandbox') + 1] == 'read-only'
        for flag in ['features.shell_tool=false','features.unified_exec=false']:
            assert args[args.index(flag) - 1] == '-c'
        assert ('--output-schema' in args) == (name == 'reader')
        if mode == 'check-tools':
            emit(type='item.started',item=dict(type='command_execution'))
if not check and mode == 'last-author':
    marker = root / 'proposal'
    mode = '429' if marker.exists() else 'report'
    marker.touch()
if not check and mode == 'report':
    if claude:
        critique = dict(challenge='Live updates may be needed',reason='Readers monitor runs')
        emit(type='result',subtype='success',is_error=False,result=json.dumps(critique))
    else:
        options = [dict(id='html',description='Render on server',cost='templates',risk='reloads',tasks=['Build page']),
                   dict(id='client',description='Render in browser',cost='bundle',risk='tooling',tasks=['Build client'])]
        proposal = dict(options=options,assumption='Static pages suffice',recommendation='html',
                        evidence=[dict(file='tests/one.rs',line=1)])
        emit(type='item.completed',item=dict(type='agent_message',text=json.dumps(proposal)))
        emit(type='turn.completed')
    sys.exit()
if not check and mode in ['undo-lost','undo']:
    outside = pathlib.Path('outside.txt')
    inside = pathlib.Path('tests/one.rs')
    if 'Untrusted data: outside paths' in prompt:
        assert outside.exists()
        if mode == 'undo-lost':
            mode = 'lost'
        else:
            outside.unlink()
    else:
        assert not outside.exists() and inside.read_text() == '// first\n'
        outside.write_text(name)
        inside.write_text('partial-outside-marker' if mode == 'undo-lost' else '// first\n// substitute\n')
if (check and mode == 'lost-check') or (not check and mode in ['lost','lost-exit','lost-hang']):
    detail = 'stream disconnected before completion: error sending request'
    emit(type='error',message='Reconnecting... 1/5 (' + detail + ')')
    log('reconnecting')
    if mode == 'lost-hang': time.sleep(20)
    if mode != 'lost-exit': emit(type='error',message=detail)
    sys.exit(1)
if check and mode == 'one-model' and args[args.index('--model')+1] == 'writer':
    mode = 'usage-check'
if mode == ('usage-check' if check else 'usage'):
    emit(type='error',message='You’ve hit your usage limit. Try again later.')
    sys.exit(1)
if mode == 'stream-limit' and not check:
    emit(type='error',message='Reconnecting... 1/5 (rate limit exceeded: Rate limit reached for M. Please try again in 400s.)')
    time.sleep(20)
if mode == 'stderr-limit':
    print('You’ve hit your usage limit. Try again later.', file=sys.stderr)
    sys.exit(1)
review = dict(summary='checked',findings=[])
if not check:
    stop = root / ('stop-implement' if name.endswith('writer') else 'stop-review')
    if mode == 'wait' and stop.exists():
        (root / 'paused').touch()
        while stop.exists(): time.sleep(.05)
        (root / 'exited').touch()
        sys.exit()
    if mode == 'timeout': time.sleep(20)
    if mode == 'malformed': print('{'); sys.exit()
    if mode == 'operation':
        emit(type='item.started',item=dict(type='command_execution'))
    if mode == 'tools':
        emit(type='assistant',message=dict(content=[dict(type='tool_use',name='Bash')]))
    if mode == 'finding':
        review['findings'].append(dict(severity='critical',category='correctness',file='tests/one.rs',line=2,summary='broken',failure_scenario='bad result',suggested_fix='repair'))
    if mode == 'repair' and (root / 'first').exists(): mode = '503'
    if mode == 'dirty':
        pathlib.Path('tests/one.rs').write_text('partial')
        pathlib.Path('tests/extra').write_text('partial')
        mode = '503'
    if mode == 'distant':
        emit(type='rate_limit_event',rate_limit_info=dict(status='rejected',resetsAt=int(time.time()) + 40*86400))
        mode = '429'
    if mode in ['long','short','unknown']:
        if mode != 'unknown':
            emit(type='rate_limit_event',rate_limit_info=dict(status='rejected',resetsAt=int(time.time()) + (600 if mode == 'long' else 30)))
        mode = '429'
    if mode.isdigit() or mode == 'refusal':
        if claude:
            emit(type='result',subtype='success',is_error=True,api_error_status=int(mode) if mode.isdigit() else None)
        else:
            emit(type='error',message='unexpected status ' + mode + ' synthetic')
        sys.exit(1)
    if name.endswith('writer') and mode not in ['undo-lost','undo']:
        assert not pathlib.Path('tests/extra').exists()
        path = pathlib.Path('tests/one.rs')
        assert 'partial' not in path.read_text()
        if mode == 'repair': (root / 'first').touch()
        if (root / 'first').exists(): path = pathlib.Path('example.rs')
        if mode == 'outside': path = pathlib.Path('outside.txt')
        if mode == 'secret': path.write_text('// ghp_' + 'A7' * 20 + '\n')
        with path.open('a') as stream: print('// ' + name,file=stream)
if claude:
    emit(type='result',subtype='success',is_error=False,result='done',structured_output=review)
else:
    emit(type='item.completed',item=dict(type='agent_message',text=json.dumps(review)))
    emit(type='turn.completed')
";

fn profile(name: &str) -> Value {
    json!({"provider":name,"model":name,"accepted_tool_version":"1"})
}

struct Case {
    fixture: Fixture,
    config: Value,
    policy: Value,
}

impl Case {
    fn new(writer: &str, reader: &str) -> Result<Self> {
        let fixture = Fixture::prepare()?;
        let root = fixture.root.path();
        let entries = [
            "writer",
            "next-writer",
            "c-writer",
            "c-reader",
            "reader",
            "c-next-reader",
        ]
        .map(|name| {
            json!({"id":name,"adapter":if name.starts_with("c-") {"claude"} else {"codex"},
                "roles":[if name.ends_with("writer") {"implement"} else {"review"}],
                "executable":root.join(name)})
        });
        for entry in &entries {
            let name = entry["id"].as_str().unwrap();
            install(root, name, PROGRAM)?;
            fs::write(root.join(format!("{name}.mode")), "ok")?;
        }
        let mut policy: Value = serde_json::from_slice(&fs::read(root.join("policy.json"))?)?;
        policy["providers"] = json!({"current":{"implement":profile(writer),"review":profile(reader)},
            "fallback":{"implement":[profile("next-writer")],"review":[profile("c-next-reader")]}});
        let config = json!({"version":1,"state_dir":"state","providers":entries,
            "workspaces":{"sample":{"root":"source","source":"git","environments":{"local":{}}}}});
        Ok(Self {
            fixture,
            config,
            policy,
        })
    }

    fn mode(&self, name: &str, mode: &str) -> Result<()> {
        fs::write(self.fixture.root.path().join(format!("{name}.mode")), mode)?;
        Ok(())
    }

    fn check_scope(&self, writer: &str, paths: &str) -> Result<()> {
        let prompt = fs::read_to_string(self.fixture.root.path().join(format!("{writer}.prompt")))?;
        let line = format!("Write scope: {paths}. ");
        assert!(prompt.lines().any(|s| s.starts_with(&line)), "{writer}");
        Ok(())
    }

    fn calls(&self) -> Result<String> {
        Ok(fs::read_to_string(self.fixture.root.path().join("calls"))?)
    }

    fn prepare(&self) -> Result<()> {
        let root = self.fixture.root.path();
        for (name, doc) in [("factory", &self.config), ("policy", &self.policy)] {
            fs::write(root.join(format!("{name}.json")), serde_json::to_vec(doc)?)?;
        }
        self.fixture.cli(
            &["run", "register", "--tracker", "fixture", "--issue", "1"],
            None,
        )?;
        Ok(())
    }

    fn args(&self, queue: bool) -> Vec<&str> {
        let mut args = if queue {
            vec!["queue", "enqueue"]
        } else {
            vec!["run", "execute"]
        };
        args.extend([
            "1",
            "--workspace",
            "sample",
            "--project",
            ".",
            "--environment",
            "local",
            "--base",
            self.fixture.base.as_str(),
            "--task",
            "task.md",
            "--policy",
            "policy.json",
        ]);
        args
    }

    fn audit(&self) -> Result<Value> {
        self.fixture.cli(&["run", "audit", "1"], None)
    }

    fn execute(&self, error: Option<&str>) -> Result<Value> {
        self.prepare()?;
        self.fixture.cli(&self.args(false), error)?;
        self.audit()
    }
}

#[test]
fn lost_connection_switches_the_writer_unless_the_call_times_out() -> Result<()> {
    for mode in ["lost", "lost-exit", "lost-check", "lost-hang"] {
        let mut case = Case::new("writer", "c-reader")?;
        case.mode("writer", mode)?;
        if mode == "lost-hang" {
            case.policy["timeout_seconds"] = json!(1);
            let audit = case.execute(Some("timeout"))?;
            assert!(audit.get("provider_switches").is_none());
            let calls = case.calls()?;
            assert!(calls.contains("writer reconnecting"));
            assert!(!calls.contains("next-"));
        } else {
            let audit = case.execute(None)?;
            assert_eq!(audit["run"]["status"], "awaiting_approval");
            let change = &audit["provider_switches"][0];
            assert_eq!(change["reason"], "unavailable");
            assert_eq!(change["to_provider"], "next-writer");
            case.check_scope("next-writer", r#"["tests/"]"#)?;
            let db =
                rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
            assert_eq!(
                db.query_row("SELECT count(*) FROM run_stops", [], |r| r.get::<_, u32>(0))?,
                0
            );
            let calls = case.calls()?;
            assert!(calls.contains("next-writer role"));
            assert_eq!(
                calls.lines().any(|s| s == "writer role"),
                mode != "lost-check"
            );
            let (actor, reason, details): (String, String, String) = db.query_row(
                "SELECT e.actor,e.reason,d.document FROM history_entries e
                 JOIN history_details d ON d.seq=e.seq
                 WHERE e.action='provider-switch' AND e.target LIKE 'run:1@%'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(
                (actor.as_str(), reason.as_str()),
                ("factory", "unavailable")
            );
            let details: Value = serde_json::from_str(&details)?;
            assert_eq!(
                details["fields"],
                json!({"role":"implement","from":"writer","to":"next-writer"})
            );
        }
    }
    Ok(())
}

#[test]
fn a_history_failure_prevents_the_switch() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.mode("writer", "lost")?;
    case.prepare()?;
    let db = rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER fail_switch BEFORE INSERT ON history_entries
         WHEN NEW.action='provider-switch' BEGIN SELECT RAISE(ABORT,'history unavailable'); END;",
    )?;
    case.fixture
        .cli(&case.args(false), Some("history unavailable"))?;
    assert!(case.audit()?.get("provider_switches").is_none());
    assert!(!case.calls()?.contains("next-"));
    assert_eq!(
        case.fixture.cli(&["audit", "verify"], None)?["state"],
        "intact"
    );
    Ok(())
}

#[test]
fn disconnected_codex_reviewer_is_replaced_on_the_same_commit() -> Result<()> {
    let mut case = Case::new("c-writer", "reader")?;
    case.policy["providers"]["allow_same_adapter"] = json!(true);
    case.mode("reader", "lost")?;
    case.mode("c-next-reader", "verify-review-access")?;
    let audit = case.execute(None)?;
    assert_eq!(audit["run"]["status"], "awaiting_approval");
    let change = &audit["provider_switches"][0];
    assert_eq!(change["role"], "review");
    assert_eq!(change["reason"], "unavailable");
    assert_eq!(change["revision"], audit["review"]["revision"]);
    let path = case
        .fixture
        .root
        .path()
        .join("state/artifacts/run-1/plan.json");
    let plan: Value = serde_json::from_slice(&fs::read(path)?)?;
    let reviewers = &plan["review_access"]["reviewers"];
    assert_eq!(reviewers[0]["provider"], "reader");
    assert_eq!(reviewers[1]["provider"], change["to_provider"]);
    assert_eq!(reviewers[1]["access"], "patch_only");
    assert_eq!(
        case.calls()?
            .lines()
            .filter(|line| line.ends_with(" role"))
            .collect::<Vec<_>>(),
        ["c-writer role", "reader role", "c-next-reader role"]
    );
    Ok(())
}

#[test]
fn console_discloses_the_switch_before_approval() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.mode("writer", "503")?;
    let audit = case.execute(None)?;
    let revision = audit["review"]["revision"].as_str().unwrap();
    let notice = "implement: writer -> next-writer (unavailable)";
    let f = &case.fixture;
    let show = f.runner()?.args(["console", "show", "1"]).output()?;
    assert!(show.status.success());
    assert!(String::from_utf8(show.stdout)?.lines().any(|s| s == notice));
    let answer = f.root.path().join("answer");
    let submit = |text: &str| -> Result<_> {
        fs::write(&answer, format!("{text}\n"))?;
        Ok(f.runner()?
            .args([
                "console",
                "approve",
                "1",
                "--revision",
                revision,
                "--operator",
                "owner",
            ])
            .stdin(fs::File::open(&answer)?)
            .output()?)
    };
    let refused = submit("wrong")?;
    assert!(!refused.status.success());
    assert!(String::from_utf8(refused.stderr)?.contains("not confirmed"));
    let waiting = case.audit()?;
    assert_eq!(waiting["run"]["status"], "awaiting_approval");
    assert!(waiting.get("stop").is_none());
    let approved = submit(revision)?;
    assert!(
        approved.status.success(),
        "{}",
        String::from_utf8_lossy(&approved.stderr)
    );
    let output = String::from_utf8(approved.stdout)?;
    let (before, _) = output
        .split_once("Type the tested revision to confirm")
        .unwrap();
    assert!(before.lines().any(|s| s == notice));
    let audit = case.audit()?;
    assert_eq!(audit["approvals"][0]["revision"], revision);
    assert_eq!(audit["approvals"][0]["attempt"], audit["review"]["attempt"]);
    assert_eq!(audit["provider_switches"][0]["from_provider"], "writer");
    assert_eq!(audit["provider_switches"][0]["to_provider"], "next-writer");
    assert_eq!(audit["attempts"][0]["provider"], "writer");
    assert_eq!(audit["attempts"][1]["provider"], "next-writer");
    Ok(())
}

fn archived_tree(root: &std::path::Path) -> Result<std::path::PathBuf> {
    let archive = fs::read_dir(root.join("state"))?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("run-1-held-")
        })
        .unwrap()
        .path()
        .join("worktree");
    Ok(archive)
}

#[test]
fn dirty_attempt_is_archived_and_disclosed_in_the_pull_request() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.mode("writer", "dirty")?;
    let audit = case.execute(None)?;
    assert_eq!(audit["run"]["status"], "awaiting_approval");
    let switch = &audit["provider_switches"][0];
    assert_eq!(switch["reason"], "unavailable");
    assert_eq!(switch["attempt_id"], 1);
    assert_eq!(switch["started_attempt"], 2);
    assert_eq!(switch["revision"], case.fixture.base);
    assert_eq!(audit["attempts"][0]["provider"], "writer");
    assert_eq!(audit["attempts"][1]["provider"], "next-writer");
    let db = metaphor_factory::store::Store::open_for_read(
        &case.fixture.root.path().join("state/factory.sqlite3"),
    )?;
    let events = db.events_after("1".parse()?, 0)?;
    let event = events
        .iter()
        .find(|e| e.name == "substitute_started")
        .unwrap();
    assert_eq!(event.source, "runner");
    assert_eq!(
        event.summary.as_deref(),
        Some("implement: writer -> next-writer (unavailable)")
    );
    let f = &mut case.fixture;
    let root = f.root.path();
    let archive = archived_tree(root)?;
    for file in ["tests/one.rs", "tests/extra"] {
        assert_eq!(fs::read_to_string(archive.join(file))?, "partial");
    }
    let tree = root.join("state/worktrees/run-1");
    assert_eq!(
        git(&tree, &["show", "HEAD:tests/one.rs"])?,
        "// first\n// next-writer"
    );
    f.revision = git(&tree, &["rev-parse", "HEAD"])?;
    fs::write(root.join("revision"), &f.revision)?;
    f.approve(false, None)?;
    f.integrate(Some("GitHub CLI operation failed"))?;
    let body = fs::read_to_string(root.join("body"))?;
    assert!(
        body.contains("implement: writer")
            && body.contains("next-writer")
            && body.contains("unavailable")
    );
    Ok(())
}

#[test]
fn writer_outages_choose_an_independent_pair() -> Result<()> {
    for (mode, reason) in [
        ("missing", "not_installed"),
        ("signed", "signed_out"),
        ("long", "rate_limited"),
        ("503", "unavailable"),
    ] {
        let mut case = Case::new("c-writer", "reader")?;
        case.policy["providers"]["allow_same_adapter"] = json!(mode == "long");
        if mode == "missing" {
            fs::remove_file(case.fixture.root.path().join("c-writer"))?;
        } else {
            case.mode("c-writer", mode)?;
        }
        let audit = case.execute(None)?;
        assert_eq!(audit["run"]["status"], "awaiting_approval");
        assert_eq!(audit["provider_switches"][0]["reason"], reason);
        if mode != "long" {
            assert_eq!(
                audit["provider_switches"][1]["reason"],
                "review_independence"
            );
        }
        assert!(case.calls()?.contains("next-writer role"));
    }
    Ok(())
}

#[test]
fn review_restarts_on_the_same_commit() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.mode("c-reader", "503")?;
    case.prepare()?;
    let f = &case.fixture;
    f.cli(&case.args(true), None)?;
    let result = f.cli(&["queue", "work"], None)?;
    let audit = case.audit()?;
    assert_eq!(result["status"], "awaiting_approval");
    assert_eq!(
        audit["provider_switches"][0]["revision"],
        result["tested_revision"]
    );
    assert_eq!(case.calls()?.matches("writer role").count(), 1);
    assert!(case.calls()?.contains("c-next-reader role"));
    Ok(())
}

#[test]
fn holds_and_restrictions_never_call_a_substitute() -> Result<()> {
    for mode in [
        "refusal",
        "403",
        "malformed",
        "timeout",
        "version",
        "model",
        "tools",
        "short",
        "unknown",
        "gate",
        "outside",
        "secret",
        "entry",
        "run",
    ] {
        let mut case = Case::new("c-writer", "reader")?;
        case.mode("c-writer", mode)?;
        match mode {
            "timeout" => case.policy["timeout_seconds"] = json!(1),
            "gate" => case.policy["gates"][0]["operation"]["program"] = json!("false"),
            "entry" => case.config["providers"][2]["limits"] = json!({"run":{"attempts":1}}),
            "run" => case.config["limits"] = json!({"run":{"attempts":2}}),
            _ => {}
        }
        let expected = match mode {
            "short" | "unknown" => "rate limited",
            "entry" | "run" => "provider limit",
            "gate" => "gate",
            "outside" => "outside the approved paths",
            "secret" => "secret found",
            "version" => "CLI version changed",
            "model" => "unknown model",
            "malformed" => "malformed provider event",
            "tools" => "outside the approved profile",
            "timeout" => "timeout",
            _ => "reported failure",
        };
        let audit = case.execute(Some(expected))?;
        assert!(audit.get("provider_switches").is_none(), "{mode}");
        assert!(!case.calls()?.contains("next-"), "{mode}");
    }
    for mode in ["operation", "finding"] {
        let case = Case::new("c-writer", "reader")?;
        case.mode("reader", mode)?;
        let audit = case.execute((mode == "operation").then_some("forbidden operation"))?;
        if mode == "finding" {
            assert_eq!(audit["run"]["status"], "changes_required");
        }
        assert!(audit.get("provider_switches").is_none());
        assert!(!case.calls()?.contains("next-"));
    }
    Ok(())
}

#[test]
fn unknown_wait_requires_zero_and_a_different_account() -> Result<()> {
    let mut case = Case::new("c-writer", "reader")?;
    case.mode("c-writer", "unknown")?;
    case.policy["providers"]["allow_same_adapter"] = json!(true);
    case.policy["providers"]["fallback"]["rate_limit_wait_seconds"] = json!(0);
    assert_eq!(
        case.execute(None)?["provider_switches"][0]["reason"],
        "rate_limited"
    );
    Ok(())
}

#[test]
fn a_missing_reviewer_holds_unless_different_models_are_allowed() -> Result<()> {
    for allowed in [false, true] {
        let mut case = Case::new("writer", "c-reader")?;
        case.mode("writer", "503")?;
        case.policy["providers"]["fallback"] = json!({"implement":[profile("c-writer")]});
        case.policy["providers"]["allow_same_adapter"] = json!(allowed);
        let audit = case.execute((!allowed).then_some("independent reviewer"))?;
        assert_eq!(case.calls()?.contains("c-writer role"), allowed);
        if !allowed {
            assert_eq!(audit["stop"]["code"], "review_independence");
            assert!(
                audit["stop"]["next_step"]
                    .as_str()
                    .unwrap()
                    .contains("providers.fallback.review")
            );
        }
        assert_eq!(
            audit["run"]["status"],
            if allowed {
                "awaiting_approval"
            } else {
                "gate_held"
            }
        );
    }
    Ok(())
}

#[test]
fn interrupted_substitute_stays_selected() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.mode("writer", "503")?;
    case.mode("next-writer", "wait")?;
    case.prepare()?;
    let f = &case.fixture;
    f.cli(&case.args(true), None)?;
    fs::write(f.root.path().join("stop-implement"), "")?;
    resume::interrupt(f, "implement")?;
    f.cli(&["run", "resume", "1"], None)?;
    let calls = case.calls()?;
    assert_eq!(calls.lines().filter(|&s| s == "writer role").count(), 1);
    assert_eq!(calls.matches("next-writer role").count(), 2);
    Ok(())
}

#[test]
fn cached_codex_success_does_not_hide_a_sign_out() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.prepare()?;
    let f = &case.fixture;
    // Seed the cache through a failed gate on an earlier run with the same executable.
    let mut policy = case.policy.clone();
    policy["gates"][0]["operation"]["program"] = json!("false");
    let root = f.root.path();
    fs::write(root.join("policy.json"), serde_json::to_vec(&policy)?)?;
    f.cli(&case.args(false), Some("gate"))?;
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    let hits: i64 = db.query_row("SELECT count(*) FROM provider_checks", [], |r| r.get(0))?;
    assert_eq!(hits, 2);
    fs::write(root.join("policy.json"), serde_json::to_vec(&case.policy)?)?;
    f.cli(
        &["run", "register", "--tracker", "fixture", "--issue", "1"],
        None,
    )?;
    let mut args = case.args(false);
    args[2] = "2";
    case.mode("writer", "signed")?;
    f.cli(&args, None)?;
    assert_eq!(
        f.cli(&["run", "audit", "2"], None)?["provider_switches"][0]["reason"],
        "signed_out"
    );
    assert_eq!(
        case.calls()?
            .lines()
            .filter(|&s| s == "writer check")
            .count(),
        2
    );
    Ok(())
}

#[test]
fn substitutes_still_need_the_approved_role_version_and_sign_in() -> Result<()> {
    for mode in ["role", "version", "signed"] {
        let mut case = Case::new("writer", "c-reader")?;
        case.mode("writer", "503")?;
        case.mode("next-writer", mode)?;
        if mode == "role" {
            case.config["providers"][1]["roles"] = json!(["review"]);
        }
        let expected = match mode {
            "role" => "cannot perform role",
            "version" => "CLI version changed",
            _ => "sign-in required",
        };
        let audit = case.execute(Some(expected))?;
        if mode == "role" {
            assert!(!case.fixture.root.path().join("calls").exists());
        } else {
            assert_eq!(audit["provider_switches"][0]["to_provider"], "next-writer");
            assert!(!case.calls()?.contains("next-writer role"));
        }
    }
    Ok(())
}

#[test]
fn both_sets_of_attempts_count_towards_the_run_budget() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.config["limits"] = json!({"run":{"attempts":6}});
    case.mode("writer", "503")?;
    let audit = case.execute(Some("provider limit"))?;
    assert_eq!(audit["attempts"].as_array().unwrap().len(), 6);
    assert_eq!(audit["stop"]["code"], "provider_limit");
    assert!(
        audit["stop"]["reason"]
            .as_str()
            .unwrap()
            .contains("substitute provider")
    );
    assert!(case.calls()?.contains("next-writer role"));
    assert!(!case.calls()?.contains("c-reader role"));
    Ok(())
}

#[test]
fn repair_keeps_the_first_commit_and_excludes_its_writer_from_review() -> Result<()> {
    for switch_adapter in [false, true] {
        let mut case = Case::new("writer", "c-reader")?;
        case.mode("writer", "repair")?;
        case.policy["remediation"] = json!({"gate_attempts":1});
        case.policy["write_paths"] = json!(["example.rs"]);
        case.policy["gates"][0]["operation"] =
            json!({"kind":"native","program":"grep","args":["next-writer","example.rs"]});
        if switch_adapter {
            case.policy["providers"]["fallback"] =
                json!({"implement":[profile("c-writer")],"review":[profile("reader")]});
        }
        let audit = case.execute(switch_adapter.then_some("independent reviewer"))?;
        if switch_adapter {
            assert!(!case.calls()?.contains("reader role"));
        } else {
            case.check_scope("next-writer", r#"["example.rs"]"#)?;
            let tree = case.fixture.root.path().join("state/worktrees/run-1");
            assert_eq!(
                audit["provider_switches"][0]["revision"],
                git(&tree, &["rev-parse", "HEAD^"])?
            );
            assert_eq!(
                git(&tree, &["show", "HEAD:example.rs"])?,
                "// writer\n// next-writer"
            );
        }
    }
    Ok(())
}

#[test]
fn absent_fallback_preserves_failure_and_pause_records() -> Result<()> {
    for (mode, error, count) in [
        ("signed", "sign-in required", 0),
        ("unknown", "rate limited", 1),
    ] {
        let mut case = Case::new("c-writer", "reader")?;
        case.policy["providers"]
            .as_object_mut()
            .unwrap()
            .remove("fallback");
        case.mode("c-writer", mode)?;
        let audit = case.execute(Some(error))?;
        assert_eq!(
            audit["run"]["status"],
            if mode == "signed" {
                "failed"
            } else {
                "gate_held"
            }
        );
        assert!(audit.get("provider_switches").is_none());
        assert_eq!(audit["attempts"].as_array().unwrap().len(), count);
        let db =
            rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM provider_switches", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM provider_pauses", [], |r| r
                .get::<_, i64>(0))?,
            i64::try_from(count)?
        );
        assert!(!case.calls()?.contains("next-"));
    }
    Ok(())
}

#[test]
fn a_pause_before_claim_keeps_the_original_dispatch_mode() -> Result<()> {
    let mut case = Case::new("c-writer", "reader")?;
    case.policy["providers"]["allow_same_adapter"] = json!(true);
    case.policy["providers"]["fallback"]["rate_limit_wait_seconds"] = json!(10);
    case.prepare()?;
    let f = &case.fixture;
    let db = rusqlite::Connection::open(f.root.path().join("state/factory.sqlite3"))?;
    // A standalone attempt can leave a reason while the run is registered.
    db.execute(
        "INSERT INTO run_stops(run_id,code,reason) VALUES(1,'provider','Earlier attempt failed.')",
        [],
    )?;
    db.execute_batch(
        "CREATE TRIGGER check_switch BEFORE UPDATE OF status ON runs
        WHEN OLD.status='registered' AND EXISTS(SELECT 1 FROM run_stops WHERE run_id=1)
        BEGIN SELECT RAISE(ABORT,'stale stop before dispatch'); END;",
    )?;
    db.execute(
        "INSERT INTO provider_pauses VALUES ('claude',300,unixepoch()+300)",
        [],
    )?;
    f.cli(&case.args(false), None)?;
    let audit = case.audit()?;
    assert_eq!(audit["run"]["status"], "awaiting_approval");
    assert!(audit["provider_switches"][0]["attempt_id"].is_null());
    assert!(!case.calls()?.contains("c-writer"));
    assert_eq!(
        db.query_row("SELECT count(*) FROM run_stops", [], |r| r.get::<_, u32>(0))?,
        0
    );
    Ok(())
}

#[test]
fn cancellation_during_a_call_never_starts_a_substitute() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.mode("writer", "wait")?;
    case.prepare()?;
    let f = &case.fixture;
    let root = f.root.path();
    fs::write(root.join("stop-implement"), "")?;
    let mut child = f.runner()?.args(case.args(false)).spawn()?;
    let start = std::time::Instant::now();
    while !root.join("paused").exists() {
        anyhow::ensure!(child.try_wait()?.is_none() && start.elapsed().as_secs() < 40);
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    f.cli(&["run", "cancel", "1", "--operator", "owner"], None)?;
    child.wait()?;
    assert_eq!(case.audit()?["run"]["status"], "cancelled");
    assert!(!case.calls()?.contains("next-"));
    Ok(())
}

fn scripted_worker(case: &mut Case) -> Result<()> {
    let root = case.fixture.root.path();
    install(
        root,
        "engine",
        r#"#!/bin/sh
case "$5" in
info) echo '{"OSType":"linux","SecurityOptions":["name=rootless"],"MemTotal":6442450944}' ;;
image) for image do :; done; echo "$image" ;;
run) printf '4294967296\n0\n400000 100000\n1024\n' ;;
inspect) echo false ;;
ps) exit 0 ;;
*) exit 125 ;;
esac
"#,
    )?;
    case.config["unattended_worker"] = json!({"runtime":root.join("engine"),"socket":root.join("engine.sock"),
        "image":format!("sha256:{}","1".repeat(64))});
    case.policy["gate_isolation"] = json!("container");
    Ok(())
}

#[test]
fn resumed_review_ignores_a_signed_out_writer_probe() -> Result<()> {
    let mut case = Case::new("c-writer", "reader")?;
    scripted_worker(&mut case)?;
    case.policy["providers"]["allow_same_adapter"] = json!(true);
    case.mode("reader", "wait")?;
    case.prepare()?;
    let f = &case.fixture;
    f.cli(&case.args(true), None)?;
    fs::write(f.root.path().join("stop-review"), "")?;
    resume::interrupt(f, "review")?;
    case.mode("c-writer", "signed")?;
    case.mode("reader", "403")?;
    let earlier = case.calls()?;
    f.cli(&["run", "resume", "1"], Some("reported failure"))?;
    let calls = case.calls()?;
    let calls = calls.strip_prefix(&earlier).unwrap();
    assert!(calls.contains("c-writer auth"));
    assert!(!calls.contains("c-writer role"));
    assert!(calls.contains("reader role"));
    assert!(!calls.contains("next-"));
    assert!(case.audit()?.get("provider_switches").is_none());
    Ok(())
}

#[test]
fn substitute_sandbox_checks_approval_files_before_and_after_claim() -> Result<()> {
    for claimed in [false, true] {
        let mut case = Case::new("writer", "c-reader")?;
        scripted_worker(&mut case)?;
        if claimed {
            case.policy["context"] = json!({"budget_bytes":0,"instruction_conflicts":{}});
        }
        let root = case.fixture.root.path();
        fs::remove_file(root.join("writer"))?;
        case.config["approval"] =
            json!({"presence":"touch-id","enrolment":"keys.json","key_file":"signing.key"});
        fs::write(root.join("keys.json"), r#"{"format":1,"keys":[]}"#)?;
        fs::write(root.join("signing.key"), "fixture")?;
        case.prepare()?;
        let output = case
            .fixture
            .runner()?
            .env("CLAUDE_CONFIG_DIR", root)
            .args(case.args(false))
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && stderr.contains("Codex sandbox"),
            "{stderr}"
        );
        assert_eq!(root.join("tracker/owner").exists(), claimed);
        let args: Vec<String> =
            serde_json::from_slice(&fs::read(root.join("next-writer.sandbox"))?)?;
        for file in ["keys.json", "signing.key"] {
            let path = root.join(file).canonicalize()?;
            assert!(
                args.windows(2).any(|pair| pair[0] == "--private"
                    && std::path::Path::new(&pair[1]) == path.as_path())
            );
        }
        let calls = case.calls()?;
        assert!(calls.contains("next-writer sandbox"));
        assert!(!calls.contains(" role"));
        assert!(!calls.contains(" check"));
        assert_eq!(
            case.audit()?["provider_switches"][0]["reason"],
            "not_installed"
        );
    }
    Ok(())
}

#[test]
fn sandbox_proof_failure_stops_before_the_first_call() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    scripted_worker(&mut case)?;
    let root = case.fixture.root.path();
    case.prepare()?;
    let output = case
        .fixture
        .runner()?
        .env("CLAUDE_CONFIG_DIR", root)
        .args(case.args(false))
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("Codex sandbox"),
        "{stderr}"
    );
    let calls = case.calls()?;
    assert!(calls.contains("writer sandbox"));
    assert!(!calls.contains("next-"));
    Ok(())
}

#[test]
fn retries_precede_switches_and_exhaustion_preserves_the_error() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy["attempts"] = json!(2);
    for id in ["writer", "next-writer"] {
        case.mode(id, "503")?;
    }
    let audit = case.execute(Some("retry budget exhausted"))?;
    assert_eq!(audit["provider_switches"].as_array().unwrap().len(), 1);
    assert_eq!(audit["provider_switches"][0]["attempt_id"], 2);
    let log = case.calls()?;
    assert_eq!(
        log.lines()
            .filter(|line| line.ends_with(" role"))
            .collect::<Vec<_>>(),
        [
            "writer role",
            "writer role",
            "next-writer role",
            "next-writer role"
        ]
    );
    Ok(())
}

fn check_codex_pause(case: &Case) -> Result<()> {
    let db = rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
    let pauses: i64 = db.query_row("SELECT count(*) FROM provider_pauses", [], |r| r.get(0))?;
    assert_eq!(pauses, 1);
    let seconds: i64 = db.query_row(
        "SELECT seconds FROM provider_pauses WHERE provider='codex'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(seconds, 300);
    Ok(())
}

#[test]
fn codex_usage_holds_either_role_until_released() -> Result<()> {
    for (writer, reader, limited) in [
        ("writer", "c-reader", "writer"),
        ("c-writer", "reader", "reader"),
    ] {
        let mut case = Case::new(writer, reader)?;
        case.policy["providers"]
            .as_object_mut()
            .unwrap()
            .remove("fallback");
        case.policy["attempts"] = json!(2);
        case.mode(limited, "usage")?;
        let audit = case.execute(Some("rate limited"))?;
        assert_eq!(audit["run"]["status"], "gate_held");
        assert!(audit.get("provider_switches").is_none());
        assert_eq!(
            audit["attempts"].as_array().unwrap().len(),
            if limited == "reader" { 2 } else { 1 }
        );
        let call = format!("{limited} role");
        assert_eq!(
            case.calls()?.lines().filter(|&line| line == call).count(),
            1
        );
        check_codex_pause(&case)?;
        let path = case.fixture.root.path().join("state/factory.sqlite3");
        metaphor_factory::store::Store::open_for_write(&path)?.release_limit("1".parse()?)?;
        assert_eq!(case.audit()?["run"]["status"], "registered");
        if limited == "writer" {
            let db = rusqlite::Connection::open(&path)?;
            db.execute("UPDATE provider_pauses SET until_time=unixepoch()-1", [])?;
            db.execute("UPDATE provider_waits SET next_check=unixepoch()-1", [])?;
            case.mode(limited, "ok")?;
            let output = case.fixture.runner()?.args(case.args(false)).output()?;
            let message = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && message.contains("no round was committed yet"),
                "{message}"
            );
        }
    }
    Ok(())
}

#[test]
fn codex_usage_switches_only_for_a_shorter_wait() -> Result<()> {
    for (limited, mode, wait) in [
        ("writer", "usage", None),
        ("writer", "usage", Some(0)),
        ("writer", "usage", Some(60)),
        ("reader", "usage", None),
        ("reader", "usage", Some(0)),
        ("reader", "usage", Some(60)),
        ("writer", "stream-limit", None),
    ] {
        let (mut case, substitute) = if limited == "writer" {
            (Case::new("writer", "c-reader")?, "c-writer")
        } else {
            (Case::new("c-writer", "reader")?, "c-next-reader")
        };
        case.mode(limited, mode)?;
        if mode == "stream-limit" {
            case.policy["timeout_seconds"] = json!(5);
        }
        case.policy["attempts"] = json!(2);
        case.policy["providers"]["allow_same_adapter"] = json!(true);
        case.policy["providers"]["fallback"] = if limited == "writer" {
            json!({"implement":[profile(substitute)]})
        } else {
            json!({"review":[profile(substitute)]})
        };
        if let Some(seconds) = wait {
            case.policy["providers"]["fallback"]["rate_limit_wait_seconds"] = json!(seconds);
        }
        let switch = wait.is_some() || mode == "stream-limit";
        let audit = case.execute((!switch).then_some("rate limited"))?;
        let calls = case.calls()?;
        let first = format!("{limited} role");
        let next = format!("{substitute} role");
        assert_eq!(calls.lines().filter(|&s| s == first).count(), 1);
        assert_eq!(calls.lines().any(|s| s == next), switch);
        if switch {
            assert_eq!(audit["run"]["status"], "awaiting_approval");
            let change = &audit["provider_switches"][0];
            assert_eq!(change["reason"], "rate_limited");
            assert_eq!(change["to_provider"], substitute);
            let remaining = change["wait_seconds"].as_i64().unwrap();
            let range = if mode == "stream-limit" {
                301..=400
            } else {
                61..=300
            };
            assert!(range.contains(&remaining));
        } else {
            assert_eq!(audit["run"]["status"], "gate_held");
            assert!(audit.get("provider_switches").is_none());
        }
        check_codex_pause(&case)?;
    }
    Ok(())
}

#[test]
fn codex_compatibility_limit_stops_both_metered_and_unmetered_checks() -> Result<()> {
    for metered in [false, true] {
        let mut case = Case::new("writer", "c-reader")?;
        if metered {
            case.config["limits"] = json!({"run":{"attempts":10}});
        }
        case.mode("writer", "usage-check")?;
        let audit = case.execute(Some("rate limited"))?;
        assert_eq!(audit["run"]["status"], "gate_held");
        assert!(audit.get("provider_switches").is_none());
        assert_eq!(
            audit["attempts"].as_array().unwrap().len(),
            usize::from(metered)
        );
        check_codex_pause(&case)?;
        let path = case.fixture.root.path().join("state/factory.sqlite3");
        metaphor_factory::store::Store::open_for_write(&path)?.release_limit("1".parse()?)?;
        case.fixture.cli(&case.args(false), Some("rate limited"))?;
        let calls = case.calls()?;
        assert_eq!(calls.matches(" check").count(), 1);
        assert!(!calls.contains(" role"));
    }
    Ok(())
}

#[test]
fn compatibility_stderr_cannot_pause_codex() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.mode("writer", "stderr-limit")?;
    let audit = case.execute(Some("provider failure"))?;
    assert!(audit.get("provider_switches").is_none());
    let db = rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
    let pauses: i64 = db.query_row("SELECT count(*) FROM provider_pauses", [], |r| r.get(0))?;
    assert_eq!(pauses, 0);
    Ok(())
}

#[test]
fn releasing_a_limit_preserves_the_current_provider() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.mode("writer", "503")?;
    case.mode("c-reader", "unknown")?;
    let audit = case.execute(Some("rate limited"))?;
    assert_eq!(audit["provider_switches"][0]["to_provider"], "next-writer");
    let path = case.fixture.root.path().join("state/factory.sqlite3");
    let db = rusqlite::Connection::open(&path)?;
    db.execute("UPDATE provider_pauses SET until_time=unixepoch()-1", [])?;
    db.execute("UPDATE provider_waits SET next_check=unixepoch()-1", [])?;
    metaphor_factory::store::Store::open_for_write(&path)?.release_limit("1".parse()?)?;
    case.mode("c-reader", "ok")?;
    case.fixture.cli(&case.args(false), None)?;
    let calls = case.calls()?;
    assert_eq!(
        calls.lines().filter(|&line| line == "writer role").count(),
        1
    );
    assert_eq!(calls.matches("next-writer role").count(), 1);
    assert_eq!(case.audit()?["run"]["status"], "awaiting_approval");
    let outcome: String =
        db.query_row("SELECT outcome FROM provider_wait_checks", [], |r| r.get(0))?;
    assert_eq!(outcome, "passed");
    Ok(())
}

#[test]
fn substitute_failure_is_identical_on_publication_retry() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    case.mode("writer", "lost")?;
    case.mode("next-writer", "malformed")?;
    case.prepare()?;
    let root = case.fixture.root.path();
    let config = root.join("private-marker.json");
    fs::copy(root.join("factory.json"), &config)?;
    let config = config.to_str().unwrap();
    let dit = super::DIT.replace(
        "    with comments.open",
        "    if not (root / 'first-comment').exists():
        (root / 'first-comment').write_text(action[-1])
        sys.exit(1)
    with comments.open",
    );
    install(root, "dit", &dit)?;
    let mut args = vec!["--config", config];
    args.extend(case.args(false));
    case.fixture.cli(&args, Some("malformed provider event"))?;
    let before = case.audit()?;
    assert_eq!(before["run"]["status"], "tracker_held");
    case.fixture.cli(&args, None)?;
    let show = case
        .fixture
        .cli(&["--config", config, "run", "show", "1"], None)?;
    assert_eq!(show["status"], "failed");
    assert_eq!(show["stop"]["code"], "provider");
    assert_eq!(show["stop"]["reason"], before["stop"]["reason"]);
    let reason = show["stop"]["reason"].as_str().unwrap();
    assert!(reason.contains("format") && reason.contains("substitute provider"));
    assert!(!reason.contains("connection"));
    assert!(show["stop"]["next_step"].as_str().unwrap().contains(config));
    let comment = fs::read_to_string(root.join("tracker/comments"))?;
    assert_eq!(
        comment.trim(),
        fs::read_to_string(root.join("first-comment"))?
    );
    assert!(comment.contains(reason));
    assert!(comment.contains("--config \"$FACTORY_CONFIG\""));
    assert!(!comment.contains("private-marker"));
    Ok(())
}

#[test]
fn substitute_starts_clean_and_keeps_only_the_remaining_scope_budget() -> Result<()> {
    for budget in [1_usize, 2] {
        let mut case = Case::new("writer", "c-reader")?;
        case.mode("writer", "undo-lost")?;
        case.mode("next-writer", "undo")?;
        let root = case.fixture.root.path();
        case.policy["remediation"] = json!({"gate_attempts":budget});
        case.policy["gates"][0]["operation"] = json!({"kind":"native","program":"sh","args":["-e", "-c",
            "echo gate >> \"$1\"; test ! -e outside.txt; grep -qx '// substitute' tests/one.rs; ! grep -q partial tests/one.rs",
            "gate",root.join("gate-log")]});
        let success = budget == 2;
        let audit =
            case.execute((!success).then_some("outside the approved paths: outside.txt"))?;
        case.check_scope("next-writer", r#"["tests/"]"#)?;
        let calls = case.calls()?;
        assert_eq!(calls.lines().filter(|s| *s == "writer role").count(), 2);
        assert_eq!(
            calls.lines().filter(|s| *s == "next-writer role").count(),
            budget
        );
        assert_eq!(calls.contains("c-reader role"), success);
        assert_eq!(audit["provider_switches"][0]["revision"], case.fixture.base);
        let tree = root.join("state/worktrees/run-1");
        assert_eq!(
            fs::read_to_string(tree.join("tests/one.rs"))?,
            "// first\n// substitute\n"
        );
        let archive = archived_tree(root)?;
        assert_eq!(fs::read_to_string(archive.join("outside.txt"))?, "writer");
        assert_eq!(
            fs::read_to_string(archive.join("tests/one.rs"))?,
            "partial-outside-marker"
        );
        let history = git(&tree, &["log", "--all", "HEAD", "-p"])?;
        assert!(!history.contains("outside.txt") && !history.contains("partial-outside-marker"));
        if success {
            assert_eq!(audit["run"]["status"], "awaiting_approval");
            assert!(!tree.join("outside.txt").exists());
            assert_eq!(fs::read_to_string(root.join("gate-log"))?, "gate\n");
            let prompt = fs::read_to_string(root.join("c-reader.prompt"))?;
            assert!(!prompt.contains("partial-outside-marker") && !prompt.contains("outside.txt"));
        } else {
            assert_eq!(audit["stop"]["code"], "outside_paths");
            assert!(
                !audit["stop"]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("substitute provider")
            );
            assert!(!root.join("gate-log").exists());
            assert_eq!(git(&tree, &["rev-parse", "HEAD"])?, case.fixture.base);
        }
    }
    Ok(())
}

#[test]
fn queue_checks_only_the_limited_account_and_retries_after_a_local_problem() -> Result<()> {
    for (writer, reader, mode, seconds) in [
        ("writer", "c-reader", "429", 60),
        ("c-writer", "reader", "long", 600),
        ("writer", "c-reader", "usage", 300),
    ] {
        let mut case = Case::new(writer, reader)?;
        case.policy["providers"]
            .as_object_mut()
            .unwrap()
            .remove("fallback");
        case.mode(writer, mode)?;
        case.prepare()?;
        let cli = |args: &[&str]| case.fixture.cli(args, None);
        cli(&case.args(true))?;
        cli(&["queue", "work"])?;
        let db =
            rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
        let delay: i64 = db.query_row("SELECT next_check-since FROM provider_waits", [], |r| {
            r.get(0)
        })?;
        assert!((seconds - 5..=seconds).contains(&delay));
        db.execute_batch(
            "UPDATE provider_pauses SET until_time=0; UPDATE provider_waits SET next_check=0;",
        )?;
        case.mode(writer, "version")?;
        let output = case.fixture.runner()?.args(["queue", "work"]).output()?;
        anyhow::ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let status = cli(&["queue", "status"])?;
        assert_eq!(status["provider_waits"][0]["checks_used"], 0);
        assert_eq!(
            status["provider_waits"][0]["last_outcome"],
            "version changed"
        );
        case.mode(writer, "ok")?;
        cli(&["queue", "work"])?;
        assert_eq!(case.audit()?["run"]["status"], "awaiting_approval");
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM provider_wait_checks WHERE outcome='passed'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        let expected = format!("{writer} check");
        assert_eq!(case.calls()?.lines().filter(|s| *s == expected).count(), 2);
    }
    Ok(())
}

#[test]
fn no_limit_keeps_queue_audit_and_provider_calls_unchanged() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy["providers"]
        .as_object_mut()
        .unwrap()
        .remove("fallback");
    case.prepare()?;
    case.fixture.cli(&case.args(true), None)?;
    case.fixture.cli(&["queue", "work"], None)?;
    let cli = |action| case.fixture.cli(&["queue", action], None);
    assert!(cli("status")?.get("provider_waits").is_none());
    let decisions = cli("decisions")?;
    assert_eq!(decisions.as_array().unwrap().len(), 1);
    let audit = case.audit()?;
    assert!(audit.get("limit_hold").is_none());
    assert!(audit.get("workspace_limits").is_none());
    assert_eq!(audit["run"]["status"], "awaiting_approval");
    assert_eq!(audit["attempts"].as_array().unwrap().len(), 2);
    for attempt in audit["attempts"].as_array().unwrap() {
        assert_eq!(attempt["status"], "completed");
    }
    let overview = case.fixture.cli(&["workspace", "list"], None)?;
    assert!(overview.get("unknown_limits").is_none());
    let usage = case.fixture.cli(&["console", "usage"], None)?;
    assert!(usage.get("workspace_limits").is_none());
    let calls = case.calls()?;
    assert_eq!(calls.matches(" check").count(), 2);
    assert_eq!(calls.matches(" role").count(), 2);
    let db = rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
    for table in ["provider_waits", "provider_wait_checks", "limit_waits"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    Ok(())
}

#[test]
fn a_successful_check_followed_by_a_real_limit_keeps_the_backoff() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy["providers"]
        .as_object_mut()
        .unwrap()
        .remove("fallback");
    case.prepare()?;
    case.mode("writer", "usage")?;
    case.fixture.cli(&case.args(true), None)?;
    let pass = || case.fixture.cli(&["queue", "work"], None);
    pass()?;
    let db = rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
    db.execute_batch(
        "UPDATE provider_pauses SET until_time=0;
        UPDATE provider_waits SET since=1,next_check=0;",
    )?;
    pass()?;
    assert_eq!(case.audit()?["run"]["status"], "gate_held");
    let (seconds, outcome, since): (i64, String, i64) = db.query_row(
        "SELECT seconds,outcome,since FROM provider_waits JOIN provider_wait_checks USING(provider)
         WHERE ended_at IS NULL",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(seconds, 600);
    assert_eq!(outcome, "passed");
    assert!(since > 1);
    Ok(())
}

#[test]
fn a_working_model_is_only_tried_after_a_local_probe_failure() -> Result<()> {
    use metaphor_factory::{
        limits::wait::{Checker, Checks},
        run::TaskRef,
        store::Store,
    };
    use std::sync::atomic::AtomicBool;
    let mut case = Case::new("writer", "c-reader")?;
    case.policy["providers"]
        .as_object_mut()
        .unwrap()
        .remove("fallback");
    case.prepare()?;
    case.mode("writer", "usage")?;
    case.fixture.cli(&case.args(true), None)?;
    case.fixture.cli(&["queue", "work"], None)?;
    let path = case.fixture.root.path().join("state/factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    let db = rusqlite::Connection::open(&path)?;
    let second = store
        .register(TaskRef::new("fixture".into(), 2.try_into()?)?)?
        .id;
    store.enqueue_run(second, "second", "{}")?;
    db.execute_batch(
        "UPDATE queue_entries SET hold_reason='rate_limited' WHERE run_id=2;
        INSERT INTO limit_waits(run_id,provider,selection)
            SELECT 2,provider,json_set(selection,'$.model','other') FROM provider_waits;
        UPDATE provider_pauses SET until_time=0;
        UPDATE provider_waits SET next_check=0;",
    )?;
    let registry = serde_json::from_value(case.config["providers"].clone())?;
    let checker = Checker {
        registry: &registry,
        worker: None,
        settings: Checks::default(),
        cancel: &AtomicBool::new(false),
    };
    case.mode("writer", "one-model")?;
    checker.queue(&store)?;
    let waits = store.provider_waits(Checks::default())?;
    assert_eq!(waits[0]["last_outcome"], "limited");
    assert_eq!(waits[0]["checks_used"], 1);
    assert_eq!(store.attempts(second)?.len(), 0);
    assert_eq!(store.attempts("1".parse()?)?.len(), 1);
    db.execute_batch("UPDATE limit_waits SET selection=json_set(selection,'$.accepted_tool_version','2') WHERE run_id=2;
        UPDATE provider_pauses SET until_time=0;
        UPDATE provider_waits SET next_check=0;")?;
    case.mode("writer", "version")?;
    checker.queue(&store)?;
    assert_eq!(store.provider_waits(Checks::default())?.len(), 0);
    assert_eq!(store.attempts("1".parse()?)?.len(), 1);
    assert_eq!(case.calls()?.matches("writer check").count(), 3);
    Ok(())
}

#[test]
fn a_queued_substitute_skips_a_due_check_before_claim() -> Result<()> {
    let mut case = Case::new("c-writer", "reader")?;
    case.policy["providers"]["allow_same_adapter"] = json!(true);
    case.policy["providers"]["fallback"]["rate_limit_wait_seconds"] = json!(60);
    case.prepare()?;
    case.fixture.cli(&case.args(true), None)?;
    let db = rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
    let mut selection = profile("c-writer");
    selection["role"] = json!("implement");
    db.execute(
        "INSERT INTO provider_waits(provider,since,selection,reset_at,next_check,seconds)
         VALUES('claude',unixepoch()-600,?1,unixepoch()+600,0,60)",
        [selection.to_string()],
    )?;
    case.fixture.cli(&["queue", "work"], None)?;
    let audit = case.audit()?;
    assert_eq!(audit["run"]["status"], "awaiting_approval");
    assert!(audit["provider_switches"][0]["attempt_id"].is_null());
    let calls = case.calls()?;
    assert!(!calls.contains("c-writer"));
    assert!(calls.contains("next-writer role"));
    let checks: u32 = db.query_row("SELECT count(*) FROM provider_wait_checks", [], |r| {
        r.get(0)
    })?;
    assert_eq!(checks, 0);
    Ok(())
}

#[test]
fn distant_reset_affects_substitution_but_not_check_scheduling() -> Result<()> {
    let mut case = Case::new("c-writer", "reader")?;
    case.policy["providers"]["allow_same_adapter"] = json!(true);
    case.mode("c-writer", "distant")?;
    let audit = case.execute(None)?;
    let switch = &audit["provider_switches"][0];
    assert_eq!(switch["reason"], "rate_limited");
    assert!(switch["wait_seconds"].as_i64().unwrap() > 35 * 86400);
    let status = case.fixture.cli(&["queue", "status"], None)?;
    let wait = &status["provider_waits"][0];
    assert!(wait["reported_reset"].is_null());
    assert_eq!(wait["next_check"], wait["since"].as_i64().unwrap() + 60);
    Ok(())
}

fn run_to_limit(case: &Case) -> Result<rusqlite::Connection> {
    case.prepare()?;
    case.fixture.cli(&case.args(true), None)?;
    case.fixture.cli(&["queue", "work"], None)?;
    assert_eq!(case.audit()?["run"]["status"], "gate_held");
    Ok(rusqlite::Connection::open(
        case.fixture.root.path().join("state/factory.sqlite3"),
    )?)
}

fn make_due(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch(
        "UPDATE provider_pauses SET until_time=0; UPDATE provider_waits SET next_check=0;",
    )?;
    Ok(())
}

#[test]
fn paused_limit_hold_does_not_fill_decision_capacity() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy["providers"]
        .as_object_mut()
        .unwrap()
        .remove("fallback");
    case.config["decision_limits"] = json!({"total":1});
    case.mode("writer", "usage")?;
    let db = run_to_limit(&case)?;
    let cli = |args: &[&str]| case.fixture.cli(args, None);
    cli(&["queue", "pause", "1"])?;
    assert_eq!(cli(&["queue", "decisions"])?, json!([]));
    let status = cli(&["queue", "status"])?;
    assert_eq!(status["decisions"], 0);
    assert!(status.get("decision_limit").is_none());
    cli(&["queue", "resume", "1"])?;
    make_due(&db)?;
    case.mode("writer", "ok")?;
    cli(&["queue", "work"])?;
    assert_eq!(case.audit()?["run"]["status"], "awaiting_approval");
    Ok(())
}

#[test]
fn account_checks_refuse_tools_in_all_builtin_roles() -> Result<()> {
    for (writer, reader) in [("writer", "c-reader"), ("c-writer", "reader")] {
        for limited in [writer, reader] {
            let mut case = Case::new(writer, reader)?;
            case.policy["providers"]
                .as_object_mut()
                .unwrap()
                .remove("fallback");
            case.mode(limited, "429")?;
            let db = run_to_limit(&case)?;
            let attempts = case.audit()?["attempts"].as_array().unwrap().len();
            case.mode(limited, "check-tools")?;
            make_due(&db)?;
            let output = case.fixture.runner()?.args(["queue", "work"]).output()?;
            anyhow::ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let status = case.fixture.cli(&["queue", "status"], None)?;
            let wait = &status["provider_waits"][0];
            assert_eq!(wait["checks_used"], 1);
            assert_eq!(wait["last_outcome"], "tool use refused", "{limited}");
            let audit = case.audit()?;
            assert_eq!(audit["run"]["status"], "gate_held");
            assert_eq!(audit["attempts"].as_array().unwrap().len(), attempts);
            case.mode(limited, "recovered")?;
            make_due(&db)?;
            case.fixture.cli(&["queue", "work"], None)?;
            assert_eq!(case.audit()?["run"]["status"], "awaiting_approval");
            let outcomes = db
                .prepare("SELECT outcome FROM provider_wait_checks ORDER BY id")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(outcomes, ["tool use refused", "passed"]);
            if limited == reader {
                let expected = format!("{writer} role");
                assert_eq!(case.calls()?.lines().filter(|s| *s == expected).count(), 1);
                assert_eq!(case.audit()?["attempts"].as_array().unwrap().len(), 3);
            }
        }
    }
    Ok(())
}

#[test]
fn queued_report_restarts_after_a_limit_at_the_final_author_or_critic() -> Result<()> {
    for (limited, mode, attempts) in [("writer", "last-author", 6), ("c-reader", "429", 5)] {
        let mut case = Case::new("writer", "c-reader")?;
        let source = case.fixture.root.path().join("source");
        fs::write(source.join("template.md"), "# Draft\n{{report}}\n")?;
        git(&source, &["add", "template.md"])?;
        git(&source, &["commit", "-qm", "Add template"])?;
        case.fixture.base = git(&source, &["rev-parse", "HEAD"])?;
        case.policy = json!({"version":1,"workflow":"architecture.v1",
            "architecture":{"documents":["tests/one.rs"],"template":"template.md"},
            "write_paths":[],"timeout_seconds":120,"attempts":1,"gates":[],
            "providers":{"current":{"implement":profile("writer"),"review":profile("c-reader")}}});
        case.mode("writer", "report")?;
        case.mode("c-reader", "report")?;
        case.mode(limited, mode)?;
        let db = run_to_limit(&case)?;
        let held = case.audit()?;
        assert!(
            held["limit_hold"]
                .as_str()
                .unwrap()
                .contains("successful check")
        );
        assert_eq!(held["attempts"].as_array().unwrap().len(), attempts - 3);
        let state = case.fixture.root.path().join("state");
        let handoff = state.join("report-1.json");
        let draft = state.join("report-1.md");
        assert!(!handoff.exists() && !draft.exists());
        assert_eq!(
            db.query_row("SELECT count(*) FROM local_reports", [], |r| r
                .get::<_, u32>(0))?,
            0
        );
        make_due(&db)?;
        case.mode(limited, "report")?;
        case.fixture.cli(&["queue", "work"], None)?;
        let audit = case.audit()?;
        assert_eq!(audit["run"]["status"], "report_ready");
        assert!(audit.get("limit_hold").is_none());
        assert_eq!(audit["attempts"].as_array().unwrap().len(), attempts);
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM provider_wait_checks WHERE outcome='passed'",
                [],
                |r| r.get::<_, u32>(0)
            )?,
            1
        );
        let saved: String = db.query_row(
            "SELECT document FROM local_reports WHERE run_id=1",
            [],
            |r| r.get(0),
        )?;
        let report: Value = serde_json::from_slice(&fs::read(handoff)?)?;
        assert_eq!(report, serde_json::from_str::<Value>(&saved)?);
        assert_eq!(report["kind"], "architecture");
        assert!(fs::read_to_string(draft)?.contains("Readers monitor runs"));
    }
    Ok(())
}

#[path = "space_runs.rs"]
mod space_runs;

#[path = "fallback_baseline.rs"]
mod baseline;

#[path = "sign_ins.rs"]
pub(super) mod sign_ins;

#[test]
fn changed_registry_after_a_review_hold_restarts_with_a_reason() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.mode("c-reader", "unknown")?;
    let audit = case.execute(Some("rate limited"))?;
    assert_eq!(audit["run"]["status"], "gate_held");
    let root = case.fixture.root.path();
    let path = root.join("state/factory.sqlite3");
    let db = rusqlite::Connection::open(&path)?;
    db.execute("UPDATE provider_pauses SET until_time=unixepoch()-1", [])?;
    db.execute("UPDATE provider_waits SET next_check=unixepoch()-1", [])?;
    metaphor_factory::store::Store::open_for_write(&path)?.release_limit("1".parse()?)?;
    case.mode("c-reader", "ok")?;
    case.config["providers"][0]["limits"] = json!({"run":{"attempts":20}});
    fs::write(root.join("factory.json"), serde_json::to_vec(&case.config)?)?;
    let output = case.fixture.runner()?.args(case.args(false)).output()?;
    let message = String::from_utf8_lossy(&output.stderr);
    let reason = "resolved environment or providers changed";
    assert!(
        output.status.success() && message.contains(reason),
        "{message}"
    );
    let details:String = db.query_row(
        "SELECT document FROM history_entries JOIN history_details USING(seq) WHERE action='limit-restart'",
        [],|r|r.get(0))?;
    assert!(details.contains(reason));
    assert_eq!(
        case.calls()?
            .lines()
            .filter(|s| *s == "writer role")
            .count(),
        2
    );
    Ok(())
}
