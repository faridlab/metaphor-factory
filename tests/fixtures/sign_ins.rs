//! Deliberately poison the operator environment. All three programs are fixtures.
use super::{Case, PROGRAM, install, make_due, resume};
use anyhow::Result;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

pub(crate) fn hostile(cmd: &mut std::process::Command, root: &Path) {
    let home = root.join("fake-home");
    if !home.exists() {
        return;
    }
    let foreign = fs::read_to_string(root.join("foreign-folder"))
        .map_or_else(|_| home.clone(), std::path::PathBuf::from);
    cmd.env_clear()
        .env("USER", "fixture")
        .env("HOME", &home)
        .env("CODEX_HOME", foreign.join("codex"))
        .env("CLAUDE_CONFIG_DIR", foreign.join("claude"))
        .env("ANTHROPIC_CONFIG_DIR", foreign.join("anthropic"))
        .env("GH_CONFIG_DIR", foreign.join("gh"))
        .env("GH_HOST", "example.invalid")
        .env("SSH_AUTH_SOCK", home.join("agent"));
    for key in [
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "GH_TOKEN",
        "GITHUB_TOKEN",
    ] {
        cmd.env(key, "foreign");
    }
}

const ASSERT_PRIVATE: &str = r#"
import os
expected = (root / 'expected').read_text()
assert not any(key in os.environ for key in ['OPENAI_API_KEY','CODEX_API_KEY','CLAUDE_CODE_OAUTH_TOKEN','ANTHROPIC_API_KEY','ANTHROPIC_AUTH_TOKEN','GH_TOKEN','GITHUB_TOKEN','GH_HOST','SSH_AUTH_SOCK'])
if claude:
    assert os.environ['CLAUDE_CONFIG_DIR'] == expected + '/claude'
    assert os.environ['ANTHROPIC_CONFIG_DIR'] == expected + '/anthropic'
else:
    assert os.environ['CODEX_HOME'] == expected + '/codex'
    assert args[:2] == ['-c','cli_auth_credentials_store="file"']
    args = args[2:]
"#;

const AUTH: &str = r"
folder = (root / 'expected').read_text() + '/gh'
assert os.environ['GH_CONFIG_DIR'] == os.environ['HOME'] == folder
assert not any(key in os.environ for key in ['GH_TOKEN','GITHUB_TOKEN','SSH_AUTH_SOCK','GH_HOST'])
if args[0] == 'auth':
    assert args == ['auth','status','--hostname','github.com','--json','hosts']
    print(json.dumps({'hosts':{'github.com':[{'active':True,'tokenSource':folder+'/hosts.yml'}]}}))
    sys.exit()
";

pub(crate) fn private_folder(root: &Path, github: bool) -> Result<tempfile::TempDir> {
    let home = root.join("fake-home");
    fs::create_dir_all(home.join(".config/anthropic"))?;
    fs::write(home.join(".config/anthropic/active_config"), "foreign")?;
    fs::write(home.join(".netrc"), "machine github.com login foreign")?;
    let dir = if cfg!(target_os = "macos") {
        tempfile::tempdir()?
    } else {
        tempfile::tempdir_in("/var/tmp")?
    };
    let path = dir.path().canonicalize()?.join("selected");
    fs::create_dir(&path)?;
    let private = |path: &Path| fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    private(&path)?;
    for name in ["codex", "claude", "anthropic", "gh"] {
        if name == "gh" && !github {
            continue;
        }
        fs::create_dir(path.join(name))?;
        private(&path.join(name))?;
    }
    if github {
        let file = path.join("gh/hosts.yml");
        fs::write(&file, "fixture")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    }
    fs::write(root.join("expected"), path.to_str().unwrap())?;
    Ok(dir)
}

pub(crate) fn register(f: &super::Fixture) -> Result<()> {
    let path = fs::read_to_string(f.root.path().join("expected"))?;
    let cli = |args: &[&str]| f.cli(args, None);
    cli(&["workspace", "add", "studio", "--own"])?;
    cli(&[
        "space",
        "add",
        "source",
        "--workspace",
        "studio",
        "--no-tracker",
    ])?;
    cli(&["space", "sign-in", "studio/source", &path])?;
    Ok(())
}

fn setup(case: &Case, github: bool) -> Result<tempfile::TempDir> {
    let root = case.fixture.root.path();
    let dir = private_folder(root, github)?;
    let provider = PROGRAM.replace("log(args[0])", &format!("{ASSERT_PRIVATE}\nlog(args[0])"));
    for name in ["writer", "next-writer", "c-reader", "c-next-reader"] {
        install(root, name, &provider)?;
    }
    let gh = super::super::GH
        .replace(
            "pathlib.Path(os.environ['FIXTURE'])",
            "pathlib.Path(__file__).parent",
        )
        .replace(
            "args = sys.argv[1:]",
            &format!("args = sys.argv[1:]\n{AUTH}"),
        );
    install(root, "gh", &gh)?;
    install(
        root,
        "dit",
        &super::super::DIT.replace(
            "action = sys.argv[1:]",
            "action = sys.argv[1:]\nif action == ['workspace','list']: sys.exit()",
        ),
    )?;
    case.prepare()?;
    register(&case.fixture)?;
    Ok(dir)
}

#[test]
fn queued_parallel_review_and_integration_keep_the_private_account() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy["providers"]
        .as_object_mut()
        .unwrap()
        .remove("fallback");
    case.policy["parallel"] = json!({"max":2,"reviewers":["correctness","security"]});
    let _private = confined(&mut case, true)?;
    case.fixture.cli(&case.args(true), None)?;
    let mut f = case.fixture;
    let result = f.cli(&["queue", "work"], None)?;
    assert_eq!(result["status"], "awaiting_approval");
    f.revision = result["tested_revision"].as_str().unwrap().to_owned();
    fs::write(f.root.path().join("revision"), &f.revision)?;
    f.approve(false, None)?;
    f.integrate(Some("GitHub CLI operation failed"))?;
    assert_eq!(f.integrate(None)?["revision"], f.revision);
    Ok(())
}

#[test]
fn private_substitute_and_resume_use_the_original_folder() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy.as_object_mut().unwrap().remove("integration");
    let _private = confined(&mut case, false)?;
    case.mode("writer", "503")?;
    case.mode("next-writer", "wait")?;
    let f = &case.fixture;
    f.cli(&case.args(true), None)?;
    fs::write(f.root.path().join("stop-implement"), "")?;
    resume::interrupt(f, "implement")?;
    f.cli(&["run", "resume", "1"], None)?;
    assert_eq!(case.calls()?.matches("next-writer role").count(), 2);
    Ok(())
}

#[test]
fn signed_out_substitute_never_receives_a_prompt() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy.as_object_mut().unwrap().remove("integration");
    let _private = setup(&case, false)?;
    case.mode("writer", "503")?;
    case.mode("next-writer", "signed")?;
    case.fixture.cli(&case.args(false), Some("CODEX_HOME"))?;
    let calls = case.calls()?;
    assert!(calls.contains("next-writer login"));
    assert!(!calls.contains("next-writer role") && !calls.contains("next-writer check"));
    Ok(())
}

#[test]
fn required_github_stops_before_providers() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    let _private = setup(&case, false)?;
    case.fixture
        .cli(&case.args(false), Some("private gh folder"))?;
    assert!(!case.fixture.root.path().join("calls").exists());
    Ok(())
}

#[test]
fn private_account_check_reopens_only_its_own_wait() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy.as_object_mut().unwrap().remove("integration");
    case.policy["providers"]
        .as_object_mut()
        .unwrap()
        .remove("fallback");
    let _private = confined(&mut case, false)?;
    case.mode("writer", "429")?;
    let cli = |args: &[&str]| case.fixture.cli(args, None);
    cli(&case.args(true))?;
    cli(&["queue", "work"])?;
    let wait = &cli(&["queue", "status"])?["provider_waits"][0];
    assert!(wait["provider"].as_str().unwrap().starts_with("codex@"));
    assert_eq!(wait["spaces"], json!(["studio/source"]));
    let db = rusqlite::Connection::open(case.fixture.root.path().join("state/factory.sqlite3"))?;
    make_due(&db)?;
    case.mode("writer", "ok")?;
    cli(&["queue", "work"])?;
    assert_eq!(case.audit()?["run"]["status"], "awaiting_approval");
    let checked: String = db.query_row(
        "SELECT provider FROM provider_wait_checks WHERE outcome='passed'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(wait["provider"], checked);
    Ok(())
}

#[test]
fn ci_without_github_is_refused_before_any_provider() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy.as_object_mut().unwrap().remove("integration");
    case.policy["gates"][0]["operation"] = json!({
        "kind":"ci","provider":"github","repository":"example/fixture",
        "workflow":".github/workflows/build.yml","job":"Linux",
        "required_conclusion":"success","workflow_sha256":"a".repeat(64)
    });
    let _private = setup(&case, false)?;
    case.fixture
        .cli(&case.args(false), Some("private gh folder"))?;
    assert!(!case.fixture.root.path().join("calls").exists());
    Ok(())
}

#[test]
fn second_workspace_requires_a_selection_before_cli_probes() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy.as_object_mut().unwrap().remove("integration");
    let _private = setup(&case, false)?;
    let f = &case.fixture;
    let root = f.root.path();
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute_batch("INSERT INTO client_workspaces VALUES('other',NULL,0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at,sign_in)
        VALUES('other','project','other','project','/other','previous',0,'machine');")?;
    let check = [
        "providers",
        "check",
        "--policy",
        "policy.json",
        "--space",
        "studio/source",
    ];
    f.cli(&["space", "sign-in", "studio/source", "--clear"], None)?;
    f.cli(&check, Some("No sign-in"))?;
    assert!(!root.join("calls").exists());
    f.cli(
        &[
            "space",
            "sign-in",
            "studio/source",
            &fs::read_to_string(root.join("expected"))?,
        ],
        None,
    )?;
    f.cli(&check, None)?;
    assert!(case.calls()?.contains("writer check"));
    assert!(case.calls()?.contains("c-reader check"));
    Ok(())
}

#[test]
fn missing_selection_stops_before_any_provider_or_worker() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy.as_object_mut().unwrap().remove("integration");
    let _private = confined(&mut case, false)?;
    let f = &case.fixture;
    f.cli(&["space", "sign-in", "studio/source", "--clear"], None)?;
    let engine = f.root.path().join("engine");
    let script = fs::read_to_string(&engine)?.replace(
        "#!/bin/sh",
        r#"#!/bin/sh
touch "$(dirname "$0")/started""#,
    );
    install(f.root.path(), "engine", &script)?;
    f.cli(&case.args(false), Some("No sign-in"))?;
    for file in ["started", "calls", "gh-called"] {
        assert!(!f.root.path().join(file).exists());
    }
    Ok(())
}

#[test]
fn a_readable_private_marker_stops_a_confined_run_before_model_calls() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    super::scripted_worker(&mut case)?;
    case.policy.as_object_mut().unwrap().remove("integration");
    let _private = setup(&case, false)?;
    let f = &case.fixture;
    let root = f.root.path();
    let foreign = root.join("fake-home/claude");
    fs::create_dir_all(&foreign)?;
    let peer = if cfg!(target_os = "macos") {
        tempfile::tempdir()?
    } else {
        tempfile::tempdir_in("/var/tmp")?
    };
    let path = peer.path().canonicalize()?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    fs::create_dir(path.join("codex"))?;
    fs::set_permissions(path.join("codex"), fs::Permissions::from_mode(0o700))?;
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('other',NULL,0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('other','project','other','project','/other','previous',0);",
    )?;
    f.cli(
        &["space", "sign-in", "other/project", path.to_str().unwrap()],
        None,
    )?;
    fs::write(root.join("peer"), path.to_str().unwrap())?;
    let script = fs::read_to_string(root.join("writer"))?.replace(
        "import os\nexpected",
        r"
if args[0] == 'sandbox':
    peer = pathlib.Path((root / 'peer').read_text()) / 'codex'
    for arg in args:
        if pathlib.Path(arg).parent == peer:
            with open(arg, 'rb'):
                (root / 'readable').write_text(arg)
            print('read',end='')
            sys.exit(5)
    sys.exit(1)
import os
expected",
    );
    install(root, "writer", &script)?;
    f.cli(&case.args(false), Some("Codex sandbox"))?;
    let marker = fs::read_to_string(root.join("readable"))?;
    assert!(!Path::new(&marker).exists());
    assert!(!case.calls()?.contains(" role"));
    assert!(!case.calls()?.contains(" check"));
    Ok(())
}

#[test]
fn unavailable_or_unknown_sign_in_stops_before_model_calls() -> Result<()> {
    for missing in ["writer", "c-reader"] {
        let mut case = Case::new("writer", "c-reader")?;
        case.policy.as_object_mut().unwrap().remove("integration");
        let _private = setup(&case, false)?;
        case.mode(missing, "signed")?;
        case.fixture.cli(
            &case.args(false),
            Some(if missing == "writer" {
                "CODEX_HOME"
            } else {
                "ANTHROPIC_CONFIG_DIR"
            }),
        )?;
        let log = case.calls()?;
        assert!(!log.contains(" role") && !log.contains(" check"));
    }
    Ok(())
}

#[test]
fn report_recheck_uses_the_recorded_checkout() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy = json!({"version":1,"workflow":"security.v1",
        "security":{"revision":case.fixture.base,"folders":["tests"],"checks":["defaults"]},
        "write_paths":[],"timeout_seconds":120,"attempts":1,
        "gates":[{"name":"defaults","operation":{"kind":"native","program":"true","args":[]}}],
        "providers":{"current":{"implement":super::profile("writer"),"review":super::profile("c-reader")}}});
    let private = setup(&case, false)?;
    let f = &case.fixture;
    let root = f.root.path();
    for name in ["writer", "c-reader"] {
        let script=fs::read_to_string(root.join(name))?.replace("if not check and mode == 'report':",r"
if not check:
    if claude:
        proof = dict(fixed=True,file='tests/one.rs',line=1,proof='Check added')
        emit(type='result',subtype='success',is_error=False,result=json.dumps(proof))
    else:
        finding = dict(title='Missing check',severity='low',file='tests/one.rs',line=1,
                       attack_path='An invalid input is accepted',proof='No validation')
        emit(type='item.completed',item=dict(type='agent_message',text=json.dumps(dict(findings=[finding]))))
        emit(type='turn.completed')
    sys.exit()
if not check and mode == 'report':");
        install(root, name, &script)?;
    }
    f.cli(&case.args(false), None)?;
    register_peer(f, &private)?;
    let source = root.join("source");
    fs::write(source.join("tests/one.rs"), "// checked\n")?;
    super::git(&source, &["commit", "-qam", "Validate input"])?;
    let revision = super::git(&source, &["rev-parse", "HEAD"])?;
    let result = f.cli(
        &[
            "run",
            "report",
            "recheck",
            "1",
            "--finding",
            "1",
            "--revision",
            &revision,
            "--policy",
            "policy.json",
        ],
        None,
    )?;
    assert_eq!(result["recheck"]["fixed"], true);
    Ok(())
}

#[test]
fn default_provider_check_preserves_machine_arguments_and_output() -> Result<()> {
    let case = Case::new("writer", "c-reader")?;
    let root = case.fixture.root.path();
    fs::create_dir(root.join("fake-home"))?;
    let script = PROGRAM.replace(
        "log(args[0])",
        r"
import os
assert args[0] != '-c'
home = root / 'fake-home'
if claude:
    assert os.environ['CLAUDE_CONFIG_DIR'] == str(home/'claude')
    assert os.environ['CLAUDE_CODE_OAUTH_TOKEN'] == 'foreign'
else:
    assert os.environ['CODEX_HOME'] == str(home/'codex')
    assert os.environ['OPENAI_API_KEY'] == 'foreign'
log(args[0])",
    );
    for name in ["writer", "c-reader"] {
        install(root, name, &script)?;
    }
    case.prepare()?;
    let cli = |args: &[&str]| case.fixture.cli(args, None);
    let check = ["check-providers", "--policy", "policy.json"];
    let before = cli(&check)?;
    assert_eq!(before, json!({"provider_check":"passed"}));
    cli(&["workspace", "add", "studio", "--own"])?;
    cli(&[
        "space",
        "add",
        "source",
        "--workspace",
        "studio",
        "--no-tracker",
    ])?;
    assert_eq!(cli(&check)?, before);
    assert_eq!(
        cli(&["providers", "check", "--policy", "policy.json"])?["account"],
        "machine"
    );
    Ok(())
}

fn confined(case: &mut Case, github: bool) -> Result<tempfile::TempDir> {
    super::scripted_worker(case)?;
    let private = setup(case, github)?;
    let root = case.fixture.root.path();
    register_peer(&case.fixture, &private)?;
    for program in ["writer", "next-writer"] {
        let script=fs::read_to_string(root.join(program))?.replace("import os\nexpected", r"
if args[0] == 'sandbox':
    peer = pathlib.Path((root/'foreign-folder').read_text())
    assert all(any(pathlib.Path(arg).parent == peer / name for arg in args) for name in ('codex','claude','anthropic','gh'))
    print('denied',end='')
    sys.exit()
import os
expected");
        install(root, program, &script)?;
    }
    Ok(private)
}

fn register_peer(f: &super::Fixture, private: &tempfile::TempDir) -> Result<()> {
    let root = f.root.path();
    let peer = private.path().canonicalize()?.join("foreign");
    fs::create_dir(&peer)?;
    fs::set_permissions(&peer, fs::Permissions::from_mode(0o700))?;
    for name in ["codex", "claude", "anthropic", "gh"] {
        let path = peer.join(name);
        fs::create_dir(&path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('other',NULL,0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('other','project','other','project','/other','previous',0);",
    )?;
    let name = peer.to_str().unwrap();
    f.cli(&["space", "sign-in", "other/project", name], None)?;
    fs::write(root.join("foreign-folder"), name)?;
    Ok(())
}

#[test]
fn sibling_folders_require_a_worker_until_the_sign_in_is_shared() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy.as_object_mut().unwrap().remove("integration");
    let private = setup(&case, false)?;
    let f = &case.fixture;
    let root = f.root.path();
    super::git(root, &["clone", "-q", "tracker", "other"])?;
    f.cli(
        &[
            "space",
            "add",
            "other",
            "--workspace",
            "studio",
            "--no-tracker",
        ],
        None,
    )?;
    let path = private.path().canonicalize()?.join("sibling");
    fs::create_dir(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    f.cli(
        &["space", "sign-in", "studio/other", path.to_str().unwrap()],
        None,
    )?;
    let overview = || f.cli(&["workspace", "list"], None);
    assert_eq!(overview()?["separation"]["code"], "confined_runs_only");
    f.cli(&case.args(false), Some("unattended_worker"))?;
    fs::rename(&path, private.path().join("moved"))?;
    f.cli(&case.args(true), Some("unattended_worker"))?;
    f.cli(&["space", "sign-in", "studio/other", "--machine"], None)?;
    f.cli(&case.args(false), Some("unattended_worker"))?;
    f.cli(&["space", "sign-in", "studio/other", "--clear"], None)?;
    f.cli(&case.args(false), Some("unattended_worker"))?;
    assert!(!root.join("calls").exists() && !root.join("tracker/owner").exists());
    f.cli(
        &[
            "space",
            "connect",
            "studio/other",
            "studio/source",
            "--reason",
            "uses API",
            "--share-sign-in",
        ],
        None,
    )?;
    assert_eq!(overview()?["separation"]["code"], "not_required");
    f.cli(&case.args(false), None)?;
    assert!(case.calls()?.contains("writer role"));
    Ok(())
}

#[test]
fn decision_sources_cannot_include_sign_in_folders() -> Result<()> {
    let mut case = Case::new("writer", "c-reader")?;
    case.policy.as_object_mut().unwrap().remove("integration");
    let private = setup(&case, false)?;
    case.policy["context"] = json!({"decision_sources":["manual"]});
    let root = case.fixture.root.path();
    fs::write(root.join("policy.json"), serde_json::to_vec(&case.policy)?)?;
    let selected = private.path().join("selected");
    for path in [private.path(), selected.as_path(), &selected.join("codex")] {
        case.config["decision_sources"] =
            json!({"manual":{"root":path,"commit":case.fixture.base,"paths":["notes"]}});
        fs::write(root.join("factory.json"), serde_json::to_vec(&case.config)?)?;
        case.fixture.cli(
            &case.args(true),
            Some("decision_sources.manual overlaps a sign-in folder"),
        )?;
    }
    assert!(!root.join("calls").exists());
    Ok(())
}
