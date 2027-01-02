use super::*;
use rusqlite::Connection;

const APPROVE: &str = r"
import os, pty, select, subprocess, sys
for key in ('CODEX_THREAD_ID','CODEX_SANDBOX','CLAUDECODE','CLAUDE_CODE_ENTRYPOINT','CI'):
    os.environ.pop(key,None)
binary, run, revision = sys.argv[1:]
master, slave = pty.openpty()
os.write(master, (revision+'\n').encode())
result = subprocess.run([binary,'run','approve',run,'--revision',revision,'--operator','Reviewer'],
    stdin=slave,stderr=slave,timeout=30)
messages = b''
while select.select([master],[],[],0)[0]:
    messages += os.read(master,8192)
assert result.returncode == 0 and messages.count(b'Type the tested revision') == 1, messages
";

const REMOVE_PROOF: &str = r"
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    assert db.execute('DELETE FROM approval_proofs WHERE run_id=2').rowcount == 1
";

impl Fixture {
    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.path("state/factory.sqlite3"))?)
    }

    fn require_terminal(&self) -> Result<()> {
        let path = self.path("factory.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config["approval"] = json!({"presence":"terminal","enrolment":"keys"});
        fs::write(path, serde_json::to_vec(&config)?)?;
        Ok(())
    }

    fn confirm(&self, index: usize) -> Result<()> {
        self.require_terminal()?;
        let id = (index + 1).to_string();
        let runner = self.runner()?;
        let mut command = Command::new("python3");
        for (name, value) in runner.get_envs() {
            command.env(name, value.unwrap());
        }
        let output = command
            .current_dir(self.root.path())
            .args(["-c", APPROVE])
            .arg(runner.get_program())
            .args([&id, &self.approved[index]])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let audit = self.cli(&["run", "audit", &id])?;
        assert_eq!(audit["approvals"][0]["method"], "terminal");
        assert_eq!(audit["approvals"][0]["verified"], true);
        Ok(())
    }

    fn moved(mode: &str) -> Result<Self> {
        let f = Self::new(
            mode,
            Some(json!({"merge":mode=="push"})),
            &["alpha", "beta"],
        )?;
        f.integrate("1")?;
        if mode == "pull_request" {
            f.remote(&["update-ref", "refs/heads/main", &f.approved[0]])?;
        }
        f.confirm(1)?;
        Ok(f)
    }

    fn tracker_state(&self) -> Result<(String, String)> {
        Ok((
            fs::read_to_string(self.path("tracker/comments2"))?,
            fs::read_to_string(self.path("tracker/status2"))?,
        ))
    }

    fn remove_proof(&self, run: i64) -> Result<()> {
        assert_eq!(
            self.db()?
                .execute("DELETE FROM approval_proofs WHERE run_id=?1", [run])?,
            1
        );
        Ok(())
    }
}

#[test]
fn kept_delivery_and_published_pr_retries_use_the_approved_revision() -> Result<()> {
    for mode in ["push", "pull_request"] {
        let f = Fixture::moved(mode)?;
        if mode == "pull_request" {
            // Simulate the recorded profiles of a same-adapter review.
            f.db()?.execute_batch(
                "UPDATE attempt_profiles SET adapter='codex'
                WHERE attempt_id IN (SELECT id FROM attempts WHERE run_id=2);
                UPDATE attempt_models SET provider='writer', requested_model='alpha'
                WHERE attempt_id IN (SELECT id FROM attempts WHERE run_id=2 AND role='implement');
                UPDATE attempt_models SET provider='reader', requested_model='beta'
                WHERE attempt_id IN (SELECT id FROM attempts WHERE run_id=2 AND role='review');",
            )?;
            f.refused("2", "approval providers changed")?;
            f.confirm(1)?;
        }
        let result = f.integrate("2")?;
        let head = result["revision"].as_str().unwrap();
        assert_eq!(result["outcome"], "kept");
        assert_eq!(result["approved_revision"], f.approved[1]);
        assert_ne!(head, f.approved[1]);
        assert_eq!(
            f.remote(&["rev-parse", result["branch"].as_str().unwrap()])?,
            head
        );
        let (comments, status) = f.tracker_state()?;
        assert!(comments.contains("Approval method terminal"));
        assert_eq!(status, "review");
        if mode == "push" {
            assert_eq!(f.tip()?, head);
            assert_eq!(result["merged"], true);
        } else {
            assert!(comments.contains(&format!("for revision {head} is open.")));
            let audit = f.cli(&["run", "audit", "2"])?;
            let notice = audit["review"]["same_adapter_review"].as_str().unwrap();
            assert!(fs::read_to_string(f.path("body"))?.contains(notice));
            assert_eq!(audit["approvals"][0]["verified"], true);
        }
        assert_eq!(f.integrate("2")?["revision"], head);
        let refs = f.remote(&["for-each-ref"])?;
        f.remove_proof(2)?;
        f.refused("2", "unsigned")?;
        assert_eq!(f.remote(&["for-each-ref"])?, refs);
        assert_eq!(f.tracker_state()?, (comments, status));
        assert_eq!(f.count()?, 1);
        f.verify()?;
    }
    Ok(())
}

#[test]
fn unsigned_approval_cannot_start_comparison() -> Result<()> {
    let f = Fixture::pair("alpha", "beta")?;
    // Move the target without recording a recheck for either run.
    git(
        &f.path("source"),
        &[
            "push",
            "origin",
            &format!("{}:refs/heads/main", f.approved[1]),
        ],
    )?;
    let before = f.remote(&["for-each-ref"])?;
    let comments = fs::read(f.path("tracker/comments1"))?;
    f.require_terminal()?;
    f.refused("1", "unsigned")?;
    assert_eq!(
        f.db()?
            .query_row("SELECT count(*) FROM integration_rechecks", [], |r| r
                .get::<_, u32>(0))?,
        0
    );
    assert_eq!(f.remote(&["for-each-ref"])?, before);
    assert_eq!(fs::read(f.path("tracker/comments1"))?, comments);
    assert_eq!(fs::read_to_string(f.path("tracker/status1"))?, "review");
    assert_eq!(f.count()?, 0);
    assert!(!fs::read_to_string(f.path("git.trace"))?.contains("git fetch"));
    f.verify()
}

#[test]
fn loss_during_gate_blocks_target_and_task_pushes() -> Result<()> {
    for mode in ["push", "pull_request"] {
        let f = Fixture::moved(mode)?;
        let refs = f.remote(&["for-each-ref"])?;
        let tracker = f.tracker_state()?;
        install(
            f.root.path(),
            "fixture-check",
            &format!(
                "{CHECK}\npython3 - \"$root/state/factory.sqlite3\" <<'PY'\n{REMOVE_PROOF}\nPY\n"
            ),
        )?;
        f.refused("2", "unsigned")?;
        let row = &f.history("2")?[0];
        assert_eq!(row["outcome"], "kept");
        assert_eq!(row["merged"], false);
        assert_eq!(f.count()?, 1);
        assert_eq!(f.remote(&["for-each-ref"])?, refs);
        assert_eq!(
            git(
                &f.path("source"),
                &["for-each-ref", "refs/heads/factory/task-2*"]
            )?,
            ""
        );
        assert_eq!(f.tracker_state()?, tracker);
        assert!(!f.path("state/artifacts/run-2/integration.json").exists());
        f.verify()?;
    }
    Ok(())
}

#[test]
fn loss_during_destination_or_branch_lookup_blocks_push() -> Result<()> {
    for mode in ["push", "pull_request"] {
        let f = Fixture::moved(mode)?;
        let before = f.remote(&["for-each-ref"])?;
        let pattern = if mode == "push" {
            r#"*" remote get-url "*"#
        } else {
            r#"*" ls-remote "*"refs/heads/factory/task-2-"*"#
        };
        install(
            f.root.path(),
            "git",
            &format!(
                r#"#!/bin/sh
set -eu
root=$(dirname "$0")
PATH=${{PATH#*:}}
if test -s "$root/checks" && ! test -e "$root/removed"; then
case " $* " in
    {pattern})
        touch "$root/removed"
        python3 - "$root/state/factory.sqlite3" <<'PY'
{REMOVE_PROOF}
PY
        ;;
esac
fi
exec git "$@"
"#
            ),
        )?;
        f.refused("2", "unsigned")?;
        assert_eq!(f.remote(&["for-each-ref"])?, before);
        assert_eq!(f.history("2")?[0]["outcome"], "kept");
    }
    Ok(())
}

#[test]
fn conflict_returns_even_when_a_pending_return_loses_its_proof() -> Result<()> {
    for pending in [false, true] {
        let f = Fixture::pair("left", "right")?;
        f.integrate("1")?;
        f.confirm(1)?;
        if pending {
            fs::write(f.path("stop"), "")?;
            f.refused("2", "Return pending")?;
            assert!(f.history("2")?[0]["returned_at"].is_null());
            fs::remove_file(f.path("stop"))?;
            f.remove_proof(2)?;
        }
        f.refused("2", "Rebase conflict")?;
        assert!(f.history("2")?[0]["returned_at"].is_string());
        assert_eq!(f.tracker_state()?.0.matches("Rebase conflict").count(), 1);
        f.held("conflict", 0)?;
    }
    Ok(())
}

#[test]
fn already_merged_still_requires_proof_even_with_a_saved_receipt() -> Result<()> {
    let f = Fixture::new("local_branch", Some(json!({})), &["alpha"])?;
    let source = f.path("source");
    let approved = &f.approved[0];
    let tip = git(
        &source,
        &[
            "commit-tree",
            &format!("{approved}^{{tree}}"),
            "-p",
            approved,
            "-m",
            "Later change",
        ],
    )?;
    git(&source, &["branch", "main", &tip])?;
    f.confirm(0)?;
    let receipt = f.integrate("1")?;
    assert_eq!(receipt["outcome"], "already_merged");
    assert_eq!(receipt["approved_revision"], approved.as_str());
    assert_eq!(receipt["revision"], tip);
    f.remove_proof(1)?;
    f.refused("1", "unsigned")?;
    assert_eq!(f.history("1")?.as_array().unwrap().len(), 1);
    f.verify()
}

#[test]
fn fresh_confirmation_moves_the_turn_until_a_recheck_exists() -> Result<()> {
    let f = Fixture::pair("alpha", "beta")?;
    f.confirm(1)?;
    // Keep the two timestamps distinct even on a fast machine.
    f.db()?.execute_batch(
        "UPDATE approvals SET recorded_at='2020-01-01' WHERE run_id=1;
        UPDATE approvals SET recorded_at='2020-01-02' WHERE run_id=2;",
    )?;
    f.confirm(0)?;
    f.refused("1", "run 2 was approved earlier")?;
    f.integrate("2")?;
    f.confirm(1)?;
    assert_eq!(f.integrate("1")?["outcome"], "kept");
    assert_eq!(f.integrate("2")?["revision"], f.approved[1]);
    f.verify()
}

// Shared DIT publishes the private checkout by fast-forward. Make the fixture
// persist its writes in Git, and allow a proof to disappear during a comment.
const SHARED_WRITES: &str = r"
if args[0]=='claim' or args[:2] in (['issue','comment'],['issue','set']):
    import subprocess, sqlite3
    subprocess.run(['git','add','.'], check=True)
    if subprocess.run(['git','diff','--quiet','--cached']).returncode:
        subprocess.run(['git','-c','user.name=Fixture','-c','user.email=fixture@example.invalid',
            'commit','-qm','Tracker update'],check=True)
    if (root/'withdraw').exists() and args[:2]==['issue','comment']:
        with sqlite3.connect(root/'state/factory.sqlite3') as db:
            assert db.execute('DELETE FROM approval_proofs WHERE run_id=2').rowcount == 1
";

#[test]
fn shared_tracker_rechecks_before_push_and_completes_the_rebased_pr() -> Result<()> {
    let edits = ["alpha", "beta"];
    let mut f = Fixture::prepare("pull_request", Some(json!({})), &edits)?;
    let remote = f.path("tracker.git");
    git(
        f.root.path(),
        &["clone", "--bare", "tracker", "tracker.git"],
    )?;
    install(f.root.path(), "dit", &format!("{DIT}{SHARED_WRITES}"))?;
    let path = f.path("factory.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["shared_dit"] = json!({"remote":remote,"branch":"base"});
    fs::write(path, serde_json::to_vec(&config)?)?;
    let path = f.path("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["integration"]["complete_on_merge"] = json!(true);
    fs::write(path, serde_json::to_vec(&policy)?)?;
    f.review(&edits)?;
    f.integrate("1")?;
    f.remote(&["update-ref", "refs/heads/main", &f.approved[0]])?;
    f.confirm(1)?;
    let before = git(&remote, &["rev-parse", "base"])?;
    fs::write(f.path("withdraw"), "")?;
    f.refused("2", "unsigned")?;
    assert_eq!(git(&remote, &["rev-parse", "base"])?, before);
    fs::remove_file(f.path("withdraw"))?;
    f.confirm(1)?;
    let receipt = f.integrate("2")?;
    let head = receipt["revision"].as_str().unwrap();
    assert_ne!(head, f.approved[1]);
    let comment = format!("for revision {head} is open.");
    assert!(git(&remote, &["show", "base:comments2"])?.contains(&comment));
    let record = f.path(
        receipt["branch"]
            .as_str()
            .unwrap()
            .strip_prefix("factory/")
            .unwrap(),
    );
    let mut pr: Value = serde_json::from_slice(&fs::read(&record)?)?;
    pr[0]["state"] = json!("MERGED");
    fs::write(record, serde_json::to_vec(&pr)?)?;
    f.integrate("2")?;
    assert_eq!(git(&remote, &["show", "base:status2"])?, "done");
    assert_eq!(f.count()?, 1);
    Ok(())
}
