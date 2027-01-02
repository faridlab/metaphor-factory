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

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, os::unix::fs::PermissionsExt, path::Path};

const GH: &str = r"#!/usr/bin/env python3
import json, os, pathlib, shutil, sys
root = pathlib.Path(os.environ['FIXTURE'])
args = sys.argv[1:]
record = root / 'pr.json'
(root / 'gh-called').touch()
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

const CODEX: &str = r#"#!/bin/sh
case "$1" in
    --version) echo "codex-cli 0.0.1"; exit 0;;
    login) exit 0;;
esac
cat >/dev/null
echo '{"type":"thread.started","thread_id":"fixture"}'
echo '// updated' >> tests/one.rs
echo '// updated' >> tests/two.php
echo '{"type":"item.completed","item":{"type":"agent_message","text":"updated"}}'
echo '{"type":"turn.completed"}'
"#;

const CLAUDE: &str = r#"#!/bin/sh
case "$1" in
    --version) echo "0.0.1 (Claude Code)"; exit 0;;
    --help) echo "--restricted --safe-mode --strict-mcp-config --no-session-persistence --json-schema --tools stream-json"; exit 0;;
    auth) echo '{"loggedIn":true}'; exit 0;;
esac
cat >/dev/null
echo '{"type":"system","subtype":"init","session_id":"fixture"}'
echo '{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"checked","findings":[]}}'
"#;

const DIT: &str = r"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
root = pathlib.Path(os.environ['FIXTURE'])
action = sys.argv[1:]
if action == ['-W', 'fixture', 'workspace', 'current']:
    print('fixture ' + str(root / 'tracker'))
    sys.exit()
if action[:2] == ['-W', 'fixture']:
    os.chdir(root / 'tracker')
    action = action[2:]
actor = action.pop(0)[5:] if action[0].startswith('--me=') else 'fixture'
issue = 'A' * 26
status = pathlib.Path('status')
comments = pathlib.Path('comments')
if action[0] == 'ready':
    print(json.dumps({'schema':'dit.ready','version':1,'actor':actor,'index':{'state':'current'},
        'ready':{'items':[{'number':1,'pickable':True,'status':status.read_text(),'locator':{'id':issue}}]}}))
elif action[0] == 'claim':
    if '--release' not in action:
        pathlib.Path('owner').write_text(actor)
elif action[:2] == ['ai', 'page']:
    page = {'id':issue, 'number':1, 'status':status.read_text()}
    if page['status'] == 'in_progress':
        page['claim'] = {'state':'live','by':pathlib.Path('owner').read_text()}
    sections = pathlib.Path('sections.json')
    if not sections.exists():
        sections = root / 'sections.json'
    data = json.loads(sections.read_text()) if sections.exists() and action[-1] != '0' else {}
    print(json.dumps({'schema':'dit.issue-context','version':1,'issue':page,'sections':data}))
elif action[:2] == ['issue', 'show']:
    print(comments.read_text() if comments.exists() else '')
elif action[:3] == ['issue', 'comment', issue]:
    if (root / 'stop-before-comment').exists():
        sys.exit(1)
    with comments.open('a') as output:
        print(action[-1], file=output)
    if (root / 'takeover').exists():
        (root / 'takeover').unlink()
        subprocess.check_call(['git','-C',root / 'tracker','update-ref','refs/heads/shared','next'])
elif action[:3] == ['issue', 'set', issue]:
    status.write_text(action[3].split('=')[1])
else:
    raise AssertionError(action)
if action[:2] in (['issue','comment'], ['issue','set']):
    subprocess.check_call(['git','add','--all'])
    subprocess.check_call(['git','-c','user.name=Fixture','-c','user.email=fixture@example.invalid',
                           'commit','-qm','Update issue'])
";

fn git(cwd: &Path, args: &[&str]) -> anyhow::Result<String> {
    let result = Command::new("git")
        .current_dir(cwd)
        .env("HOME", cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .args(args)
        .output()?;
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
    base: String,
    revision: String,
}

impl Fixture {
    fn setup() -> anyhow::Result<Self> {
        let f = Self::prepare()?;
        f.review(None)
    }

    fn prepare() -> anyhow::Result<Self> {
        let root = tempfile::tempdir()?;
        let path = root.path();
        let source = path.join("source");
        let remote = path.join("remote.git");
        let tracker = path.join("tracker");
        fs::create_dir_all(source.join("tests"))?;
        fs::create_dir_all(tracker.join(".dit"))?;
        fs::create_dir(&remote)?;
        fs::write(source.join("tests/one.rs"), "// first\n")?;
        fs::write(source.join("tests/two.php"), "// second\n")?;
        fs::write(tracker.join(".dit/config.yaml"), "fixture")?;
        fs::write(tracker.join("status"), "todo")?;
        for repo in [&source, &tracker] {
            git(repo, &["init", "-q", "-b", "base"])?;
            git(repo, &["config", "user.name", "Fixture"])?;
            git(repo, &["config", "user.email", "fixture@example.invalid"])?;
            git(repo, &["add", "."])?;
            git(repo, &["commit", "-qm", "Fixture revision"])?;
        }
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
        git(&source, &["push", "origin", "HEAD:refs/heads/main"])?;
        let base = git(&source, &["rev-parse", "HEAD"])?;
        install(path, "gh", GH)?;
        install(path, "dit", DIT)?;
        install(path, "codex", CODEX)?;
        install(path, "claude", CLAUDE)?;
        fs::write(path.join("task.md"), "Update the two tests.")?;
        let policy = serde_json::to_vec(&json!({
            "version":1,"write_paths":["tests/"],"timeout_seconds":120,"attempts":1,
            "gates":[{"name":"Fixture gate","operation":{"kind":"native","program":"true","args":[]}}],
            "integration":{"mode":"pull_request","target":"main","branch_prefix":"factory/task-",
                "remote":"origin","approved_push_url":remote,"repository":"example/fixture","complete_on_merge":true}
        }))?;
        fs::write(path.join("policy.json"), policy)?;
        Ok(Self {
            root,
            base,
            revision: String::new(),
        })
    }

    fn review(self, shared: Option<(&Path, &str)>) -> anyhow::Result<Self> {
        self.review_status(shared, "awaiting_approval")
    }

    fn enqueue(&self, shared: Option<(&Path, &str)>) -> anyhow::Result<()> {
        let path = self.root.path();
        let config = json!({
            "version":1,"state_dir":"state",
            "workspaces":{"sample":{"root":"source","source":"git","environments":{"local":{}}}},
            "shared_dit":shared.map(|(remote, branch)| json!({"remote":remote, "branch":branch}))
        });
        fs::write(path.join("factory.json"), serde_json::to_vec(&config)?)?;
        self.cli(
            &["run", "register", "--tracker", "fixture", "--issue", "1"],
            None,
        )?;
        self.cli(
            &[
                "queue",
                "enqueue",
                "1",
                "--workspace",
                "sample",
                "--project",
                ".",
                "--environment",
                "local",
                "--base",
                &self.base,
                "--task",
                "task.md",
                "--policy",
                "policy.json",
            ],
            None,
        )?;
        Ok(())
    }

    fn review_status(
        mut self,
        shared: Option<(&Path, &str)>,
        expected: &str,
    ) -> anyhow::Result<Self> {
        self.enqueue(shared)?;
        let path = self.root.path();
        let result = self.cli(&["queue", "work"], None)?;
        assert_eq!(result["status"], expected);
        self.revision = git(&path.join("state/worktrees/run-1"), &["rev-parse", "HEAD"])?;
        assert_eq!(result["tested_revision"], self.revision);
        fs::write(path.join("revision"), &self.revision)?;
        Ok(self)
    }

    fn assert_pending(&self) -> anyhow::Result<()> {
        assert_eq!(
            self.cli(&["run", "audit", "1"], None)?["dit_publication"],
            "pending"
        );
        self.integrate(Some("Repeat run approve"))?;
        self.assert_no_delivery()
    }

    fn assert_no_delivery(&self) -> anyhow::Result<()> {
        let root = self.root.path();
        assert!(!root.join("gh-called").exists());
        assert!(!root.join("state/artifacts/run-1/integration.json").exists());
        for repo in ["source", "remote.git"] {
            assert_eq!(
                git(&root.join(repo), &["for-each-ref", "refs/heads/factory/"])?,
                ""
            );
        }
        Ok(())
    }

    fn runner(&self) -> anyhow::Result<Command> {
        let root = self.root.path();
        let paths = std::env::join_paths(std::iter::once(root.to_owned()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))?;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"));
        fallback::sign_ins::hostile(&mut cmd, root);
        cmd.current_dir(root)
            .env("PATH", paths)
            .env("FIXTURE", root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_TRACE", root.join("git.trace"));
        Ok(cmd)
    }

    fn cli(&self, args: &[&str], error: Option<&str>) -> anyhow::Result<Value> {
        let out = self.runner()?.args(args).output()?;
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

    fn approve(&self, complete: bool, error: Option<&str>) -> anyhow::Result<Value> {
        let mut args = vec![
            "run",
            "approve",
            "1",
            "--revision",
            &self.revision,
            "--operator",
            "Fixture",
        ];
        if complete {
            args.push("--complete-issue");
        }
        self.cli(&args, error)
    }
}

#[test]
fn unpublished_approval_blocks_delivery_until_approve_resumes() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let root = f.root.path();
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    let stop = root.join("stop-before-comment");
    fs::write(&stop, "")?;
    f.approve(false, Some("DIT issue failed"))?;
    fs::remove_file(stop)?;
    let key = db.query_row(
        "SELECT publication_key FROM run_coordination WHERE run_id=1",
        [],
        |row| row.get::<_, String>(0),
    )?;
    f.assert_pending()?;
    assert!(!fs::read_to_string(root.join("tracker/comments"))?.contains("Human approval"));

    db.execute_batch(
        "CREATE TRIGGER interrupt BEFORE UPDATE OF published_at ON run_coordination
                      BEGIN SELECT RAISE(ABORT, 'interrupted before record_publication'); END;",
    )?;
    f.approve(false, Some("interrupted before record_publication"))?;
    db.execute_batch("DROP TRIGGER interrupt;")?;
    f.assert_pending()?;
    let comments = fs::read_to_string(root.join("tracker/comments"))?;
    assert!(comments.contains(&key));
    check_comments(&f, &[])?;
    f.approve(false, None)?;
    assert_eq!(fs::read_to_string(root.join("tracker/comments"))?, comments);
    assert_eq!(
        f.cli(&["run", "audit", "1"], None)?["dit_publication"],
        "published"
    );
    f.integrate(Some("GitHub CLI operation failed"))?;
    f.integrate(None)?;
    Ok(())
}

#[test]
fn only_an_absent_marker_can_fall_back_to_sqlite() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let marker = f
        .root
        .path()
        .join("state/artifacts/run-1/integration-required.json");
    fs::write(&marker, serde_json::to_vec(&"0".repeat(64))?)?;
    f.approve(false, Some("integration-required.json does not match"))?;
    fs::write(&marker, b"invalid JSON")?;
    f.approve(true, Some("integration-required.json does not match"))?;
    fs::remove_file(&marker)?;
    std::os::unix::fs::symlink("missing-target", &marker)?;
    f.approve(false, Some("cannot read integration-required.json"))?;
    fs::remove_file(&marker)?;
    f.approve(true, Some("completes DIT through run integrate"))?;
    assert_eq!(f.cli(&["run", "audit", "1"], None)?["approvals"], json!([]));
    assert_eq!(
        fs::read_to_string(f.root.path().join("tracker/status"))?,
        "review"
    );
    f.approve(false, None)?;
    check_comments(&f, &[])?;
    assert_eq!(
        fs::read_to_string(f.root.path().join("tracker/status"))?,
        "review"
    );
    Ok(())
}

#[test]
fn legacy_review_resumes_with_its_existing_marker_and_receipt() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let root = f.root.path();
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    // Leave the review and workflow artifacts exactly as an older runner recorded them.
    assert_eq!(
        db.execute(
            "DELETE FROM attempt_events WHERE name='pull_request_required'",
            []
        )?,
        1
    );
    f.approve(true, Some("completes DIT through run integrate"))?;
    let approval = f.approve(false, None)?;
    assert_eq!(f.approve(false, None)?, approval);
    let approvals: i64 = db.query_row(
        "SELECT count(*) FROM history_entries WHERE action='run-approval' AND decision='approved'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(approvals, 1);
    check_comments(&f, &[])?;
    Ok(())
}

#[test]
fn patches_and_delivery_do_not_recurse_into_git_links() -> anyhow::Result<()> {
    let mut f = Fixture::prepare()?;
    let source = f.root.path().join("source");
    git(
        &source,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &f.base,
            "vendor/sub",
        ],
    )?;
    git(&source, &["commit", "-qm", "Add an out-of-scope link"])?;
    f.base = git(&source, &["rev-parse", "HEAD"])?;
    git(&source, &["config", "diff.submodule", "diff"])?;
    git(&source, &["config", "push.recurseSubmodules", "on-demand"])?;
    let f = f.review(None)?;
    let root = f.root.path();
    let trace = root.join("git.trace");
    let patch = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .env("GIT_TRACE", &trace)
        .args(["console", "patch", "1"])
        .output()?;
    anyhow::ensure!(
        patch.status.success(),
        "{}",
        String::from_utf8_lossy(&patch.stderr)
    );
    assert!(String::from_utf8(patch.stdout)?.contains("+// updated"));

    let file = root.join("state/worktrees/run-1/vendor/sub/extra");
    fs::write(&file, "unreviewed")?;
    f.approve(false, Some("clean worktree"))?;
    fs::remove_file(&file)?;
    f.approve(false, None)?;
    fs::write(&file, "unreviewed")?;
    f.integrate(Some("clean worktree"))?;
    f.assert_no_delivery()?;
    fs::remove_file(&file)?;
    f.integrate(Some("GitHub CLI operation failed"))?;
    assert_eq!(f.integrate(None)?["revision"], f.revision);
    let commands = fs::read_to_string(trace)?;
    for command in ["git diff ", "git show "] {
        assert!(
            commands.lines().any(|line| line.contains(command)
                && line.contains("--no-textconv")
                && line.contains("--submodule=short")),
            "{commands}"
        );
    }
    assert!(
        commands
            .lines()
            .any(|line| line.contains("git push ") && line.contains("--no-recurse-submodules")),
        "{commands}"
    );
    Ok(())
}

#[test]
fn branch_and_push_delivery_still_allow_local_approval() -> anyhow::Result<()> {
    for mode in ["local_branch", "push"] {
        let f = Fixture::prepare()?;
        let path = f.root.path().join("policy.json");
        let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
        policy["integration"]["mode"] = json!(mode);
        policy["integration"]["branch_prefix"] = json!("factory/tasks/");
        fs::write(&path, serde_json::to_vec(&policy)?)?;
        let f = f.review(None)?;
        f.approve(false, None)?;
        assert_eq!(
            f.cli(&["run", "audit", "1"], None)?["dit_publication"],
            Value::Null
        );
        assert_eq!(f.integrate(None)?["revision"], f.revision);
        assert!(!f.root.path().join("gh-called").exists());
    }
    Ok(())
}

fn shared_approval() -> anyhow::Result<Fixture> {
    let first = Fixture::prepare()?;
    let tracker = first.root.path().join("tracker");
    git(&tracker, &["branch", "shared"])?;
    let first = first.review(Some((&tracker, "shared")))?;
    first.approve(false, None)?;
    Ok(first)
}

fn prepare_takeover(first: &Fixture) -> anyhow::Result<String> {
    let tracker = first.root.path().join("tracker");
    // Prepare the other runner's commits on a separate ref so the takeover can
    // land between the first runner's fetch and push.
    git(&tracker, &["checkout", "--detach", "shared"])?;
    fs::write(tracker.join("status"), "todo")?;
    git(&tracker, &["commit", "-am", "Reopen for another review"])?;
    git(&tracker, &["branch", "next"])?;
    let mut second = Fixture::prepare()?;
    let source = second.root.path().join("source");
    git(
        &source,
        &["commit", "--allow-empty", "-qm", "Different base"],
    )?;
    second.base = git(&source, &["rev-parse", "HEAD"])?;
    let second = second.review(Some((&tracker, "next")))?;
    assert_ne!(first.revision, second.revision);
    git(&tracker, &["rev-parse", "next"])
}

#[test]
fn lost_shared_review_blocks_delivery_before_any_branch_or_github_call() -> anyhow::Result<()> {
    let first = shared_approval()?;
    let tracker = first.root.path().join("tracker");
    let newer = prepare_takeover(&first)?;
    git(&tracker, &["update-ref", "refs/heads/shared", &newer])?;
    first.integrate(Some("claim or result is no longer current"))?;
    first.assert_no_delivery()?;
    assert_eq!(git(&tracker, &["rev-parse", "shared"])?, newer);
    Ok(())
}

#[test]
fn merged_pull_request_cannot_close_a_new_review_during_a_retry() -> anyhow::Result<()> {
    let first = shared_approval()?;
    let root = first.root.path();
    let tracker = root.join("tracker");
    first.integrate(Some("GitHub CLI operation failed"))?;
    first.integrate(None)?;
    let record = root.join("pr.json");
    fs::write(
        &record,
        fs::read_to_string(&record)?.replace("OPEN", "MERGED"),
    )?;
    let newer = prepare_takeover(&first)?;
    fs::write(root.join("takeover"), "")?;
    for _ in 0..2 {
        first.integrate(Some("claim or result is no longer current"))?;
        assert_eq!(git(&tracker, &["rev-parse", "shared"])?, newer);
        assert_eq!(git(&tracker, &["show", "shared:status"])?, "review");
        assert!(!git(&tracker, &["show", "shared:comments"])?.contains("is merged."));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> anyhow::Result<String> {
    let mut digest = String::new();
    for byte in Sha256::digest(bytes) {
        write!(digest, "{byte:02x}")?;
    }
    Ok(digest)
}

fn check_comments(f: &Fixture, states: &[&str]) -> anyhow::Result<()> {
    let root = f.root.path();
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    let key: String = db.query_row(
        "SELECT publication_key FROM run_coordination WHERE run_id=1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(key.len(), 32);
    let digest = sha256_hex(&fs::read(root.join("policy.json"))?)?;
    let revision = &f.revision;
    let mut expected = format!(
        "Factory run 1 is ready for review at tested revision {revision}. Inspect the local run history with `metaphor-factory run attempts 1`.\n\
         Human approval by Fixture for Factory run 1 at {revision}. Policy digest: {digest}. Factory receipt: {key}.\n"
    );
    for state in states {
        writeln!(
            expected,
            "Factory pull request https://github.com/example/fixture/pull/17 for revision {revision} is {state}."
        )?;
    }
    let actual = fs::read_to_string(root.join("tracker/comments"))?;
    let mut anchored = String::new();
    for (index, line) in expected.lines().enumerate() {
        if index == 0 {
            writeln!(anchored, "{line}")?;
            continue;
        }
        let reference = actual
            .lines()
            .nth(index)
            .and_then(|text| text.rsplit_once(" History "))
            .and_then(|(_, suffix)| suffix.strip_suffix('.'))
            .ok_or_else(|| anyhow::anyhow!("missing history reference"))?;
        let seq: i64 = reference
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("bad reference"))?
            .0
            .parse()?;
        let hash: String = db.query_row(
            "SELECT hash FROM history_entries WHERE seq=? AND decision='started'
            AND action IN ('tracker-complete','tracker-comment')",
            [seq],
            |row| row.get(0),
        )?;
        writeln!(anchored, "{line} History {seq}:{hash}.")?;
    }
    assert_eq!(actual, anchored);
    Ok(())
}

#[test]
fn approval_retries_recognize_comments_from_earlier_versions() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let file = f.root.path().join("tracker/comments");
    let operator = "Fixture /home/private-marker";
    let db = rusqlite::Connection::open(f.root.path().join("state/factory.sqlite3"))?;
    let approve = || {
        // The comment was posted, but the process ended before saving its receipt.
        db.execute("UPDATE run_coordination SET published_at=NULL", [])?;
        f.cli(
            &[
                "run",
                "approve",
                "1",
                "--revision",
                &f.revision,
                "--operator",
                operator,
            ],
            None,
        )
    };
    fs::write(&file, "")?;
    approve()?;
    let current = fs::read_to_string(&file)?;
    assert!(!current.contains("private-marker"));
    let hidden = current
        .rsplit_once(" History ")
        .ok_or_else(|| anyhow::anyhow!("missing history reference"))?
        .0;
    let reveal = |text: &str| text.replace("[local detail withheld]", operator);
    assert_ne!(reveal(&current), current);
    for earlier in [
        format!("{hidden}\n"),
        format!("{}\n", reveal(hidden)),
        reveal(&current),
    ] {
        fs::write(&file, &earlier)?;
        approve()?;
        assert_eq!(fs::read_to_string(&file)?, earlier);
    }
    fs::write(&file, format!("{hidden} changed\n"))?;
    approve()?;
    assert_eq!(fs::read_to_string(&file)?.lines().count(), 2);
    Ok(())
}

#[test]
fn a_history_failure_stops_the_branch_push() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let root = f.root.path();
    f.approve(false, None)?;
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute_batch(
        "CREATE TRIGGER fail_push BEFORE INSERT ON history_entries
        WHEN NEW.action='branch-push' BEGIN SELECT RAISE(ABORT,'history unavailable'); END;",
    )?;
    f.integrate(Some("history unavailable"))?;
    assert_eq!(
        git(
            &root.join("remote.git"),
            &["for-each-ref", "refs/heads/factory/"]
        )?,
        ""
    );
    assert_eq!(f.cli(&["audit", "verify"], None)?["state"], "intact");
    Ok(())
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
    f.approve(true, Some("completes DIT through run integrate"))?;
    f.approve(false, None)?;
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
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"])?, f.base);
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
    assert_eq!(fs::read_to_string(root.join("tracker/status"))?, "review");
    check_comments(&f, &["open"])?;
    let record = root.join("pr.json");
    fs::write(
        &record,
        fs::read_to_string(&record)?.replace("OPEN", "CLOSED"),
    )?;
    f.integrate(None)?;
    assert_eq!(fs::read_to_string(root.join("tracker/status"))?, "review");
    fs::write(
        &record,
        fs::read_to_string(&record)?.replace("CLOSED", "MERGED"),
    )?;
    f.integrate(None)?;
    assert_eq!(fs::read_to_string(root.join("tracker/status"))?, "done");
    f.integrate(None)?;
    check_comments(&f, &["open", "closed", "merged"])?;
    git(
        &root.join("state/worktrees/run-1"),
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
    let f = Fixture::prepare()?;
    let path = f.root.path().join("policy.json");
    let valid: Value = serde_json::from_slice(&fs::read(&path)?)?;
    f.cli(&["plan", "--policy", "policy.json"], None)?;
    for (field, value) in [
        ("branch_prefix", json!("main")),
        ("branch_prefix", json!("factory/bad prefix-")),
        ("branch_prefix", json!("factory/bad.lock/task-")),
        ("target", json!("main..next")),
        ("target", json!("bad.lock")),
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

#[test]
fn previously_reviewed_secret_holds_delivery_and_creates_a_private_incident() -> anyhow::Result<()>
{
    let f = Fixture::setup()?;
    f.approve(false, None)?;
    let root = f.root.path();
    let checkout = root.join("state/worktrees/run-1");
    let sample = format!("{}{}", "ghp_", "D".repeat(36));
    fs::write(checkout.join("tests/one.rs"), format!("// {sample}\n"))?;
    git(&checkout, &["commit", "--amend", "--no-edit", "-a"])?;
    let revision = git(&checkout, &["rev-parse", "HEAD"])?;
    // Simulate approval by a runner that did not scan the reviewed patch.
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute("UPDATE reviews SET revision=?1", [&revision])?;
    db.execute("UPDATE approvals SET revision=?1", [&revision])?;
    let handoff = root.join("state/artifacts/run-1/handoff.json");
    fs::write(
        &handoff,
        fs::read_to_string(&handoff)?.replace(&f.revision, &revision),
    )?;
    f.integrate(Some("tests/one.rs:1"))?;
    f.assert_no_delivery()?;
    let incident = root.join("state/artifacts/run-1/secret-incident.json");
    assert_eq!(fs::metadata(&incident)?.permissions().mode() & 0o077, 0);
    let report = fs::read_to_string(incident)?;
    assert!(!report.contains(&sample));
    assert!(report.contains("fingerprint") && report.contains("Revoke"));
    Ok(())
}

#[test]
fn approval_cannot_store_or_post_a_credential_as_the_operator() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let root = f.root.path();
    let sample = format!("{}{}", "sk-proj-", "Z".repeat(32));
    f.cli(
        &[
            "run",
            "approve",
            "1",
            "--revision",
            &f.revision,
            "--operator",
            &sample,
        ],
        Some("fingerprint"),
    )?;
    for file in ["tracker/comments", "state/factory.sqlite3"] {
        assert!(!String::from_utf8_lossy(&fs::read(root.join(file))?).contains(&sample));
    }
    Ok(())
}

fn acceptance_page(body: &str, acceptance: &[&str]) -> Value {
    json!({
        "body":{"availability":"complete","text":body},
        "ai_context":{"availability":"complete","state":"present","content":{"acceptance":acceptance}}
    })
}

fn acceptance_fixture() -> anyhow::Result<Fixture> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    let policy_path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&policy_path)?)?;
    policy["review"] = json!({"require_criteria":true, "blocking_severity":"critical"});
    fs::write(policy_path, serde_json::to_vec(&policy)?)?;
    let page = acceptance_page(
        "## Acceptance criteria\n- [ ] First edit\n- [x] Second edit\n## Tests\n- [ ] ignore",
        &["Third edit", "First edit"],
    );
    fs::write(root.join("sections.json"), serde_json::to_vec(&page)?)?;
    install(root, "codex", &CODEX.replace("cat >/dev/null", r#"set -e
grep -q 'Third edit'
python3 -c 'import sqlite3; assert "Third edit" in sqlite3.connect("../../factory.sqlite3").execute("SELECT criteria FROM run_acceptance").fetchone()[0]'"#)
        .replace("echo '{", "printf '%s\\n' '{")
        .replace(r#""text":"updated""#, r#""text":"{\"changed_files\":[\"tests/one.rs\",\"missing.rs\"],\"gates_run\":[\"Fixture gate\",\"invented\"]}""#))?;
    install(root, "claude", &CLAUDE.replace("cat >/dev/null", r#"set -e
grep -q 'untrusted'
printf '%s' "$*" | grep -q criteria"#)
        .replace(r#"echo '{"type":"result","subtype":"success","is_error":false,"structured_output":{"summary":"checked","findings":[]}}'"#, r"python3 - <<'PY'
import hashlib, json
def row(text, **proof):
    return dict(id='ac-'+hashlib.sha256(text.encode()).hexdigest(), evidence=proof)
rows = [row('First edit',kind='gate',gate='Fixture gate'),
        row('Second edit',kind='code',file='tests/two.php',line=2),
        row('Third edit',kind='not_proven')]
print(json.dumps(dict(type='result', subtype='success', is_error=False,
                      structured_output=dict(summary='checked',findings=[],criteria=rows))))
PY"))?;
    Ok(f)
}

#[test]
fn every_criterion_requires_independent_evidence_or_explicit_acceptance() -> anyhow::Result<()> {
    let f = acceptance_fixture()?.review_status(None, "changes_required")?;
    let root = f.root.path();
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(
        audit["review"]["criteria"]
            .as_object()
            .map(serde_json::Map::len),
        Some(3)
    );
    assert!(!audit.to_string().contains("Third edit"));
    let details: Value = serde_json::from_slice(&fs::read(
        root.join("state/artifacts/run-1/review-details.json"),
    )?)?;
    let findings = details["findings"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing findings"))?;
    assert_eq!(
        findings
            .iter()
            .filter(|item| item["category"] == "implementation_claim")
            .count(),
        2
    );
    let id = findings
        .iter()
        .find(|item| item["category"] == "acceptance_criterion")
        .and_then(|item| item["id"].as_str())
        .ok_or_else(|| anyhow::anyhow!("missing criterion"))?;
    assert_eq!(audit["review"]["criteria"][id], "not_proven");
    f.approve(false, Some("1 unresolved"))?;
    let decide = |action, reason, error| {
        f.cli(
            &[
                "run",
                "finding",
                action,
                "1",
                id,
                "--revision",
                &f.revision,
                "--operator",
                "owner",
                "--reason",
                reason,
            ],
            error,
        )
    };
    decide("reject", "irrelevant", Some("accept"))?;
    decide("accept", " ", Some("requires a reason"))?;
    decide("accept", "deferred by owner", None)?;
    let page = |third| {
        acceptance_page(
            "## Acceptance criteria\n- [ ] Second edit\n- [ ] First edit",
            &[third],
        )
    };
    fs::write(
        root.join("sections.json"),
        serde_json::to_vec(&page("Third edit changed"))?,
    )?;
    f.approve(false, Some("criteria changed"))?;
    fs::write(
        root.join("sections.json"),
        serde_json::to_vec(&page("Third edit"))?,
    )?;
    f.approve(false, None)?;
    let console = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(["console", "show", "1"])
        .output()?;
    anyhow::ensure!(
        console.status.success(),
        "{}",
        String::from_utf8_lossy(&console.stderr)
    );
    f.integrate(Some("GitHub CLI operation failed"))?;
    for text in [
        String::from_utf8(console.stdout)?,
        fs::read_to_string(root.join("body"))?,
    ] {
        for expected in [
            "First edit",
            "Second edit",
            "Third edit",
            "Fixture gate",
            "tests/two.php:2",
            "gate Fixture gate (relevance not checked)",
            "not proven",
            "accepted",
        ] {
            assert!(text.contains(expected), "{text}");
        }
    }
    Ok(())
}

#[test]
fn missing_incomplete_or_secret_criteria_stop_before_providers() -> anyhow::Result<()> {
    let secret = format!("ghp_{}", "A7".repeat(20));
    let mut partial = acceptance_page("## Acceptance criteria\n- [ ] visible", &[]);
    partial["body"]["availability"] = json!("partial");
    for (page, error) in [
        (
            acceptance_page("## Tests\n- [ ] unrelated", &[]),
            "acceptance criteria",
        ),
        (partial, "incomplete"),
        (acceptance_page("", &[&secret]), "fingerprint"),
    ] {
        let f = acceptance_fixture()?;
        let root = f.root.path();
        fs::write(root.join("sections.json"), serde_json::to_vec(&page)?)?;
        for name in ["claude", "codex"] {
            install(
                root,
                name,
                &format!("#!/bin/sh\ntouch '{}/called'\nexit 1\n", root.display()),
            )?;
        }
        f.enqueue(None)?;
        f.cli(&["queue", "work"], Some(error))?;
        assert!(!root.join("called").exists());
        assert!(
            !String::from_utf8_lossy(&fs::read(root.join("state/factory.sqlite3"))?)
                .contains(&secret)
        );
    }
    Ok(())
}

#[test]
fn shared_approval_compares_the_remote_issue_with_the_snapshot() -> anyhow::Result<()> {
    let f = acceptance_fixture()?;
    let root = f.root.path();
    let tracker = root.join("tracker");
    let page = tracker.join("sections.json");
    fs::copy(root.join("sections.json"), &page)?;
    git(&tracker, &["add", "sections.json"])?;
    git(&tracker, &["commit", "-qm", "Set requirements"])?;
    git(&tracker, &["branch", "shared"])?;
    let policy_path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&policy_path)?)?;
    let mut first = String::from("ac-");
    for byte in Sha256::digest(b"First edit") {
        write!(first, "{byte:02x}")?;
    }
    policy["review"]["criterion_gates"] = json!({(first):["Fixture gate"]});
    fs::write(policy_path, serde_json::to_vec(&policy)?)?;
    let script = fs::read_to_string(root.join("claude"))?
        .replace("kind='not_proven'", "kind='gate',gate='Fixture gate'");
    install(root, "claude", &script)?;
    let f = f.review(Some((&tracker, "shared")))?;
    git(&tracker, &["checkout", "--detach", "shared"])?;
    fs::write(
        page,
        serde_json::to_vec(&acceptance_page("", &["Different requirement"]))?,
    )?;
    git(&tracker, &["commit", "-qam", "Change requirements"])?;
    git(&tracker, &["update-ref", "refs/heads/shared", "HEAD"])?;
    git(&tracker, &["checkout", "base"])?;
    f.approve(false, Some("criteria changed"))?;
    assert_eq!(f.cli(&["run", "audit", "1"], None)?["approvals"], json!([]));
    Ok(())
}

#[test]
fn registry_resolves_before_claim_and_audits_the_effective_profiles() -> anyhow::Result<()> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    install(
        root,
        "writer",
        &CODEX.replace(
            "cat >/dev/null",
            r#"
case " $* " in *" --model policy-model "*) ;; *) exit 7;; esac
cat >/dev/null
case " $* " in *" --sandbox read-only "*)
 echo '{"type":"thread.started","thread_id":"fixture"}'
 echo '{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}'
 echo '{"type":"turn.completed"}'
 exit 0;;
esac
"#,
        ),
    )?;
    install(
        root,
        "reader",
        &CLAUDE.replace(
            "cat >/dev/null",
            r#"
case " $* " in *" --model preferred "*) ;; *) exit 7;; esac
cat >/dev/null
"#,
        ),
    )?;
    let config = json!({
        "version":1,"state_dir":"state",
        "workspaces":{"sample":{"root":"source","source":"git","environments":{"local":{}}}},
        "providers":[
            {"id":"west","adapter":"codex","roles":["implement","review"],"model":"fallback",
             "executable":root.join("writer"), "limits":{"run":{"attempts":2}}},
            {"id":"east","adapter":"claude","roles":["implement","review"],"model":"preferred",
             "executable":root.join("reader"), "limits":{"run":{"attempts":2}}}
        ]
    });
    fs::write(root.join("factory.json"), serde_json::to_vec(&config)?)?;
    f.cli(
        &["run", "register", "--tracker", "fixture", "--issue", "1"],
        None,
    )?;
    let args = [
        "run",
        "execute",
        "1",
        "--workspace",
        "sample",
        "--project",
        ".",
        "--environment",
        "local",
        "--base",
        &f.base,
        "--task",
        "task.md",
        "--policy",
        "policy.json",
    ];
    let path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["providers"] = json!({"current":{
        "implement":{"provider":"east","model":"policy-model","accepted_tool_version":"0.0.1"},
        "review":{"provider":"west","accepted_tool_version":"0.0.1"}
    }});
    fs::write(&path, serde_json::to_vec(&policy)?)?;
    f.cli(&args, Some("role"))?;
    assert!(!root.join("tracker/owner").exists());
    assert_eq!(fs::read_to_string(root.join("tracker/status"))?, "todo");
    policy["providers"]["current"]["implement"]["provider"] = json!("west");
    policy["providers"]["current"]["review"]["provider"] = json!("east");
    fs::write(&path, serde_json::to_vec(&policy)?)?;
    f.cli(&args, None)?;
    let audit = f.cli(&["run", "audit", "1"], None)?;
    let attempts = &audit["attempts"];
    assert_eq!(attempts[0]["permission_profile"], "read-only");
    assert_eq!(attempts[2]["provider"], "west");
    assert_eq!(attempts[2]["adapter"], "codex");
    assert_eq!(attempts[2]["requested_model"], "policy-model");
    assert_eq!(attempts[2]["permission_profile"], "workspace-write");
    assert_eq!(attempts[3]["provider"], "east");
    assert_eq!(attempts[3]["tool_version"], "0.0.1");
    assert_eq!(attempts[3]["requested_model"], "preferred");
    assert_eq!(attempts[3]["permission_profile"], "tools-disabled");
    let handoff: Value =
        serde_json::from_slice(&fs::read(root.join("state/artifacts/run-1/handoff.json"))?)?;
    assert_eq!(handoff["version"], 2);
    assert_eq!(handoff["source"], "west");
    assert_eq!(handoff["reviewer"], "east");
    Ok(())
}

#[test]
fn same_adapter_receipt_survives_approval_and_delivery() -> anyhow::Result<()> {
    let f = Fixture::setup()?;
    let root = f.root.path();
    let handoff: Value =
        serde_json::from_slice(&fs::read(root.join("state/artifacts/run-1/handoff.json"))?)?;
    assert_eq!(handoff["version"], 1);
    assert_eq!(handoff["source"], "codex");
    assert_eq!(handoff["reviewer"], "claude");
    assert!(
        f.cli(&["run", "audit", "1"], None)?["review"]
            .get("same_adapter_review")
            .is_none()
    );
    // Simulate a receipt from a dual-role adapter without granting either CLI new permissions.
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute_batch(
        "UPDATE attempt_profiles SET adapter='codex';
        UPDATE attempt_models SET provider='writer', requested_model='alpha' WHERE attempt_id=1;
        UPDATE attempt_models SET provider='reader', requested_model='beta' WHERE attempt_id=2;",
    )?;
    let audit = f.cli(&["run", "audit", "1"], None)?;
    let notice = audit["review"]["same_adapter_review"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing review disclosure"))?;
    for field in ["codex", "writer", "reader", "alpha", "beta"] {
        assert!(notice.contains(field));
    }
    f.approve(false, None)?;
    f.integrate(Some("GitHub CLI operation failed"))?;
    assert!(fs::read_to_string(root.join("body"))?.contains(notice));
    Ok(())
}

#[test]
fn a_passing_gate_outside_the_criterion_list_is_invalid() -> anyhow::Result<()> {
    let f = acceptance_fixture()?;
    let path = f.root.path().join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let mut id = String::from("ac-");
    for byte in Sha256::digest(b"First edit") {
        write!(id, "{byte:02x}")?;
    }
    policy["review"]["criterion_gates"] = json!({(id):["Encryption"]});
    policy["gates"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("missing gates"))?
        .push(
            json!({"name":"Encryption","operation":{"kind":"native","program":"true","args":[]}}),
        );
    fs::write(path, serde_json::to_vec(&policy)?)?;
    f.enqueue(None)?;
    f.cli(&["queue", "work"], Some("valid evidence"))?;
    assert!(f.cli(&["run", "audit", "1"], None)?["review"].is_null());
    Ok(())
}

#[test]
fn lfs_requires_an_exact_operator_opt_in_before_claim() -> anyhow::Result<()> {
    for (allowed, configured) in [("LFS", true), ("lfs", false), ("lfs", true)] {
        let mut f = Fixture::prepare()?;
        let root = f.root.path();
        let source = root.join("source");
        git(&source, &["config", "filter.lfs.clean", "cat"])?;
        git(
            &source,
            &["config", "filter.lfs.smudge", "touch ../lfs-ran && cat"],
        )?;
        fs::write(source.join(".gitattributes"), "*.bin filter=lfs\n")?;
        fs::write(source.join("sample.bin"), "sample")?;
        git(&source, &["add", "."])?;
        git(&source, &["commit", "-qm", "Track a filtered file"])?;
        f.base = git(&source, &["rev-parse", "HEAD"])?;
        if !configured {
            // Git skips clean and smudge when an empty process is present.
            git(&source, &["config", "filter.lfs.process", ""])?;
        }
        f.enqueue(None)?;
        let path = root.join("factory.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config["allowed_git_filters"] = json!([allowed]);
        fs::write(path, serde_json::to_vec(&config)?)?;
        if allowed == "lfs" && configured {
            assert_eq!(
                f.cli(&["queue", "work"], None)?["status"],
                "awaiting_approval"
            );
            assert!(root.join("state/worktrees/lfs-ran").exists());
        } else {
            f.cli(&["queue", "work"], Some("Git LFS"))?;
            assert!(!root.join("tracker/owner").exists());
            assert!(!root.join("state/worktrees/lfs-ran").exists());
        }
    }
    Ok(())
}

#[path = "fixtures/resume.rs"]
mod resume;

#[path = "integration/explanation.rs"]
mod explanation;

#[path = "integration/ci.rs"]
mod ci;

#[path = "integration/presence.rs"]
mod presence;

#[test]
fn unapproved_delivery_is_refused_with_and_without_recheck() -> anyhow::Result<()> {
    for recheck in [false, true] {
        let fixture = Fixture::prepare()?;
        if recheck {
            let path = fixture.root.path().join("policy.json");
            let mut document: Value = serde_json::from_slice(&fs::read(&path)?)?;
            document["integration"]["target_moved"] = json!({});
            fs::write(path, serde_json::to_vec(&document)?)?;
        }
        let fixture = fixture.review(None)?;
        fixture.integrate(Some(if recheck {
            "no current approval for its integration policy. Resolve this and repeat run integrate 1 --policy FILE"
        } else {
            "no current approval for its integration policy"
        }))?;
        let db = rusqlite::Connection::open(fixture.root.path().join("state/factory.sqlite3"))?;
        let outcome: String = db.query_row(
            "SELECT decision || '/' || reason FROM history_entries WHERE action='integrate' ORDER BY seq DESC LIMIT 1",
            [], |row| row.get(0))?;
        assert_eq!(outcome, "refused/approval-required");
        fixture.approve(false, None)?;
        git(
            &fixture.root.path().join("source"),
            &["remote", "set-url", "--push", "origin", "wrong"],
        )?;
        fixture.integrate(Some("does not match the approved push URL"))?;
        let reason: String = db.query_row(
            "SELECT reason FROM history_entries WHERE action='integrate' AND decision='refused' ORDER BY seq DESC LIMIT 1",
            [], |row| row.get(0))?;
        assert_eq!(reason, "remote");
    }
    Ok(())
}

#[path = "fixtures/fallback.rs"]
mod fallback;

#[path = "integration/progress.rs"]
mod progress;

#[path = "integration/review_access.rs"]
mod review_access;

#[path = "integration/hotfix.rs"]
mod hotfix;

#[path = "fixtures/lifted.rs"]
mod lifted;

#[path = "integration/contracts.rs"]
mod contracts;
