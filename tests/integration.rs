#![cfg(unix)]

use std::fs;
use std::process::Command;

#[test]
fn integration_command_is_available() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let config = root.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .arg("--config")
        .arg(config)
        .args(["run", "integrate", "1", "--help"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

use metaphor_factory::store::Store;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, os::unix::fs::PermissionsExt, path::Path};

const GH: &str = r"#!/usr/bin/env python3
import json, os, pathlib, shutil, sys
root = pathlib.Path(os.environ['FIXTURE'])
args = sys.argv[1:]
record = root / 'pr.json'
assert args[0] == 'pr' and args[args.index('--repo')+1] == 'example/fixture'
if args[1] == 'list':
    if (root / 'disconnect').exists():
        (root / 'disconnect').unlink()
        sys.exit(1)
    print(record.read_text() if record.exists() else '[]')
elif args[1] == 'create':
    assert not record.exists()
    head = args[args.index('--head')+1]
    shutil.copyfile(args[args.index('--body-file')+1], root / 'body')
    record.write_text(json.dumps([{
        'number': 17, 'url': 'https://github.com/example/fixture/pull/17', 'state': 'OPEN',
        'headRefOid': (root / 'revision').read_text(), 'headRefName': head,
        'baseRefName': 'main', 'isCrossRepository': False,
    }]))
    (root / 'disconnect').touch()
    sys.exit(1)
else:
    raise AssertionError(args)
";

const DIT: &str = r"#!/usr/bin/env python3
import json, os, pathlib, sys
root = pathlib.Path(os.environ['FIXTURE'])
action = sys.argv[3:]
status = root / 'status'
comments = root / 'comments'
if action == ['workspace', 'current']:
    print('fixture ' + str(root / 'tracker'))
elif action[:2] == ['ai', 'page']:
    print(json.dumps({'schema': 'dit.issue-context', 'version': 1, 'issue': {
        'id': 'fixture-issue', 'number': 1, 'status': status.read_text()
    }}))
elif action[:2] == ['issue', 'show']:
    print(comments.read_text() if comments.exists() else '')
elif action[:2] == ['issue', 'comment']:
    with comments.open('a') as output:
        print(action[-1], file=output)
elif action == ['issue', 'set', 'fixture-issue', 'status=done']:
    status.write_text('done')
else:
    raise AssertionError(action)
";

fn git(cwd: &Path, args: &[&str]) -> anyhow::Result<String> {
    let result = Command::new("git").current_dir(cwd).args(args).output()?;
    anyhow::ensure!(
        result.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

fn install(root: &Path, name: &str, contents: &str) -> anyhow::Result<()> {
    let file = root.join(name);
    fs::write(&file, contents)?;
    fs::set_permissions(file, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

struct Fixture {
    root: tempfile::TempDir,
    revision: String,
}

impl Fixture {
    fn setup() -> anyhow::Result<Self> {
        let root = tempfile::tempdir()?;
        let path = root.path();
        let source = path.join("source");
        let remote = path.join("remote.git");
        let tracker = path.join("tracker");
        let artifacts = path.join("state/artifacts/run-1");
        for dir in [&source, &remote, &tracker.join(".dit"), &artifacts] {
            fs::create_dir_all(dir)?;
        }
        git(&source, &["init", "-q"])?;
        git(&tracker, &["init", "-q"])?;
        git(&remote, &["init", "--bare", "-q"])?;
        git(
            &source,
            &[
                "remote",
                "add",
                "origin",
                remote
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("remote path"))?,
            ],
        )?;
        git(
            &source,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "Fixture revision",
            ],
        )?;
        git(&source, &["push", "origin", "HEAD:refs/heads/main"])?;
        let revision = git(&source, &["rev-parse", "HEAD"])?;
        fs::write(path.join("revision"), &revision)?;
        fs::write(path.join("status"), "review")?;
        fs::write(tracker.join(".dit/config.yaml"), "fixture")?;
        install(path, "gh", GH)?;
        install(path, "dit", DIT)?;
        fs::write(
            path.join("factory.json"),
            r#"{"version":1,"state_dir":"state"}"#,
        )?;
        let policy = serde_json::to_vec(&json!({
            "version":1,"write_paths":["src/"],"timeout_seconds":30,"attempts":1,
            "gates":[{"name":"Fixture gate","operation":{"kind":"native","program":"true","args":[]}}],
            "integration":{"mode":"pull_request","target":"main","branch_prefix":"factory/task-",
                "remote":"origin","approved_push_url":remote,"repository":"example/fixture","complete_on_merge":true}
        }))?;
        let mut digest = String::new();
        for byte in Sha256::digest(&policy) {
            write!(digest, "{byte:02x}")?;
        }
        fs::write(path.join("policy.json"), policy)?;
        fs::write(artifacts.join("integration-required.json"), &digest)?;
        fs::write(
            artifacts.join("handoff.json"),
            serde_json::to_vec(&json!({
                "version":1,"run_id":1,"source":"codex","reviewer":"claude","base":revision,
                "tested":revision,"environment":"local","changed_files":[],"evidence":[],"remaining_work":[]
            }))?,
        )?;
        fs::write(
            artifacts.join("check-assessment.json"),
            r#"{"changed_existing_tests":["tests/one.rs","tests/two.php"]}"#,
        )?;
        let database = path.join("state/factory.sqlite3");
        Store::open_for_write(&database)?;
        let db = rusqlite::Connection::open(database)?;
        db.execute_batch(
            "INSERT INTO runs VALUES (1, 'fixture', 1, 'registered');
            INSERT INTO attempts (id, run_id, status, role) VALUES (1, 1, 'completed', 'review');
            INSERT INTO run_coordination (run_id, issue_id) VALUES (1, 'fixture-issue');",
        )?;
        db.execute(
            "INSERT INTO reviews VALUES (1, 1, ?1, 'local', ?2, ?3, 0, 0)",
            rusqlite::params![revision, digest, source.to_str()],
        )?;
        Ok(Self { root, revision })
    }

    fn cli(&self, args: &[&str], error: Option<&str>) -> anyhow::Result<Value> {
        let root = self.root.path();
        let paths = std::env::join_paths(std::iter::once(root.to_owned()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))?;
        let out = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(root)
            .env("PATH", paths)
            .env("FIXTURE", root)
            .args(args)
            .output()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if let Some(error) = error {
            assert!(!out.status.success());
            assert!(stderr.contains(error), "{stderr}");
            return Ok(Value::Null);
        }
        anyhow::ensure!(out.status.success(), "{stderr}");
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    fn integrate(&self, error: Option<&str>) -> anyhow::Result<Value> {
        self.cli(&["run", "integrate", "1", "--policy", "policy.json"], error)
    }
}

/// The first two words of each DIT comment, in order.
fn recorded(comments: &Path) -> anyhow::Result<Vec<String>> {
    Ok(fs::read_to_string(comments)?
        .lines()
        .map(|line| line.split(' ').take(2).collect::<Vec<_>>().join(" "))
        .collect())
}

#[test]
fn approved_revision_is_pushed_once_and_completion_follows_remote_state() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let root = f.root.path();
    f.integrate(Some("no current approval"))?;
    let source = root.join("source");
    let remote = root.join("remote.git");
    assert_eq!(
        git(&remote, &["for-each-ref", "--format=%(refname)"])?,
        "refs/heads/main"
    );
    f.cli(
        &[
            "run",
            "approve",
            "1",
            "--revision",
            &f.revision,
            "--operator",
            "Fixture",
            "--complete-issue",
        ],
        Some("completes DIT through run integrate"),
    )?;
    f.cli(
        &[
            "run",
            "approve",
            "1",
            "--revision",
            &f.revision,
            "--operator",
            "Fixture",
        ],
        None,
    )?;
    git(
        &source,
        &["remote", "set-url", "--push", "origin", "/wrong/fixture"],
    )?;
    f.integrate(Some("does not match the approved push URL"))?;
    git(
        &source,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            remote.to_str().ok_or_else(|| anyhow::anyhow!("remote"))?,
        ],
    )?;
    f.integrate(Some("GitHub CLI operation failed"))?;
    let receipt = f.integrate(None)?;
    assert_eq!(receipt, f.integrate(None)?);
    assert_eq!(receipt["revision"], f.revision);
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"])?, f.revision);
    assert_eq!(
        git(
            &remote,
            &[
                "rev-parse",
                receipt["branch"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("branch"))?
            ]
        )?,
        f.revision
    );
    let text = fs::read_to_string(root.join("body"))?;
    assert!(text.contains("tests/one.rs") && text.contains("tests/two.php"));
    assert_eq!(fs::read_to_string(root.join("status"))?, "review");
    let comments = root.join("comments");
    assert_eq!(recorded(&comments)?, ["Human approval", "Factory pull"]);
    let record = root.join("pr.json");
    fs::write(
        &record,
        fs::read_to_string(&record)?.replace("OPEN", "CLOSED"),
    )?;
    f.integrate(None)?;
    assert_eq!(fs::read_to_string(root.join("status"))?, "review");
    fs::write(
        &record,
        fs::read_to_string(&record)?.replace("CLOSED", "MERGED"),
    )?;
    f.integrate(None)?;
    assert_eq!(fs::read_to_string(root.join("status"))?, "done");
    assert_eq!(recorded(&comments)?.len(), 4);
    git(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "New revision",
        ],
    )?;
    f.integrate(Some("no longer matches"))?;
    Ok(())
}

#[test]
fn an_unusable_integration_policy_is_refused_before_any_work() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let path = f.root.path().join("policy.json");
    let valid: Value = serde_json::from_slice(&fs::read(&path)?)?;
    f.cli(&["plan", "--policy", "policy.json"], None)?;
    for (field, value) in [
        ("branch_prefix", json!("main")),
        ("target", json!("factory/other")),
        ("remote", Value::Null),
        (
            "approved_push_url",
            json!("https://example.invalid/fixture"),
        ),
        ("repository", json!("fixture")),
    ] {
        let mut policy = valid.clone();
        policy["integration"][field] = value;
        fs::write(&path, serde_json::to_vec(&policy)?)?;
        f.cli(&["plan", "--policy", "policy.json"], Some("integration"))?;
    }
    Ok(())
}
