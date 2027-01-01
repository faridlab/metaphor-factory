#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, ensure};
use metaphor_factory::{run::TaskRef, store::Store, worktree::Worktree};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

struct Fixture {
    root: tempfile::TempDir,
    state: PathBuf,
    source: PathBuf,
    checkout: PathBuf,
    artifacts: PathBuf,
    revision: String,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let path = root.path().canonicalize()?;
        let source = path.join("source");
        let state = path.join("state");
        let artifacts = state.join("artifacts/run-1");
        fs::create_dir(&source)?;
        fs::create_dir_all(&artifacts)?;
        fs::write(
            path.join("factory.json"),
            r#"{"version":1,"state_dir":"state","retention_days":0}"#,
        )?;
        git(&source, &["init", "-qb", "main"])?;
        fs::write(source.join("answer.txt"), "base\n")?;
        fs::write(source.join(".gitignore"), "/target/\n")?;
        git(&source, &["add", "."])?;
        git(&source, &["commit", "-qm", "Create fixture"])?;
        let store = Store::open_for_write(&state.join("factory.sqlite3"))?;
        let registered = store.register(TaskRef::new(String::from("fixture"), 1.try_into()?)?)?;
        let _lease = store.lock_workflow(registered.id)?;
        let worktree = Worktree::allocate(&source, &state.join("worktrees"), registered.id)?;
        let checkout = worktree.path().to_path_buf();
        fs::write(checkout.join("answer.txt"), "tested\n")?;
        git(&checkout, &["commit", "-qam", "Tested change"])?;
        let revision = git(&checkout, &["rev-parse", "HEAD"])?;

        let fixture = Self {
            root,
            state,
            source,
            checkout,
            artifacts,
            revision,
        };
        let db = fixture.db()?;
        db.execute_batch(
            "INSERT INTO attempts (id, run_id, status, role, started_at, finished_at)
            VALUES (1, 1, 'completed', 'review', '2020-01-01', '2020-01-01');
            INSERT INTO run_coordination (run_id, issue_id) VALUES (1, 'fixture-issue');",
        )?;
        db.execute("INSERT INTO reviews (run_id, attempt_id, revision, environment, policy, worktree, findings)
            VALUES (1, 1, ?1, 'fixture', 'fixture-policy', ?2, 0)",
            params![fixture.revision, fixture.checkout.to_str()])?;
        fs::write(fixture.artifacts.join("handoff.json"), "handoff\n")?;
        fs::write(fixture.artifacts.join("review-details.json"), "review\n")?;
        fs::write(
            fixture.artifacts.join("gate-0-fixture.log"),
            "old gate log\n",
        )?;
        fs::write(
            fixture.artifacts.join("gate-0-unrecorded.log"),
            "unrecorded\n",
        )?;
        fs::write(
            fixture.artifacts.join("gate-0.json"),
            serde_json::to_vec(&json!({
                "revision": fixture.revision, "output_artifact": "gate-0-fixture.log"
            }))?,
        )?;
        Ok(fixture)
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.state.join("factory.sqlite3"))?)
    }

    fn approved(&self) -> Result<()> {
        self.db()?.execute(
            "INSERT INTO approvals VALUES (1, 1, ?1, 'fixture-policy', 'owner', '2020-01-01')",
            [&self.revision],
        )?;
        Ok(())
    }

    fn integrated(&self) -> Result<()> {
        let branch = format!("factory/fixture-1-{}", self.revision);
        git(&self.source, &["branch", &branch, &self.revision])?;
        fs::write(
            self.artifacts.join("integration.json"),
            serde_json::to_vec(&json!({
                "revision": self.revision, "issue": "fixture-issue", "branch": branch, "pull_request": null
            }))?,
        )?;
        Ok(())
    }

    fn cli(&self, args: &[&str]) -> Result<Value> {
        let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(self.root.path())
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn worktree_entry<'a>(&self, result: &'a Value) -> Result<&'a Value> {
        result["paths"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["path"].as_str() == self.checkout.to_str())
            })
            .ok_or_else(|| anyhow::anyhow!("missing worktree in {result}"))
    }

    fn assert_kept(&self, reason: &str) -> Result<()> {
        let result = self.cli(&["clean", "--apply"])?;
        let entry = self.worktree_entry(&result)?;
        assert_eq!(entry["action"], "keep", "{result}");
        assert!(
            entry["reason"]
                .as_str()
                .is_some_and(|text| text.contains(reason)),
            "{result}"
        );
        assert!(self.checkout.is_dir());
        Ok(())
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from(String::from_utf8(output.stdout)?.trim_end()))
}

#[test]
fn approved_integrated_run_previews_then_cleans_and_preserves_audit() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.approved()?;
    fixture.integrated()?;
    let extra = fixture.state.join("worktrees/run-99");
    git(
        &fixture.source,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            extra
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("fixture path"))?,
        ],
    )?;
    let before = fixture.cli(&["run", "audit", "1"])?;
    let list = git(&fixture.source, &["worktree", "list", "--porcelain"])?;
    let db_path = fixture.state.join("factory.sqlite3");
    let db_before = fs::read(&db_path)?;
    let preview = fixture.cli(&["clean"])?;
    assert_eq!(fixture.worktree_entry(&preview)?["action"], "remove");
    assert!(preview["bytes"].as_u64().is_some_and(|bytes| bytes > 0));
    assert!(fixture.checkout.is_dir());
    assert!(fixture.artifacts.join("gate-0-fixture.log").is_file());
    assert_eq!(fs::read(&db_path)?, db_before);
    assert_eq!(
        git(&fixture.source, &["worktree", "list", "--porcelain"])?,
        list
    );
    let applied = fixture.cli(&["clean", "--apply"])?;
    assert_eq!(fixture.worktree_entry(&applied)?["action"], "removed");
    assert!(!fixture.checkout.exists());
    assert!(extra.is_dir());
    assert!(!fixture.artifacts.join("gate-0-fixture.log").exists());
    for retained in [
        "gate-0.json",
        "gate-0-unrecorded.log",
        "integration.json",
        "handoff.json",
        "review-details.json",
    ] {
        assert!(fixture.artifacts.join(retained).is_file(), "{retained}");
    }
    assert_eq!(fixture.cli(&["run", "audit", "1"])?, before);
    assert_eq!(fixture.cli(&["clean", "--apply"])?["bytes"], 0);
    Ok(())
}

#[test]
fn dirty_and_ignored_uncommitted_files_keep_the_worktree() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.approved()?;
    fixture.integrated()?;
    let new = fixture.checkout.join("notes.txt");
    fs::write(&new, "untracked work")?;
    fixture.assert_kept("uncommitted")?;
    fs::remove_file(new)?;
    fs::create_dir(fixture.checkout.join("target"))?;
    fs::write(fixture.checkout.join("target/notes.txt"), "ignored work")?;
    fixture.assert_kept("uncommitted")
}

#[test]
fn a_workflow_lease_keeps_the_worktree_and_artifacts() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.approved()?;
    fixture.integrated()?;
    let store = Store::open_for_read(&fixture.state.join("factory.sqlite3"))?;
    let _lease = store.lock_workflow("1".parse()?)?;
    fixture.assert_kept("lease")?;
    assert!(fixture.artifacts.join("gate-0-fixture.log").is_file());
    Ok(())
}

#[test]
fn cancelled_run_is_kept_until_a_branch_contains_its_revision() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture
        .db()?
        .execute("UPDATE runs SET status = 'cancelled'", [])?;
    fixture.assert_kept("no branch contains")?;
    git(&fixture.source, &["branch", "saved", &fixture.revision])?;
    let result = fixture.cli(&["clean", "--apply"])?;
    assert_eq!(fixture.worktree_entry(&result)?["action"], "removed");
    Ok(())
}

#[test]
fn superseded_run_on_a_branch_can_be_cleaned() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.db()?.execute_batch(
        "UPDATE runs SET status = 'changes_required' WHERE id = 1;
        INSERT INTO runs (id, tracker, issue, status) VALUES (2, 'fixture', 1, 'registered');
        INSERT INTO run_coordination (run_id, predecessor) VALUES (2, 1);",
    )?;
    git(&fixture.source, &["branch", "saved", &fixture.revision])?;
    let result = fixture.cli(&["clean", "--apply"])?;
    assert_eq!(fixture.worktree_entry(&result)?["action"], "removed");
    assert_eq!(fixture.cli(&["run", "audit", "2"])?["predecessor_run"], 1);
    Ok(())
}

#[test]
fn cleanup_rejects_symbolic_links_and_a_young_run() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.approved()?;
    fixture.integrated()?;
    let config = fixture.root.path().join("factory.json");
    fs::write(
        &config,
        r#"{"version":1,"state_dir":"state","retention_days":30}"#,
    )?;
    fixture.assert_kept("retention")?;
    fs::write(
        &config,
        r#"{"version":1,"state_dir":"state","retention_days":0}"#,
    )?;

    let outside = fixture.root.path().join("outside");
    fs::rename(&fixture.artifacts, &outside)?;
    symlink(&outside, &fixture.artifacts)?;
    fixture.assert_kept("symlink")?;
    assert!(outside.join("gate-0-fixture.log").is_file());
    Ok(())
}

#[test]
fn run_number_alone_does_not_authorize_removal() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture
        .db()?
        .execute_batch("DELETE FROM reviews; UPDATE runs SET status = 'cancelled';")?;
    git(&fixture.source, &["branch", "saved", &fixture.revision])?;
    fixture.assert_kept("no matching Factory worktree record")
}

#[test]
fn a_named_log_symlink_is_held_without_touching_its_target() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.approved()?;
    fixture.integrated()?;
    let log = fixture.artifacts.join("gate-0-fixture.log");
    let outside = fixture.root.path().join("outside.log");
    fs::rename(&log, &outside)?;
    symlink(&outside, &log)?;
    let result = fixture.cli(&["clean", "--apply"])?;
    assert_eq!(fixture.worktree_entry(&result)?["action"], "removed");
    let entry = result["paths"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["path"].as_str() == log.to_str())
        })
        .ok_or_else(|| anyhow::anyhow!("missing log in {result}"))?;
    assert_eq!(entry["action"], "keep");
    assert_eq!(fs::read_link(log)?, outside);
    assert_eq!(fs::read_to_string(outside)?, "old gate log\n");
    Ok(())
}

#[test]
fn older_history_remains_readable_before_and_after_upgrade() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.approved()?;
    fixture.integrated()?;
    let db = fixture.db()?;
    let current = db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?;
    // The retention migration adds only these objects to the previous schema.
    db.execute_batch(
        "DROP TRIGGER run_retention_status;
        DROP TRIGGER run_retention_replacement;
        DROP TABLE run_retention;
        PRAGMA user_version = 10;",
    )?;
    let before = fixture.cli(&["run", "audit", "1"])?;
    let preview = fixture.cli(&["clean"])?;
    assert_eq!(fixture.worktree_entry(&preview)?["action"], "remove");
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
        10
    );
    Store::open_for_write(&fixture.state.join("factory.sqlite3"))?;
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
        current
    );
    assert_eq!(fixture.cli(&["run", "audit", "1"])?, before);
    assert_eq!(fixture.cli(&["clean"])?, preview);
    Ok(())
}

#[test]
fn browser_retention_removes_only_recorded_pictures_and_the_gallery() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.approved()?;
    fixture.integrated()?;
    let dir = fixture.artifacts.join("round-1");
    fs::create_dir(&dir)?;
    let receipt = dir.join("gate-1.json");
    fs::write(
        &receipt,
        serde_json::to_vec(&json!({
            "name":"browser", "output_artifact":"gate-1-output.log",
            "browser":{"screenshots":[{"file":"browser-after-0-390.png"}]}
        }))?,
    )?;
    for name in [
        "browser-after-0-390.png",
        "browser-after-0-999.png",
        "browser.html",
    ] {
        fs::write(dir.join(name), "fixture")?;
    }
    fixture.cli(&["clean"])?;
    assert!(dir.join("browser-after-0-390.png").exists());
    fixture.cli(&["clean", "--apply"])?;
    assert!(!dir.join("browser-after-0-390.png").exists());
    assert!(!dir.join("browser.html").exists());
    assert!(dir.join("browser-after-0-999.png").exists());
    assert!(receipt.exists());
    Ok(())
}
