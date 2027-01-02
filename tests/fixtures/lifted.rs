use super::{CODEX, Fixture, git, install, resume};
use anyhow::{Result, ensure};
use metaphor_factory::{limits::Scope, store::Store};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

fn setup(queued: bool, edit: impl FnOnce(&mut Value)) -> Result<Fixture> {
    let f = resume::fixture("", false)?;
    let root = f.root.path();
    let path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["gates"][0]["reuse_on_resume"] = json!(true);
    edit(&mut policy);
    fs::write(path, serde_json::to_vec(&policy)?)?;
    if queued {
        f.enqueue(None)?;
    }
    fs::write(
        root.join("factory.json"),
        serde_json::to_vec(&json!({
            "version":1,"state_dir":"state","limits":{"run":{"attempts":1}},
            "workspaces":{"sample":{"root":"source","source":"git","environments":{"local":{}}}}
        }))?,
    )?;
    if !queued {
        f.cli(
            &["run", "register", "--tracker", "fixture", "--issue", "1"],
            None,
        )?;
    }
    Ok(f)
}

fn execute(f: &Fixture) -> [&str; 15] {
    [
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
    ]
}

fn db(f: &Fixture) -> PathBuf {
    f.root.path().join("state/factory.sqlite3")
}

fn raise(f: &Fixture, attempts: &str) -> Result<()> {
    let config: Value = serde_json::from_slice(&fs::read(f.root.path().join("factory.json"))?)?;
    Store::open_for_write(&db(f))?
        .with_limits(serde_json::from_value(config["limits"].clone())?)
        .raise_limit(
            "1".parse()?,
            Scope::Run,
            "attempts",
            attempts,
            "owner",
            "finish review",
        )
}

fn archives(f: &Fixture) -> Result<Vec<PathBuf>> {
    Ok(fs::read_dir(f.root.path().join("state"))?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("run-1-held-"))
        .map(|e| e.path())
        .collect())
}

fn checkpoint(f: &Fixture) -> Result<Value> {
    let data: String = rusqlite::Connection::open(db(f))?.query_row(
        "SELECT progress FROM run_checkpoints",
        [],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str::<Value>(&data)?[0].clone())
}

#[test]
fn repeated_lifts_keep_the_commit_and_only_reuse_marked_checks() -> Result<()> {
    for repairs in [false, true] {
        let f = setup(true, |policy| {
            if repairs {
                policy["remediation"] = json!({"review_rounds":1});
            }
        })?;
        let work = ["queue", "work"];
        assert_eq!(f.cli(&work, None)?["status"], "gate_held");
        let saved = checkpoint(&f)?;
        let tree = f.root.path().join("state/worktrees/run-1");
        let revision = git(&tree, &["rev-parse", "HEAD"])?;
        assert_eq!(saved["implementation"]["tested"], revision);
        for _ in 0..2 {
            Store::open_for_write(&db(&f))?.release_limit("1".parse()?)?;
            assert_eq!(f.cli(&work, None)?["status"], "gate_held");
            assert_eq!(checkpoint(&f)?, saved);
        }
        raise(&f, "2")?;
        assert_eq!(f.cli(&work, None)?["tested_revision"], revision);
        let audit = f.cli(&["run", "audit", "1"], None)?;
        assert_eq!(audit["attempts"].as_array().unwrap().len(), 2);
        assert_eq!(audit["attempts"][0]["role"], "implement");
        assert_eq!(audit["attempts"][1]["role"], "review");
        assert!(fs::read_to_string(tree.join("tests/one.rs"))?.contains("updated"));
        assert_eq!(archives(&f)?.len(), 0);
        let continued: i64 = rusqlite::Connection::open(db(&f))?.query_row(
            "SELECT count(*) FROM history_entries WHERE action='limit-continue' AND actor='factory'",
            [], |row| row.get(0))?;
        assert_eq!(continued, 3);
        assert_eq!(
            fs::read_to_string(f.root.path().join("calls"))?,
            "one\ntwo\nthree\ntwo\nthree\ntwo\nthree\ntwo\nthree\ndone\n"
        );
    }
    Ok(())
}

fn held() -> Result<Fixture> {
    let f = setup(false, |_| {})?;
    f.cli(&execute(&f), Some("provider limit"))?;
    raise(&f, "3")?;
    Ok(f)
}

#[test]
fn console_previews_a_release_without_recording_a_start() -> Result<()> {
    let f = setup(true, |_| {})?;
    assert_eq!(f.cli(&["queue", "work"], None)?["status"], "gate_held");
    let connection = rusqlite::Connection::open(db(&f))?;
    let entries = || {
        connection.query_row("SELECT count(*) FROM history_entries", [], |row| {
            row.get::<_, i64>(0)
        })
    };
    let before = entries()?;
    let detail = f.cli(&["console", "data", "run", "1"], None)?.to_string();
    for part in [
        "continues from commit",
        "remaining cost is unknown",
        "Earlier calls still count",
    ] {
        assert!(detail.contains(part), "{detail}");
    }
    fs::write(f.root.path().join("task.md"), "Change both tests.")?;
    let decisions = f.cli(&["console", "data", "decisions"], None)?.to_string();
    assert!(decisions.contains("queue will hold"), "{decisions}");
    assert_eq!(entries()?, before);
    Ok(())
}

#[test]
fn changed_source_refuses_before_claim_then_dirty_work_is_set_aside() -> Result<()> {
    let f = held()?;
    let root = f.root.path();
    let source = root.join("source");
    let checkout = root.join("state/worktrees/run-1");
    let revision = git(&checkout, &["rev-parse", "HEAD"])?;
    fs::write(checkout.join("extra"), "unsaved")?;
    git(&source, &["commit", "--allow-empty", "-qm", "Move source"])?;
    f.cli(&execute(&f), Some("source revision changed"))?;
    assert_eq!(f.cli(&["run", "show", "1"], None)?["status"], "registered");
    assert_eq!(fs::read_to_string(root.join("tracker/status"))?, "todo");
    assert_eq!(archives(&f)?.len(), 0);
    git(&source, &["checkout", "--detach", &f.base])?;
    f.cli(&execute(&f), None)?;
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"])?, revision);
    assert!(!checkout.join("extra").exists());
    assert!(archives(&f)?[0].join("worktree/extra").exists());
    assert_eq!(
        Store::open_for_read(&db(&f))?.attempts("1".parse()?)?.len(),
        2
    );
    Ok(())
}

#[test]
fn lost_or_changed_work_explains_the_restart_in_history_and_on_stderr() -> Result<()> {
    for reason in [
        "policy digest changed",
        "task digest changed",
        "environment changed",
        "worktree revision changed",
        "checkpoint worktree missing",
        "checkpoint artifacts missing",
    ] {
        let f = held()?;
        let root = f.root.path();
        let tree = root.join("state/worktrees/run-1");
        let mut cmd = f.runner()?;
        match reason {
            "policy digest changed" => {
                let file = root.join("policy.json");
                fs::write(&file, format!("{}\n", fs::read_to_string(&file)?))?;
            }
            "task digest changed" => fs::write(root.join("task.md"), "Change both tests.")?,
            "environment changed" => {
                cmd.env("XDG_CACHE_HOME", root.join("other"));
            }
            "worktree revision changed" => {
                git(&tree, &["checkout", "--detach", &f.base])?;
            }
            "checkpoint worktree missing" => fs::remove_dir_all(tree)?,
            _ => fs::remove_dir_all(root.join("state/artifacts/run-1"))?,
        }
        let result = cmd.args(execute(&f)).output()?;
        let stderr = String::from_utf8_lossy(&result.stderr);
        ensure!(
            result.status.success() && stderr.contains(reason),
            "{stderr}"
        );
        let (actor, history): (String, String) = rusqlite::Connection::open(db(&f))?.query_row(
            "SELECT actor,document FROM history_entries JOIN history_details USING(seq) WHERE action='limit-restart'",
            [],|row| Ok((row.get(0)?, row.get(1)?)))?;
        assert_eq!(actor, "factory");
        assert!(history.contains(reason));
        assert_eq!(
            Store::open_for_read(&db(&f))?.attempts("1".parse()?)?.len(),
            3
        );
    }
    Ok(())
}

#[test]
fn only_one_new_process_can_continue_after_release() -> Result<()> {
    let f = held()?;
    let mut first = f.runner()?.args(execute(&f)).spawn()?;
    let mut second = f.runner()?.args(execute(&f)).spawn()?;
    assert_ne!(first.wait()?.success(), second.wait()?.success());
    assert_eq!(
        Store::open_for_read(&db(&f))?.attempts("1".parse()?)?.len(),
        2
    );
    Ok(())
}

#[test]
fn scope_and_gate_repairs_keep_the_spent_debit() -> Result<()> {
    for scope in [true, false] {
        let f = setup(false, |p| {
            p["remediation"] = json!({"gate_attempts":1});
            p["write_paths"] = json!(["tests/", "answer"]);
        })?;
        let root = f.root.path();
        if scope {
            install(
                root,
                "codex",
                &CODEX.replace("cat >/dev/null", "cat >/dev/null\ntouch outside"),
            )?;
        } else {
            fs::write(root.join("fail"), "")?;
        }
        f.cli(&execute(&f), Some("provider limit"))?;
        let saved = checkpoint(&f)?;
        assert_eq!(saved["gate_repairs"], 0);
        if scope {
            assert_eq!(saved["scope_repair"], true);
        } else {
            assert_eq!(saved["number"], 2);
            fs::remove_file(root.join("fail"))?;
        }
        install(
            root,
            "codex",
            &CODEX
                .replace("tests/one.rs", "answer")
                .replace("tests/two.php", "answer"),
        )?;
        raise(&f, "3")?;
        f.cli(&execute(&f), None)?;
        assert_eq!(checkpoint(&f)?["gate_repairs"], 0);
        assert_eq!(archives(&f)?.len(), usize::from(scope));
        assert_eq!(checkpoint(&f)?["number"], saved["number"]);
    }
    Ok(())
}

fn review_repair_fixture() -> Result<Fixture> {
    let f = setup(false, |p| {
        p["remediation"] = json!({"review_rounds":1});
        p["write_paths"] = json!(["tests/", "answer"]);
    })?;
    let root = f.root.path();
    install(
        root,
        "codex",
        &CODEX
            .replace("tests/one.rs", "answer")
            .replace("tests/two.php", "answer"),
    )?;
    let findings = json!([{"category":"logic","severity":"major","summary":"wrong answer","file":"answer",
        "line":1,"failure_scenario":"bad result","suggested_fix":"update the answer"}]);
    install(
        root,
        "claude",
        &super::CLAUDE.replace("[]", &findings.to_string()),
    )?;
    Ok(f)
}

#[test]
fn three_attempts_allow_only_review_and_repair_after_implementation() -> Result<()> {
    let f = review_repair_fixture()?;
    f.cli(&execute(&f), Some("provider limit"))?;
    let first = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(first["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(first["attempts"][0]["role"], "implement");
    raise(&f, "3")?;
    f.cli(&execute(&f), Some("provider limit"))?;
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(audit["run"]["status"], "gate_held");
    assert!(
        audit["limit_hold"]
            .as_str()
            .unwrap()
            .contains("run attempts (used 3, limit 3)")
    );
    let calls = audit["attempts"].as_array().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0]["id"], first["attempts"][0]["id"]);
    assert_eq!(calls[1]["role"], "review");
    assert_eq!(calls[2]["role"], "implement");
    assert_eq!(calls[2]["status"], "completed");
    assert_eq!(checkpoint(&f)?["number"], 2);
    Ok(())
}

#[test]
fn review_repair_continues_from_the_reviewed_revision() -> Result<()> {
    let f = review_repair_fixture()?;
    let root = f.root.path();
    raise(&f, "2")?;
    f.cli(&execute(&f), Some("provider limit"))?;
    let saved = checkpoint(&f)?;
    assert_eq!(saved["number"], 2);
    assert_eq!(saved["repair"][0], "Review");
    raise(&f, "3")?;
    f.cli(&execute(&f), Some("provider limit"))?;
    let tree = root.join("state/worktrees/run-1");
    assert_eq!(
        git(&tree, &["rev-parse", "HEAD^"])?,
        saved["parent"].as_str().unwrap()
    );
    assert_eq!(checkpoint(&f)?["number"], 2);
    assert_eq!(archives(&f)?.len(), 0);
    Ok(())
}

#[test]
fn unfinished_named_review_reuses_the_paid_pass() -> Result<()> {
    let f = setup(false, |p| {
        p["parallel"] = json!({"max":2,"reviewers":["logic","edges"]});
    })?;
    // Admit reviewers one at a time so the first finishes before the second asks.
    let path = f.root.path().join("factory.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["limits"]["run"] = json!({"attempts":2,"sessions":1});
    fs::write(path, serde_json::to_vec(&config)?)?;
    f.cli(&execute(&f), Some("provider limit"))?;
    let connection = rusqlite::Connection::open(db(&f))?;
    let passes = || -> rusqlite::Result<Vec<String>> {
        connection
            .prepare(
                "SELECT d.summary FROM attempt_events e JOIN event_details d ON e.id=d.event_id
             JOIN attempts a ON a.id=e.attempt_id WHERE e.name='review_pass'
             AND a.status='completed' ORDER BY a.id",
            )?
            .query_map([], |row| row.get(0))?
            .collect()
    };
    let before = f.cli(&["run", "audit", "1"], None)?;
    assert!(before["review"].is_null());
    assert_eq!(before["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(passes()?, ["logic"]);
    let saved = checkpoint(&f)?;
    raise(&f, "3")?;
    f.cli(&execute(&f), None)?;
    let after = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(after["run"]["status"], "awaiting_approval");
    assert_eq!(after["attempts"].as_array().unwrap().len(), 3);
    assert_eq!(after["attempts"][1]["id"], before["attempts"][1]["id"]);
    assert_eq!(passes()?, ["logic", "edges"]);
    assert_eq!(checkpoint(&f)?["implementation"], saved["implementation"]);
    Ok(())
}

#[test]
fn interrupted_groups_keep_paid_calls_until_synthesis_or_a_new_revision() -> Result<()> {
    for restart in [false, true] {
        let f = setup(false, |_| {})?;
        let root = f.root.path();
        let path = root.join("factory.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
        config["limits"]["run"]["attempts"] = json!(2);
        fs::write(path, serde_json::to_vec(&config)?)?;
        install(
            root,
            "codex",
            &CODEX.replace(
                "cat >/dev/null",
                r#"cat >/dev/null
for i in 1 2 3 4 5 6; do
    awk 'BEGIN {for (i=0;i<102400;i++) printf "x"}' > "tests/$i.txt"
done"#,
            ),
        )?;
        let record = format!(
            r"cat > '{0}/last-prompt'
echo call >> '{0}/reviews'
n=$(wc -l < '{0}/reviews' | tr -d ' ')",
            root.display()
        );
        install(
            root,
            "claude",
            &super::CLAUDE
                .replace("cat >/dev/null", &record)
                .replace("checked", r#"report-'"$n"'"#)
                .replace(
                    r#""structured_output""#,
                    r#""usage":{"output_tokens":7},"structured_output""#,
                ),
        )?;
        f.cli(&execute(&f), Some("provider limit"))?;
        assert_eq!(fs::read_to_string(root.join("reviews"))?, "call\n");
        if restart {
            fs::write(root.join("task.md"), "Change both tests.")?;
            install(root, "codex", CODEX)?;
            raise(&f, "4")?;
        } else {
            let cli = fs::read_to_string(root.join("claude"))?;
            install(root, "claude", &cli.replace("0.0.1", "0.0.2"))?;
            for cap in ["3", "4"] {
                raise(&f, cap)?;
                f.cli(&execute(&f), Some("provider limit"))?;
            }
            raise(&f, "5")?;
        }
        f.cli(&execute(&f), None)?;
        let audit = f.cli(&["run", "audit", "1"], None)?;
        let history = audit.to_string();
        assert!(history.contains("review_pass_stored"));
        if restart {
            assert_eq!(archives(&f)?.len(), 1);
            assert!(
                history.contains("review_pass_discarded") && history.contains("revision changed")
            );
            assert!(!history.contains("review_pass_reused"));
            assert_eq!(fs::read_to_string(root.join("reviews"))?.lines().count(), 2);
        } else {
            assert_eq!(history.matches("review_pass_reused").count(), 6);
            assert_eq!(audit["attempts"].as_array().unwrap().len(), 5);
            let tokens: i64 = rusqlite::Connection::open(db(&f))?.query_row(
                "SELECT sum(output_tokens) FROM attempt_usage",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(tokens, 28);
            let prompt = fs::read_to_string(root.join("last-prompt"))?;
            for n in 1..=3 {
                assert!(prompt.contains(&format!("report-{n}")));
            }
            assert!(history.contains("review_passes_closed"));
        }
        assert!(
            !fs::read_dir(root.join("state/artifacts/run-1"))?
                .flatten()
                .any(|file| file
                    .file_name()
                    .to_string_lossy()
                    .starts_with("review-pass-"))
        );
    }
    Ok(())
}
