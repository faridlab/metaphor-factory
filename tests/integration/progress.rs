use super::{CODEX, Fixture, install};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn prepare(script: &str, rounds: bool) -> Result<Fixture> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    let mut policy = json!({
        "version":1,"write_paths":["tests/"],"timeout_seconds":120,"attempts":1,
        "gates":[{"name":"te\u{202e}sts","baseline":"observe",
            "operation":{"kind":"native","program":"sh","args":["-c",script]}}]
    });
    if rounds {
        policy["remediation"] = json!({"gate_attempts":1});
    }
    fs::write(root.join("policy.json"), serde_json::to_vec(&policy)?)?;
    fs::write(
        root.join("factory.json"),
        serde_json::to_vec(&json!({
            "version":1,"state_dir":"state",
            "workspaces":{"sample":{"root":"source","source":"git","environments":{"local":{}}}}
        }))?,
    )?;
    f.cli(
        &["run", "register", "--tracker", "fixture", "--issue", "1"],
        None,
    )?;
    Ok(f)
}

fn execute(f: &Fixture, group: &str) -> Result<Command> {
    let mut command = f.runner()?;
    command.args([
        group,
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
    ]);
    Ok(command)
}

fn follow(f: &Fixture, after: &str) -> Result<String> {
    let output = f
        .runner()?
        .args(["console", "follow", "1", "--after", after])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn execution_and_follow_share_ordered_steps_and_keep_json_clean() -> Result<()> {
    for group in ["run", "console"] {
        let f = prepare("echo gate-canary >&2", true)?;
        install(
            f.root.path(),
            "codex",
            &CODEX.replace("updated", "provider-canary"),
        )?;
        let output = execute(&f, group)?.output()?;
        let progress = String::from_utf8(output.stderr)?;
        ensure!(output.status.success(), "{progress}");
        let result: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(result["run"], 1);
        assert!(result["tested"].is_string());
        assert_eq!(std::str::from_utf8(&output.stdout)?.lines().count(), 1);
        let history = follow(&f, "0")?;
        let plain = [
            "baseline gate tests started",
            "baseline gate tests passed in ",
            "implement attempt started",
            "implement attempt completed",
            "gate tests started",
            "gate tests passed in ",
            "review attempt started",
            "review attempt completed",
            "approval requested",
        ];
        let rows = [
            "baseline_started  tests",
            "baseline_finished  tests  passed in ",
            "implement attempt started",
            "implement attempt completed",
            "gate_started  tests",
            "gate_finished  tests  passed in ",
            "review attempt started",
            "review attempt completed",
            "approval_requested",
        ];
        for (text, steps) in [
            (&progress, if group == "run" { plain } else { rows }),
            (&history, rows),
        ] {
            let mut remaining = text.as_str();
            for step in steps {
                remaining = remaining
                    .split_once(step)
                    .unwrap_or_else(|| panic!("{step}: {text}"))
                    .1;
            }
            assert_eq!(text.matches("implement attempt started").count(), 1);
            assert_eq!(text.matches(steps[0]).count(), 1);
            assert!(!text.contains('\u{202e}') && !text.contains("canary"));
        }
        if group == "run" {
            assert!(progress.contains("run 1: round 1: gate tests passed in "));
            assert!(!progress.contains("provider_completed"));
        }
        assert!(history.contains("baseline_finished  tests  passed in "));
        let tail = follow(&f, "2")?;
        assert!(!tail.contains("baseline_") && tail.contains("gate_finished"));
        assert!(f.cli(&["run", "show", "1"], None)?.get("step").is_none());
    }
    Ok(())
}

#[test]
fn only_console_execute_replays_earlier_steps() -> Result<()> {
    for group in ["console", "run"] {
        let f = prepare("true", false)?;
        let db = rusqlite::Connection::open(f.root.path().join("state/factory.sqlite3"))?;
        let reason = "shared resource build at capacity";
        db.execute(
            "INSERT INTO initial_waits(run_id,position,summary) VALUES(1,1,?1)",
            [reason],
        )?;
        let output = execute(&f, group)?.output()?;
        let progress = String::from_utf8(output.stderr)?;
        ensure!(output.status.success(), "{progress}");
        assert_eq!(
            progress.matches(reason).count(),
            usize::from(group == "console")
        );
        if group == "console" {
            let (_, rest) = progress
                .split_once("resource_wait  shared resource build at capacity")
                .unwrap();
            assert!(rest.contains("baseline_started  tests"));
        } else {
            assert!(progress.contains("baseline gate tests started"));
        }
    }
    Ok(())
}

#[test]
fn quiet_gate_and_provider_are_visible_while_running() -> Result<()> {
    let f = prepare("sleep 2", false)?;
    install(
        f.root.path(),
        "codex",
        &CODEX.replace("cat >/dev/null", "cat >/dev/null\nsleep 2"),
    )?;
    let mut child = execute(&f, "run")?
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let stream = child.stderr.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stream)
            .lines()
            .map_while(std::io::Result::ok)
        {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let db = rusqlite::Connection::open(f.root.path().join("state/factory.sqlite3"))?;
    let observer = f
        .runner()?
        .args(["console", "follow", "1"])
        .stdout(Stdio::piped())
        .spawn()?;
    for (query, step) in [
        (
            "SELECT count(*) FROM initial_waits",
            "baseline gate tests started",
        ),
        ("SELECT count(*) FROM attempts", "implement attempt started"),
    ] {
        let start = Instant::now();
        while db.query_row(query, [], |row| row.get::<_, u32>(0))? == 0 {
            ensure!(child.try_wait()?.is_none() && start.elapsed() < Duration::from_secs(120));
            std::thread::sleep(Duration::from_millis(10));
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while !receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))?
            .contains(step)
        {}
        let run = f.cli(&["run", "show", "1"], None)?;
        assert_eq!(run["status"], "implementing");
        assert_eq!(
            run.get("step").and_then(Value::as_str),
            step.starts_with("baseline").then_some("baseline")
        );
        assert!(child.try_wait()?.is_none());
    }
    assert!(child.wait_with_output()?.status.success());
    reader.join().unwrap();
    let output = observer.wait_with_output()?;
    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout)?.contains("Run 1  implementing (baseline)"));
    Ok(())
}

#[test]
fn unread_closed_and_broken_stderr_do_not_stop_execution() -> Result<()> {
    // Fill the pipe before exec so even the first line would block.
    let script = r"
import os, subprocess, sys
r, w = os.pipe()
if sys.argv[1] == 'full':
    os.set_blocking(w, False)
    try:
        while True: os.write(w, b'x')
    except BlockingIOError: pass
    os.set_blocking(w, True)
elif sys.argv[1] == 'broken':
    os.close(r)
subprocess.run(sys.argv[2:], stderr=w, check=True, timeout=120,
               preexec_fn=(lambda: os.close(2)) if sys.argv[1]=='closed' else None)
";
    for mode in ["broken", "closed", "full"] {
        let f = prepare("true", false)?;
        let command = execute(&f, "run")?;
        let output = Command::new("python3")
            .args(["-c", script, mode])
            .current_dir(f.root.path())
            .envs(
                command
                    .get_envs()
                    .filter_map(|(key, value)| value.map(|item| (key, item))),
            )
            .arg(command.get_program())
            .args(command.get_args())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(result["run"], 1);
        assert_eq!(
            f.cli(&["run", "show", "1"], None)?["status"],
            "awaiting_approval"
        );
    }
    Ok(())
}

#[test]
fn managed_wait_can_exceed_the_check_timeout() -> Result<()> {
    let f = prepare("true", false)?;
    let root = f.root.path();
    let path = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path)?)?;
    policy["timeout_seconds"] = json!(1);
    policy["gates"][0]["resources"] = json!(["rust-build"]);
    fs::write(path, serde_json::to_vec(&policy)?)?;
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    for issue in ["2", "3", "4"] {
        f.cli(
            &["run", "register", "--tracker", "fixture", "--issue", issue],
            None,
        )?;
    }
    db.execute(
        "INSERT INTO gate_resources SELECT 'rust-build',id FROM runs WHERE id>1",
        [],
    )?;
    let mut child = execute(&f, "run")?
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let start = Instant::now();
    while db.query_row("SELECT count(*) FROM initial_waits", [], |row| {
        row.get::<_, u32>(0)
    })? == 0
    {
        if child.try_wait()?.is_some() || start.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            child.wait()?;
            anyhow::bail!("gate never waited");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1_200));
    db.execute("DELETE FROM gate_resources WHERE run_id>1", [])?;
    let output = child.wait_with_output()?;
    let progress = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{progress}");
    assert!(progress.contains("waiting: shared resource rust-build at capacity"));
    assert!(progress.contains("resource wait ended after "));
    let duration = |name: &str| {
        db.query_row(
            "SELECT duration_ms FROM initial_steps WHERE name=?1",
            [name],
            |row| row.get::<_, i64>(0),
        )
    };
    assert!(duration("resource_acquired")? >= 1_200);
    assert!(duration("baseline_finished")? < 1_000);
    Ok(())
}

#[test]
fn resume_shows_reuse_without_replaying_the_completed_attempt() -> Result<()> {
    let f = super::resume::fixture("two", true)?;
    f.enqueue(None)?;
    super::resume::interrupt(&f, "two")?;
    let output = f.runner()?.args(["run", "resume", "1"]).output()?;
    let progress = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{progress}");
    assert!(!progress.contains("implement attempt") && !progress.contains("gate one started"));
    assert!(
        progress
            .lines()
            .any(|line| line == "run 1: gate one reused")
    );
    assert!(progress.contains("gate two passed in "));
    assert!(progress.contains("gate Metaphor completion passed in "));
    assert!(progress.contains("review attempt started"));
    Ok(())
}
