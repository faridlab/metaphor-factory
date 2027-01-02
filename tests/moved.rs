#![cfg(unix)]

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "moved/presence.rs"]
mod presence;

#[test]
fn independent_reviews_cover_successive_fast_forwards() -> Result<()> {
    let f = Fixture::pair("alpha", "beta")?;
    let first = f.integrate("1")?;
    assert_eq!(first["outcome"], "unchanged");
    assert_eq!(first["merged"], true);
    assert_eq!(f.tip()?, f.approved[0]);
    assert_eq!(f.count()?, 0);
    f.no_recheck_refs()?;
    f.watch_source()?;
    let second = f.integrate("2")?;
    let warnings = f.cli(&["space", "warnings"])?;
    assert_eq!(warnings.as_array().unwrap().len(), 1);
    assert_eq!(warnings[0]["delivery"], "target");
    assert_eq!(warnings[0]["revision"], f.approved[1]);
    assert_eq!(warnings[0]["files_total"], 1);
    assert_eq!(warnings[0]["files"][0]["path"], "src/beta");
    let tip = f.tip()?;
    assert_eq!(second["outcome"], "kept");
    assert_eq!(second["merged"], true);
    assert_eq!(second["revision"], tip);
    assert_eq!(second["target_revision"], f.approved[0]);
    assert_eq!(f.count()?, 1);
    f.no_recheck_refs()?;
    assert_eq!(
        f.cli(&["run", "audit", "3"])?["run"]["task"]["tracker"],
        "factory-recheck"
    );
    assert_eq!(f.remote(&["rev-parse", "main^"])?, f.approved[0]);
    assert_eq!(f.remote(&["rev-parse", "main^^"])?, f.base);
    for file in ["alpha", "beta"] {
        assert_eq!(f.remote(&["show", &format!("main:src/{file}")])?, "updated");
    }
    let row = &f.history("2")?[0];
    assert_eq!(row["approved_revision"], f.approved[1]);
    assert_eq!(row["approver"], "Reviewer");
    assert_eq!(row["final_revision"], tip);
    assert!(
        row["reason"]
            .as_str()
            .unwrap()
            .contains("1 checks passed again")
    );
    assert_eq!(f.integrate("2")?["revision"], tip);
    assert_eq!(f.count()?, 1);
    f.verify()
}

#[test]
fn conflict_returns_once_even_if_tracker_was_unavailable() -> Result<()> {
    let f = Fixture::pair("left", "right")?;
    f.integrate("1")?;
    f.watch_source()?;
    let stop = f.path("stop");
    fs::write(&stop, "")?;
    f.refused("2", "repeat run integrate")?;
    fs::remove_file(stop)?;
    let error = f.refused("2", "src/lines")?;
    assert_eq!(error, f.refused("2", "src/lines")?);
    assert!(error.contains(&f.approved[0][..12]));
    let comments = fs::read_to_string(f.path("tracker/comments2"))?;
    assert_eq!(
        comments
            .matches("start a new run from the current target")
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(f.path("git.trace"))?
            .matches("git rebase --onto")
            .count(),
        1
    );
    assert_eq!(f.cli(&["space", "warnings"])?, json!([]));
    f.held("conflict", 0)
}

#[test]
fn combined_failure_is_returned() -> Result<()> {
    let f = Fixture::pair("alpha", "gamma")?;
    f.integrate("1")?;
    f.refused("2", "Combined check")?;
    f.held("gates_failed", 1)
}

#[test]
fn changed_context_stops_before_checks() -> Result<()> {
    let f = Fixture::pair("near", "right")?;
    f.integrate("1")?;
    f.refused("2", "src/lines")?;
    f.held("changed", 0)
}

#[test]
fn rewritten_target_finishes_the_earlier_turn() -> Result<()> {
    let f = Fixture::pair("alpha", "beta")?;
    f.refused("2", "run 1 was approved earlier")?;
    let other = f.remote(&["commit-tree", "main^{tree}", "-m", "Another root"])?;
    f.remote(&["update-ref", "refs/heads/main", &other])?;
    f.refused("1", "rewritten")?;
    assert_eq!(f.tip()?, other);
    assert_eq!(f.remote(&["for-each-ref", "refs/heads/factory/"])?, "");
    f.remote(&["update-ref", "refs/heads/main", &f.base])?;
    assert_eq!(f.integrate("2")?["merged"], true);
    f.verify()
}

#[test]
fn named_exception_skips_the_earlier_turn() -> Result<()> {
    let f = Fixture::pair("alpha", "beta")?;
    f.refused("2", "integrate it first")?;
    f.cli(&[
        "run",
        "integrate",
        "2",
        "--policy",
        "policy.json",
        "--out-of-order",
        "--operator",
        "Owner",
    ])?;
    let row = &f.history("2")?[0];
    assert_eq!(row["exception_operator"], "Owner");
    assert_eq!(row["skipped_run"], 1);
    f.verify()
}

#[test]
fn target_race_restarts_from_approval() -> Result<()> {
    let f = Fixture::pair("alpha", "beta")?;
    f.integrate("1")?;
    fs::write(f.path("advance"), "")?;
    f.refused("2", "the target moved again; repeat run integrate")?;
    let tip = f.tip()?;
    assert_eq!(
        f.remote(&["log", "-1", "--format=%s", "main"])?,
        "Concurrent change"
    );
    assert_eq!(
        f.remote(&["for-each-ref", "refs/heads/factory/task-2*"])?,
        ""
    );
    assert_eq!(f.history("2")?[0]["merged"], false);
    assert_eq!(f.integrate("2")?["merged"], true);
    assert_eq!(f.remote(&["rev-parse", "main^"])?, tip);
    let rows = f.history("2")?;
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[1]["approved_revision"], f.approved[1]);
    assert_eq!(f.count()?, 2);
    f.verify()
}

#[test]
fn rewritten_target_after_rejected_push_returns_the_issue() -> Result<()> {
    let f = Fixture::pair("alpha", "beta")?;
    f.integrate("1")?;
    fs::write(f.path("advance"), "")?;
    f.refused("2", "the target moved again; repeat run integrate")?;
    // Reproduce the private ref left by an interruption just after fetch.
    git(
        &f.path("source"),
        &["update-ref", "refs/factory/recheck/run-2", &f.approved[0]],
    )?;
    let other = f.remote(&["commit-tree", "main^{tree}", "-m", "Another root"])?;
    f.remote(&["update-ref", "refs/heads/main", &other])?;
    let before = f.remote(&["for-each-ref"])?;
    f.refused("2", "rewritten")?;
    let rows = f.history("2")?;
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["merged"], false);
    assert_eq!(rows[1]["target_revision"], other);
    assert_eq!(rows[1]["outcome"], "rewritten");
    assert!(rows[1]["returned_at"].is_string());
    assert_eq!(fs::read_to_string(f.path("tracker/status2"))?, "todo");
    assert_eq!(f.remote(&["for-each-ref"])?, before);
    assert_eq!(
        f.remote(&["for-each-ref", "refs/heads/factory/task-2*"])?,
        ""
    );
    assert_eq!(f.count()?, 1);
    f.no_recheck_refs()?;
    f.verify()
}

#[test]
fn concurrent_integration_fails_immediately() -> Result<()> {
    use std::time::{Duration, Instant};
    let f = Fixture::pair("alpha", "beta")?;
    f.integrate("1")?;
    fs::write(f.path("pause"), "")?;
    let mut child = f
        .runner()?
        .args(["run", "integrate", "2", "--policy", "policy.json"])
        .stdout(std::process::Stdio::null())
        .spawn()?;
    let start = Instant::now();
    while f.count()? == 0 {
        ensure!(
            start.elapsed() < Duration::from_secs(90),
            "gate did not start"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let result = f.refused("1", "another integration for this repository is running");
    fs::remove_file(f.path("pause"))?;
    ensure!(child.wait()?.success());
    result?;
    f.verify()
}

#[test]
fn replaces_interrupted_rebase() -> Result<()> {
    let f = Fixture::pair("left", "right")?;
    f.integrate("1")?;
    let stale = f.path("state/rechecks/run-2");
    fs::create_dir_all(stale.parent().unwrap())?;
    git(
        &f.path("source"),
        &[
            "worktree",
            "add",
            "--detach",
            stale.to_str().unwrap(),
            &f.approved[1],
        ],
    )?;
    assert!(git(&stale, &["rebase", "--onto", &f.approved[0], &f.base]).is_err());
    fs::write(stale.join("leftover"), "")?;
    f.refused("2", "src/lines")?;
    assert!(!stale.join("leftover").exists());
    f.held("conflict", 0)
}

#[test]
fn published_branch_and_pull_request_stay_pinned() -> Result<()> {
    for mode in ["push", "pull_request"] {
        let f = Fixture::new(mode, Some(json!({})), &["alpha", "beta"])?;
        f.integrate("1")?;
        f.remote(&["update-ref", "refs/heads/main", &f.approved[0]])?;
        let receipt = f.integrate("2")?;
        assert_eq!(receipt["outcome"], "kept");
        assert_eq!(f.tip()?, f.approved[0]);
        let branch = receipt["branch"].as_str().unwrap();
        let head = f.remote(&["rev-parse", branch])?;
        assert_eq!(receipt["revision"], head);
        if mode == "pull_request" {
            assert_eq!(receipt["pull_request"]["headRefOid"], head);
            let body = fs::read_to_string(f.path("body"))?;
            assert!(body.contains(&head) && body.contains(&f.approved[1]));
            assert!(body.contains("The reviewed patch is unchanged"));
        }
        f.remote(&["update-ref", "refs/heads/main", &head])?;
        let again = f.integrate("2")?;
        assert_eq!(again["target_moved_since"], true);
        assert_eq!(again["revision"], head);
        assert_eq!(f.count()?, 1);
        f.no_recheck_refs()?;
        f.verify()?;
    }
    Ok(())
}

#[test]
fn missing_local_target_and_already_merged() -> Result<()> {
    let f = Fixture::new("local_branch", Some(json!({})), &["alpha"])?;
    f.watch_source()?;
    f.refused("1", "local target branch is missing")?;
    let source = f.path("source");
    git(&source, &["branch", "main", &f.approved[0]])?;
    assert_eq!(f.integrate("1")?["outcome"], "already_merged");
    assert_eq!(f.cli(&["space", "warnings"])?[0]["delivery"], "target");
    assert_eq!(git(&source, &["for-each-ref", "refs/heads/factory/"])?, "");
    assert_eq!(f.count()?, 0);
    assert_eq!(f.tip()?, f.base);
    f.verify()
}

#[test]
fn explained_line_points_back_to_the_review() -> Result<()> {
    let f = Fixture::pair("alpha", "explained")?;
    f.integrate("1")?;
    let receipt = f.integrate("2")?;
    let tip = receipt["revision"].as_str().unwrap();
    git(&f.path("source"), &["checkout", "--detach", tip])?;
    let view = f.cli(&[
        "run", "explain", "--root", "source", "--path", "src/beta", "--line", "1",
    ])?;
    assert_eq!(view["run"], 2);
    assert_eq!(view["review_coverage"], f.history("2")?[0]["reason"]);
    f.verify()
}

#[test]
fn absent_option_preserves_original_receipt_and_git_operations() -> Result<()> {
    let f = Fixture::new("push", None, &["alpha"])?;
    let receipt = f.integrate("1")?;
    let expected = format!(
        "{{\n  \"branch\": \"factory/task-1-{}\",\n  \"revision\": \"{}\",\n  \"pull_request\": null,\n  \"issue\": \"{}\"\n}}",
        f.approved[0],
        f.approved[0],
        "A".repeat(26)
    );
    assert_eq!(
        fs::read_to_string(f.path("state/artifacts/run-1/integration.json"))?,
        expected
    );
    assert_eq!(receipt, serde_json::from_str::<Value>(&expected)?);
    assert!(
        f.cli(&["run", "audit", "1"])?
            .get("integration_rechecks")
            .is_none()
    );
    assert!(
        !f.path("source/.git/metaphor-factory-integration.lock")
            .exists()
    );
    let trace = fs::read_to_string(f.path("git.trace"))?;
    for verb in ["rebase", "fetch", "patch-id"] {
        assert!(!trace.contains(verb));
    }
    f.verify()
}

#[test]
fn invalid_policies_fail_at_decode() -> Result<()> {
    use metaphor_factory::workflow::Policy;
    let mut policy = fixture_policy(
        Path::new("/example.git"),
        "push",
        Some(json!({"merge":true})),
    );
    Policy::decode(&serde_json::to_vec(&policy)?)?;
    for mode in ["pull_request", "local_branch"] {
        policy["integration"]["mode"] = json!(mode);
        assert!(
            Policy::decode(&serde_json::to_vec(&policy)?)
                .err()
                .unwrap()
                .to_string()
                .contains("merge")
        );
    }
    policy["integration"]["mode"] = json!("push");
    policy["gates"][0]["operation"] = json!({"kind":"ci","provider":"github","repository":"example/fixture",
        "workflow":".github/workflows/build.yml","job":"Linux","required_conclusion":"success","workflow_sha256":"a".repeat(64)});
    assert!(
        Policy::decode(&serde_json::to_vec(&policy)?)
            .err()
            .unwrap()
            .to_string()
            .contains("CI")
    );
    Ok(())
}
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

fn git(cwd: &Path, args: &[&str]) -> anyhow::Result<String> {
    let result = Command::new("git")
        .current_dir(cwd)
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

const DIT: &str = r"#!/usr/bin/env python3
import json,os,pathlib,sys
root = pathlib.Path(os.environ['FIXTURE'])
args = sys.argv[1:]
if args[:2] == ['-W','fixture']:
    os.chdir(root/'tracker')
    args = args[2:]
if args == ['workspace','current']:
    print('fixture '+str(root/'tracker'))
    sys.exit()
actor = args.pop(0)[5:] if args[0].startswith('--me=') else 'fixture'
ids = ['A'*26,'B'*26]
def state(n):
    return pathlib.Path('status'+str(n))
if args[0]=='ready':
    items=[dict(number=n,pickable=True,status=state(n).read_text(),locator=dict(id=i)) for n,i in enumerate(ids,1)]
    print(json.dumps(dict(schema='dit.ready',version=1,actor=actor,index=dict(state='current'),ready=dict(items=items))))
    sys.exit()
n = 2 if '#2' in args or ids[1] in args else 1
issue = ids[n-1]
comments = pathlib.Path('comments'+str(n))
if args[0]=='claim':
    pathlib.Path('owner').write_text(actor)
elif args[:2]==['ai','page']:
    page=dict(id=issue,number=n,status=state(n).read_text())
    if page['status']=='in_progress':
        page['claim']=dict(state='live',by=pathlib.Path('owner').read_text())
    print(json.dumps(dict(schema='dit.issue-context',version=1,issue=page,sections={})))
elif args[:2]==['issue','show']:
    print(comments.read_text() if comments.exists() else '')
elif args[:3]==['issue','comment',issue]:
    if (root/'stop').exists(): sys.exit(1)
    with comments.open('a') as output: print(args[-1],file=output)
elif args[:3]==['issue','set',issue]:
    state(n).write_text(args[3].split('=')[1])
else: raise AssertionError(args)
";

const GH: &str = r"#!/usr/bin/env python3
import json,os,pathlib,sys,subprocess,shutil
root=pathlib.Path(os.environ['FIXTURE'])
args=sys.argv
head=args[args.index('--head')+1]
record=root/head.split('/')[-1]
if args[2]=='list':
    print(record.read_text() if record.exists() else '[]')
else:
    assert args[2]=='create' and not record.exists()
    oid=subprocess.check_output(['git','-C',root/'remote.git','rev-parse',head],text=True).strip()
    shutil.copyfile(args[args.index('--body-file')+1],root/'body')
    record.write_text(json.dumps([dict(number=1,url='https://github.com/example/fixture/pull/1',
        state='OPEN',headRefOid=oid,headRefName=head,baseRefName='main',isCrossRepository=False)]))
";

const CODEX: &str = r#"#!/bin/sh
case "$1" in
    --version) echo "codex-cli 0.0.1"; exit 0;;
    login) exit 0;;
esac
echo '{"type":"thread.started","thread_id":"fixture"}'
case "$(cat)" in
    *edit-alpha*) echo updated > src/alpha;;
    *edit-explained*) echo updated > src/beta;;
    *edit-beta*) echo updated > src/beta;;
    *edit-gamma*) echo updated > src/gamma;;
    *edit-left*) printf 'a\nleft\nc\nd\ne\n' > src/lines;;
    *edit-right*) printf 'a\nright\nc\nd\ne\n' > src/lines;;
    *edit-near*) printf 'a\nb\nc\nnear\ne\n' > src/lines;;
    *) exit 1;;
esac
python3 - <<'PY'
import json,subprocess
paths=subprocess.check_output(['git','ls-files','-mo','--exclude-standard'],text=True).splitlines()
report=dict(changed_files=paths,gates_run=[],explanation=dict(what_changed='Updated the example',
    why='Keep the example current.',rejected_options=['Leaving it stale'],how_it_can_fail='It can become stale',
    start_reading=paths))
print(json.dumps(dict(type='item.completed',item=dict(type='agent_message',text=json.dumps(report)))))
PY
echo '{"type":"turn.completed"}'
"#;

const CHECK: &str = r#"#!/bin/sh
set -eu
root=$(dirname "$0")
echo check >> "$root/checks"
while test -f "$root/pause"; do sleep 0.05; done
if test -f src/alpha && test -f src/gamma; then
    exit 1
fi
if test -f "$root/advance"; then
    rm "$root/advance"
    cd "$root/remote.git"
    git update-ref refs/heads/main "$(git commit-tree main^{tree} -p main -m 'Concurrent change')"
fi
"#;

fn fixture_policy(remote: &Path, mode: &str, option: Option<Value>) -> Value {
    let mut policy = json!({
        "version":1,"write_paths":["src/"],"timeout_seconds":120,"attempts":1,
        "gates":[{"name":"Combined check","operation":{"kind":"native","program":"fixture-check","args":[]}}],
        "integration":{"mode":mode,"target":"main","branch_prefix":"factory/task-",
            "remote":"origin","approved_push_url":remote,"repository":"example/fixture"}
    });
    if let Some(option) = option {
        policy["integration"]["target_moved"] = option;
    }
    policy
}

struct Fixture {
    root: tempfile::TempDir,
    base: String,
    approved: Vec<String>,
}

impl Fixture {
    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
    fn pair(one: &str, two: &str) -> Result<Self> {
        Self::new("push", Some(json!({"merge":true})), &[one, two])
    }
    fn new(mode: &str, option: Option<Value>, edits: &[&str]) -> Result<Self> {
        let mut fixture = Self::prepare(mode, option, edits)?;
        fixture.review(edits)?;
        Ok(fixture)
    }

    fn prepare(mode: &str, option: Option<Value>, edits: &[&str]) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let path = root.path();
        let source = path.join("source");
        let remote = path.join("remote.git");
        let tracker = path.join("tracker");
        fs::create_dir_all(source.join("src"))?;
        fs::create_dir_all(tracker.join(".dit"))?;
        fs::create_dir(&remote)?;
        fs::write(tracker.join(".dit/config.yaml"), "fixture")?;
        fs::write(tracker.join("status1"), "todo")?;
        fs::write(tracker.join("status2"), "todo")?;
        fs::write(source.join("src/lines"), "a\nb\nc\nd\ne\n")?;
        git(&remote, &["init", "--bare", "-q"])?;
        for repo in [&source, &tracker, &remote] {
            if repo != &remote {
                git(repo, &["init", "-q", "-b", "base"])?;
            }
            git(repo, &["config", "user.name", "Fixture"])?;
            git(repo, &["config", "user.email", "fixture@example.invalid"])?;
            if repo != &remote {
                git(repo, &["add", "."])?;
                git(repo, &["commit", "-qm", "Base"])?;
            }
        }
        git(
            &source,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        )?;
        git(&source, &["push", "origin", "HEAD:refs/heads/main"])?;
        let base = git(&source, &["rev-parse", "HEAD"])?;
        for (name, script) in [
            ("dit", DIT),
            ("codex", CODEX),
            ("claude", CLAUDE),
            ("gh", GH),
            ("fixture-check", CHECK),
        ] {
            install(path, name, script)?;
        }
        fs::write(
            path.join("factory.json"),
            serde_json::to_vec(&json!({"version":1,"state_dir":"state",
            "workspaces":{"sample":{"root":"source","source":"git","environments":{"local":{}}}}}))?,
        )?;
        let mut policy = fixture_policy(&remote, mode, option);
        if edits.contains(&"explained") {
            policy["explanation"] = json!({});
        }
        fs::write(path.join("policy.json"), serde_json::to_vec(&policy)?)?;
        Ok(Self {
            root,
            base,
            approved: Vec::new(),
        })
    }

    fn review(&mut self, edits: &[&str]) -> Result<()> {
        for (index, edit) in edits.iter().enumerate() {
            let id = (index + 1).to_string();
            let file = format!("task-{id}.md");
            fs::write(self.path(&file), format!("Implement edit-{edit}."))?;
            self.cli(&["run", "register", "--tracker", "fixture", "--issue", &id])?;
            self.cli(&[
                "queue",
                "enqueue",
                &id,
                "--workspace",
                "sample",
                "--project",
                ".",
                "--environment",
                "local",
                "--base",
                &self.base,
                "--task",
                &file,
                "--policy",
                "policy.json",
            ])?;
            let result = self.cli(&["queue", "work"])?;
            assert_eq!(result["status"], "awaiting_approval", "{result}");
            let sha = result["tested_revision"].as_str().unwrap();
            self.cli(&[
                "run",
                "approve",
                &id,
                "--revision",
                sha,
                "--operator",
                "Reviewer",
            ])?;
            self.approved.push(sha.to_owned());
        }
        fs::write(self.path("checks"), "")?;
        fs::write(self.path("git.trace"), "")?;
        Ok(())
    }
    fn runner(&self) -> anyhow::Result<Command> {
        let root = self.root.path();
        let paths = std::env::join_paths(std::iter::once(root.to_owned()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))?;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"));
        cmd.current_dir(root)
            .env("PATH", paths)
            .env("FIXTURE", root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_TRACE", root.join("git.trace"));
        Ok(cmd)
    }

    fn cli(&self, args: &[&str]) -> Result<Value> {
        let out = self.runner()?.args(args).output()?;
        ensure!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    }
    fn integrate(&self, id: &str) -> Result<Value> {
        self.cli(&["run", "integrate", id, "--policy", "policy.json"])
    }
    fn refused(&self, id: &str, reason: &str) -> Result<String> {
        let out = self
            .runner()?
            .args(["run", "integrate", id, "--policy", "policy.json"])
            .output()?;
        let message = String::from_utf8(out.stderr)?;
        ensure!(
            !out.status.success() && message.contains(reason),
            "{message}"
        );
        Ok(message)
    }
    fn remote(&self, args: &[&str]) -> Result<String> {
        git(&self.path("remote.git"), args)
    }
    fn tip(&self) -> Result<String> {
        self.remote(&["rev-parse", "main"])
    }
    fn history(&self, id: &str) -> Result<Value> {
        Ok(self.cli(&["run", "audit", id])?["integration_rechecks"].take())
    }
    fn count(&self) -> Result<usize> {
        Ok(fs::read_to_string(self.path("checks"))?.lines().count())
    }
    fn no_recheck_refs(&self) -> Result<()> {
        assert_eq!(
            git(
                &self.path("source"),
                &["for-each-ref", "refs/factory/recheck/"]
            )?,
            ""
        );
        Ok(())
    }
    fn held(&self, outcome: &str, count: usize) -> Result<()> {
        self.no_recheck_refs()?;
        let rows = self.history("2")?;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["outcome"], outcome);
        assert_eq!(rows[0]["merged"], false);
        assert!(rows[0]["final_revision"].is_null());
        assert_eq!(fs::read_to_string(self.path("tracker/status2"))?, "todo");
        assert_eq!(self.count()?, count);
        assert_eq!(self.tip()?, self.approved[0]);
        assert_eq!(
            self.remote(&["for-each-ref", "refs/heads/factory/task-2*"])?,
            ""
        );
        self.verify()
    }
    fn verify(&self) -> Result<()> {
        let trace = fs::read_to_string(self.path("git.trace"))?;
        for forbidden in ["--force", "--force-with-lease", "+refs"] {
            assert!(!trace.contains(forbidden), "{trace}");
        }
        for (index, sha) in self.approved.iter().enumerate() {
            let path = self.path(&format!("state/worktrees/run-{}", index + 1));
            assert_eq!(&git(&path, &["rev-parse", "HEAD"])?, sha);
        }
        Ok(())
    }
}

#[path = "moved/shared.rs"]
mod shared;

impl Fixture {
    fn watch_source(&self) -> Result<()> {
        git(self.root.path(), &["clone", "-q", "source", "reader"])?;
        self.cli(&["workspace", "add", "studio", "--own"])?;
        for name in ["source", "reader"] {
            self.cli(&[
                "space",
                "add",
                name,
                "--workspace",
                "studio",
                "--no-tracker",
            ])?;
        }
        self.cli(&[
            "space",
            "connect",
            "studio/reader",
            "studio/source",
            "--reason",
            "reads source",
            "--contract",
            "src",
        ])?;
        Ok(())
    }
}
