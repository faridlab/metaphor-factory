use std::fs;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::{CLAUDE, CODEX, DIT, Fixture, git, install};

fn prepare(stop: &str, reuse: bool) -> Result<Fixture> {
    let f = fixture(stop, reuse)?;
    f.enqueue(None)?;
    Ok(f)
}

pub(super) fn fixture(stop: &str, reuse: bool) -> Result<Fixture> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    let pause = |name: &str| {
        format!(
            r"if test -f '{0}/stop-{name}'; then
            touch '{0}/paused'
            while test -f '{0}/stop-{name}'; do sleep 0.05; done
            touch '{0}/exited'
            exit 0
        fi",
            root.display()
        )
    };
    let gates: Vec<_> = ["one", "two", "three"]
        .into_iter()
        .map(|name| {
            let script = format!(
                "{1}\necho {name} >> '{0}/calls'\ntest ! -e '{0}/fail'",
                root.display(),
                pause(name)
            );
            let mut gate = json!({"name":name,
               "operation":{"kind":"native","program":"sh","args":["-c",script]}});
            if reuse {
                gate["reuse_on_resume"] = json!(true);
            }
            gate
        })
        .collect();
    fs::write(
        root.join("policy.json"),
        serde_json::to_vec(&json!({
            "version":1,"write_paths":["tests/"],"timeout_seconds":120,"attempts":1,
            "gates":gates,"metaphor_done":true
        }))?,
    )?;
    install(
        root,
        "codex",
        &CODEX.replace(
            "echo '// updated' >> tests/two.php",
            &format!("{}\necho '// updated' >> tests/two.php", pause("implement")),
        ),
    )?;
    install(
        root,
        "claude",
        &CLAUDE.replace(
            "cat >/dev/null",
            &format!("cat >/dev/null\n{}", pause("review")),
        ),
    )?;
    install(
        root,
        "metaphor",
        &format!(
            "#!/bin/sh\n{}\necho done >> '{}/calls'\n",
            pause("completion"),
            root.display()
        ),
    )?;
    install(
        root,
        "dit",
        &DIT.replace(
            "if action == ['-W', 'fixture', 'workspace', 'current']:",
            "if action[-2:] == ['workspace','current']:",
        )
        .replace(
            "    if (root / 'stop-before-comment').exists():",
            r"    if (root / 'stop-publication').exists():
        import time
        (root / 'paused').touch()
        while (root / 'stop-publication').exists():
            time.sleep(0.05)
        (root / 'exited').touch()
        sys.exit()
    if (root / 'stop-before-comment').exists():",
        ),
    )?;
    if !stop.is_empty() {
        fs::write(root.join(format!("stop-{stop}")), "")?;
    }
    Ok(f)
}

pub(super) fn interrupt(f: &Fixture, stop: &str) -> Result<()> {
    interrupt_command(f, stop, &["queue", "work"])
}

fn interrupt_command(f: &Fixture, stop: &str, args: &[&str]) -> Result<()> {
    let root = f.root.path();
    let mut runner = f.runner()?.args(args).spawn()?;
    let start = Instant::now();
    let identified = || -> Result<bool> {
        Ok(stop == "publication"
            || fs::read_dir(root.join("state/groups"))?
                .flatten()
                .any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("group-run-1-")
                        && entry.metadata().is_ok_and(|m| m.len() > 0)
                }))
    };
    while !root.join("paused").exists() || !identified()? {
        ensure!(runner.try_wait()?.is_none(), "runner exited before {stop}");
        if start.elapsed() > Duration::from_secs(120) {
            runner.kill()?;
            runner.wait()?;
            anyhow::bail!("runner never reached {stop}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    runner.kill()?;
    runner.wait()?;
    if stop == "three" {
        f.cli(&["run", "resume", "1"], Some("process group"))?;
    }
    fs::remove_file(root.join(format!("stop-{stop}")))?;
    while !root.join("exited").exists() {
        ensure!(
            start.elapsed() < Duration::from_secs(150),
            "child still active"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

fn outcome(f: &Fixture, extra: usize) -> Result<Value> {
    let root = f.root.path();
    let audit = f.cli(&["run", "audit", "1"], None)?;
    let attempts = audit["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2 + extra);
    assert_eq!(
        attempts
            .iter()
            .filter(|a| a["status"] == "recovered")
            .count(),
        extra
    );
    let roles: Vec<_> = attempts
        .iter()
        .filter(|a| a["status"] == "completed")
        .map(|a| &a["role"])
        .collect();
    let checkout = root.join("state/worktrees/run-1");
    assert_eq!(
        audit["review"]["revision"],
        git(&checkout, &["rev-parse", "HEAD"])?
    );
    assert_eq!(
        fs::read_to_string(root.join("tracker/comments"))?
            .lines()
            .count(),
        1
    );
    Ok(json!([
        audit["run"]["status"],
        roles,
        audit["review"]["findings"],
        audit["review"]["blocking_findings"],
        audit["review"]["environment"],
        git(&checkout, &["diff", &f.base, "HEAD"])?,
        fs::read_to_string(root.join("calls"))?
    ]))
}

#[test]
fn interrupted_stages_match_uninterrupted_audit() -> Result<()> {
    let normal = prepare("", true)?;
    normal.cli(&["queue", "work"], None)?;
    let expected = outcome(&normal, 0)?;
    for stage in [
        "implement",
        "one",
        "two",
        "three",
        "review",
        "publication",
        "completion",
    ] {
        let f = prepare(stage, true)?;
        interrupt(&f, stage)?;
        if stage == "publication" {
            f.cli(&["run", "resume", "1"], Some("--confirmed-stopped"))?;
            f.cli(&["run", "resume", "1", "--confirmed-stopped"], None)?;
        } else {
            f.cli(&["run", "resume", "1"], None)?;
        }
        let extra = usize::from(matches!(stage, "implement" | "review"));
        assert_eq!(outcome(&f, extra)?, expected, "{stage}");
        if stage == "implement" {
            let archive = fs::read_dir(f.root.path().join("state"))?
                .flatten()
                .find(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("run-1-held-")
                })
                .unwrap();
            assert!(
                fs::read_to_string(archive.path().join("worktree/tests/one.rs"))?
                    .contains("updated")
            );
        }
    }
    Ok(())
}

#[test]
fn resume_refuses_drift_and_repeats_unmarked_checks() -> Result<()> {
    let f = prepare("three", false)?;
    interrupt(&f, "three")?;
    let args = ["run", "resume", "1", "--confirmed-stopped"];
    let root = f.root.path();
    let policy = root.join("policy.json");
    let saved = fs::read_to_string(&policy)?;
    fs::write(&policy, format!("{saved}\n"))?;
    f.cli(&args, Some("policy digest"))?;
    fs::write(policy, saved)?;
    let changed = f
        .runner()?
        .args(args)
        .env("XDG_CACHE_HOME", root.join("other-cache"))
        .output()?;
    assert!(!changed.status.success());
    assert!(String::from_utf8_lossy(&changed.stderr).contains("environment changed"));
    let checkout = root.join("state/worktrees/run-1");
    let revision = git(&checkout, &["rev-parse", "HEAD"])?;
    git(&checkout, &["checkout", "--detach", &f.base])?;
    f.cli(&args, Some("worktree revision"))?;
    git(&checkout, &["checkout", "--detach", &revision])?;
    let dirty = checkout.join("untracked");
    fs::write(&dirty, "operator edit")?;
    f.cli(&args, Some("worktree"))?;
    fs::remove_file(dirty)?;
    f.cli(&args, None)?;
    assert_eq!(
        fs::read_to_string(root.join("calls"))?,
        "one\ntwo\none\ntwo\nthree\ndone\n"
    );
    Ok(())
}

#[test]
fn changed_check_invalidates_an_unpublished_review() -> Result<()> {
    let f = prepare("publication", false)?;
    interrupt(&f, "publication")?;
    let root = f.root.path();
    fs::write(root.join("fail"), "")?;
    f.cli(
        &["run", "resume", "1", "--confirmed-stopped"],
        Some("mandatory quality gate"),
    )?;
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(audit["run"]["status"], "gate_held");
    assert!(audit["review"].is_null());
    assert_eq!(audit["attempts"].as_array().unwrap().len(), 2);
    Ok(())
}

#[test]
fn direct_resume_repeats_orcargo_even_if_marked_reusable() -> Result<()> {
    let f = fixture("three", true)?;
    let root = f.root.path();
    let file = root.join("source/local.yaml");
    fs::write(&file, "fixture")?;
    let file = file.canonicalize()?;
    let config = json!({"version":1,"state_dir":"state","workspaces":{"sample":{
    "root":"source","source":"git","environments":{"local":{
        "orcargo":{"config":"local.yaml","environment":"local"}
    }}}}});
    fs::write(root.join("factory.json"), serde_json::to_vec(&config)?)?;
    let path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["gates"][1]["operation"] =
        json!({"kind":"orcargo","command":"status","config":file,"target":"local"});
    fs::write(&path, serde_json::to_vec(&policy)?)?;
    install(
        root,
        "orcargo",
        &format!(
            r#"#!/bin/sh
echo env >> '{}/calls'
echo '{{"format":1,"command":"status","environment":"local","outcome":"ok","findings":[]}}'
"#,
            root.display()
        ),
    )?;
    f.cli(
        &["run", "register", "--tracker", "fixture", "--issue", "1"],
        None,
    )?;
    interrupt_command(
        &f,
        "three",
        &[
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
        ],
    )?;
    fs::write(&file, "changed")?;
    f.cli(
        &["run", "resume", "1", "--confirmed-stopped"],
        Some("orcargo target"),
    )?;
    fs::write(&file, "fixture")?;
    f.cli(&["run", "resume", "1", "--confirmed-stopped"], None)?;
    assert_eq!(
        fs::read_to_string(root.join("calls"))?,
        "one\nenv\nenv\nthree\ndone\n"
    );
    Ok(())
}

#[test]
fn completion_receipt_survives_failure_to_save_final_status() -> Result<()> {
    let f = prepare("", true)?;
    let root = f.root.path();
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    db.execute_batch("CREATE TRIGGER interrupt BEFORE UPDATE OF status ON runs
        WHEN NEW.status='awaiting_approval' BEGIN SELECT RAISE(ABORT,'stop after completion'); END;")?;
    f.cli(&["queue", "work"], Some("stop after completion"))?;
    db.execute_batch("DROP TRIGGER interrupt;")?;
    f.cli(&["run", "resume", "1"], None)?;
    assert_eq!(
        fs::read_to_string(root.join("calls"))?,
        "one\ntwo\nthree\ndone\n"
    );
    assert_eq!(outcome(&f, 0)?[0], "awaiting_approval");
    Ok(())
}

#[test]
fn interrupted_attempt_does_not_start_another_round() -> Result<()> {
    let f = fixture("implement", true)?;
    let path = f.root.path().join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["remediation"] = json!({"review_rounds":1});
    fs::write(path, serde_json::to_vec(&policy)?)?;
    f.enqueue(None)?;
    interrupt(&f, "implement")?;
    f.cli(&["run", "resume", "1"], None)?;
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(audit["rounds"].as_array().unwrap().len(), 1);
    assert_eq!(audit["rounds"][0]["attempts"], json!([1, 2, 3]));
    assert_eq!(audit["rounds"][0]["revision"], audit["review"]["revision"]);
    assert_eq!(audit["attempts"][0]["status"], "recovered");
    Ok(())
}

#[test]
fn recovery_closes_the_interruption_without_running_another_gate() -> Result<()> {
    let f = prepare("two", true)?;
    interrupt(&f, "two")?;
    f.cli(&["run", "recover", "1", "--confirmed-stopped"], None)?;
    f.cli(&["run", "resume", "1"], Some("recovered"))?;
    assert_eq!(fs::read_to_string(f.root.path().join("calls"))?, "one\n");
    Ok(())
}

const QUICK: &str = include_str!("quick.v1.json");

fn pin(f: &Fixture, text: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let root = f.root.path();
    fs::write(root.join("quick.json"), text)?;
    let mut hash = String::new();
    for byte in Sha256::digest(text.as_bytes()) {
        write!(hash, "{byte:02x}")?;
    }
    let config = json!({
        "version":1, "state_dir":"state",
        "workflows":[{"path":"quick.json","version":"1","sha256":hash}],
        "workspaces":{"sample":{"root":"source","source":"git","environments":{"local":{}}}}
    });
    fs::write(root.join("factory.json"), serde_json::to_vec(&config)?)?;
    Ok(())
}

fn quick(stop: &str, replace: bool) -> Result<Fixture> {
    let f = fixture(stop, true)?;
    let root = f.root.path();
    pin(&f, QUICK)?;
    let path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["workflow"] = json!("quick.v1");
    if replace {
        let script = policy["gates"][1]["operation"]["args"][1].as_str().unwrap();
        let changed = format!("echo changed > '{}/quick.json'\n{script}", root.display());
        policy["gates"][1]["operation"]["args"][1] = json!(changed);
    }
    fs::write(path, serde_json::to_vec(&policy)?)?;
    enqueue_quick(&f)?;
    Ok(f)
}

fn enqueue_quick(f: &Fixture) -> Result<()> {
    f.cli(
        &["run", "register", "--tracker", "fixture", "--issue", "1"],
        None,
    )?;
    f.cli(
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
            &f.base,
            "--task",
            "task.md",
            "--policy",
            "policy.json",
        ],
        None,
    )?;
    Ok(())
}

#[test]
fn workflow_order_and_bytes_are_frozen_before_the_first_gate() -> Result<()> {
    let f = quick("", true)?;
    let root = f.root.path();
    let plan = f.cli(&["plan", "--policy", "policy.json"], None)?;
    assert_eq!(plan["steps"][1]["name"], "two");
    assert_eq!(plan["timeout_seconds"], 15);
    f.cli(&["queue", "work"], None)?;
    assert_eq!(fs::read_to_string(root.join("quick.json"))?, "changed\n");
    assert_eq!(
        fs::read_to_string(root.join("calls"))?,
        "two\none\nthree\ndone\n"
    );
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    let inputs: String = db.query_row(
        "SELECT inputs FROM run_checkpoints WHERE run_id=1",
        [],
        |r| r.get(0),
    )?;
    let saved: Value = serde_json::from_str(&inputs)?;
    assert_eq!(saved["workflow definition"], QUICK);
    assert_eq!(saved["workflow sha256"], plan["workflow"]["sha256"]);
    f.cli(&["plan", "--policy", "policy.json"], Some("SHA-256"))?;
    Ok(())
}

#[test]
fn resume_refuses_a_repinned_workflow_even_if_only_whitespace_changed() -> Result<()> {
    let f = quick("one", false)?;
    interrupt(&f, "one")?;
    let args = ["run", "resume", "1", "--confirmed-stopped"];
    pin(&f, &format!("{QUICK}\n"))?;
    f.cli(&args, Some("workflow definition changed"))?;
    pin(&f, QUICK)?;
    f.cli(&args, None)?;
    assert_eq!(
        fs::read_to_string(f.root.path().join("calls"))?,
        "two\none\nthree\ndone\n"
    );
    Ok(())
}

fn sliced(stop: &str) -> Result<Fixture> {
    let f = fixture(stop, true)?;
    let root = f.root.path();
    let mut flow: Value = serde_json::from_str(QUICK)?;
    flow["steps"][0]["after"] = json!(["design"]);
    flow["steps"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"id":"design","kind":"plan","after":[]}));
    pin(&f, &flow.to_string())?;
    let path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["workflow"] = json!("quick.v1");
    policy["change_size"] = json!({"target":{"lines":1},"limit":{"lines":1}});
    fs::write(path, serde_json::to_vec(&policy)?)?;
    let reply = json!({"type":"result","subtype":"success","is_error":false,
    "structured_output":{
        "approach":"Update the examples","files":["tests/one.rs","tests/two.php"],
        "estimated_lines":10,"reused_code":[],"test_plan":["check"],"risks":[],"open_questions":[],
        "slices":[
            {"title":"Display result","criteria":["task"],"files":["tests/one.rs","tests/two.php"],
             "estimated_lines":5,"behaviour":"Reader sees the answer","test_plan":["display check"],"after":null},
            {"title":"Save result","criteria":["task"],"files":["tests/two.php"],
             "estimated_lines":5,"behaviour":"Reader saves the answer","test_plan":["save check"],"after":1}
        ]
    }});
    let focus = r#"case "$prompt" in
    *"Save result"*) exit 1 ;;
    *"Display result"*) ;;
    *) exit 1 ;;
esac
case "$prompt" in
    *"Work only on slice 1 of 2"*) ;;
    *) exit 1 ;;
esac"#;
    let codex = fs::read_to_string(root.join("codex"))?;
    install(
        root,
        "codex",
        &codex.replace("cat >/dev/null", &format!("prompt=$(cat)\n{focus}")),
    )?;
    let claude = fs::read_to_string(root.join("claude"))?;
    install(
        root,
        "claude",
        &claude.replace(
            "cat >/dev/null",
            &format!(
                r#"prompt=$(cat)
case "$prompt" in
    *"Propose a technical plan only"*)
        echo '{{"type":"system","subtype":"init","session_id":"fixture"}}'
        echo '{reply}'
        exit 0 ;;
esac
{focus}"#
            ),
        ),
    )?;
    enqueue_quick(&f)?;
    let held = f.cli(&["queue", "work"], None)?;
    assert_eq!(held["status"], "gate_held");
    f.cli(
        &[
            "run",
            "approve",
            "1",
            "--revision",
            &f.base,
            "--operator",
            "owner",
            "--plan",
            held["technical_plan"]["digest"].as_str().unwrap(),
        ],
        None,
    )?;
    Ok(f)
}

fn slice_result(f: &Fixture) -> Result<Value> {
    let root = f.root.path();
    let audit = f.cli(&["run", "audit", "1"], None)?;
    assert_eq!(audit["run"]["status"], "changes_required");
    assert_eq!(audit["slice"]["position"], 1);
    let mut size = audit["change_size"].clone();
    assert_eq!(size["lines"], 2);
    assert_eq!(size["revision"], audit["review"]["revision"]);
    size.as_object_mut().unwrap().remove("revision");
    let details: Value = serde_json::from_slice(&fs::read(
        root.join("state/artifacts/run-1/review-details.json"),
    )?)?;
    assert!(
        details["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "change-size")
    );
    let calls = fs::read_to_string(root.join("calls"))?;
    assert_eq!(calls, "two\none\nthree\ndone\n");
    let completed: Vec<_> = audit["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["status"] == "completed")
        .map(|a| a["role"].as_str().unwrap())
        .collect();
    assert_eq!(completed, ["plan", "implement", "review"]);
    Ok(json!([
        size,
        audit["slice"],
        details,
        git(
            &root.join("state/worktrees/run-1"),
            &["diff", &f.base, "HEAD"]
        )?
    ]))
}

#[test]
fn interrupted_slice_gates_and_review_match_uninterrupted_run() -> Result<()> {
    let normal = sliced("")?;
    normal.cli(&["queue", "work"], None)?;
    let expected = slice_result(&normal)?;
    for stage in ["one", "review", "completion"] {
        let f = sliced(stage)?;
        interrupt(&f, stage)?;
        let db = rusqlite::Connection::open(f.root.path().join("state/factory.sqlite3"))?;
        let args = ["run", "resume", "1", "--confirmed-stopped"];
        db.execute_batch("UPDATE slice_runs SET position=2")?;
        f.cli(&args, Some("slice position changed"))?;
        db.execute_batch(
            "UPDATE slice_runs SET position=1;
            UPDATE technical_plans SET document=replace(document,'Display result','Other result')",
        )?;
        f.cli(&args, Some("technical plan changed"))?;
        db.execute_batch(
            "UPDATE technical_plans SET document=replace(document,'Other result','Display result');
            DELETE FROM change_sizes",
        )?;
        f.cli(&args, None)?;
        assert_eq!(slice_result(&f)?, expected, "{stage}");
    }
    Ok(())
}

#[test]
fn target_without_planning_only_records_size() -> Result<()> {
    for custom in [false, true] {
        let f = fixture("", true)?;
        let path = f.root.path().join("policy.json");
        let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
        policy["change_size"] = json!({"target":{"lines":1}});
        if custom {
            policy["workflow"] = json!("quick.v1");
        }
        fs::write(path, serde_json::to_vec(&policy)?)?;
        pin(&f, QUICK)?;
        enqueue_quick(&f)?;
        f.cli(&["queue", "work"], None)?;
        let audit = f.cli(&["run", "audit", "1"], None)?;
        assert_eq!(audit["change_size"]["lines"], 2);
        assert_eq!(audit["run"]["status"], "awaiting_approval");
        assert!(audit["technical_plan"].is_null() && audit["slice"].is_null());
    }
    Ok(())
}
