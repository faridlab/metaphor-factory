#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use metaphor_factory::{run::TaskRef, store::Store, worktree::Worktree};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const APP: &str = r"
import os, socketserver, sqlite3, sys
from http.server import SimpleHTTPRequestHandler
from pathlib import Path
mode, folder, name, port = sys.argv[1:]
assert 'DATABASE_URL' not in os.environ
assert Path.cwd().name == 'app'
assert not Path('ignored').exists()
assert Path('index.html').read_text() == 'changed'
with sqlite3.connect(Path(folder) / 'db') as db:
    if mode == 'seed':
        db.execute('CREATE TABLE seed(name TEXT)')
        db.execute('INSERT INTO seed VALUES (?)', (name,))
    else:
        assert db.execute('SELECT name FROM seed').fetchone() == (name,)
if mode == 'fail':
    print('token=secret-canary', file=sys.stderr)
    sys.exit(1)
if mode == 'seed':
    (Path(folder) / 'status').touch()
elif mode == 'stop':
    (Path(folder) / 'status').write_text(name)
else:
    # HTTPServer looks up the host name on start, which can exceed the health limit.
    socketserver.TCPServer((mode, int(port)), SimpleHTTPRequestHandler).serve_forever()
";

struct Fixture {
    root: tempfile::TempDir,
    store: Store,
    revision: String,
}

fn git(path: &Path, args: &[&str]) -> Result<String> {
    let result = Command::new("git")
        .current_dir(path)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()?;
    ensure!(result.status.success(), "git {args:?} failed");
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let path = root.path().canonicalize()?;
        let source = path.join("source");
        fs::create_dir(&source)?;
        git(&source, &["init", "-q"])?;
        fs::write(source.join("app.py"), APP)?;
        fs::write(source.join(".gitignore"), "ignored\n")?;
        git(&source, &["add", "."])?;
        git(&source, &["commit", "-qm", "Fixture"])?;
        let database = path.join("state/factory.sqlite3");
        let store = Store::open_for_write(&database)?;
        let db = Connection::open(database)?;
        let mut revision = String::new();
        for issue in 1_u32..=3 {
            let run = store.register(TaskRef::new("fixture".into(), issue.try_into()?)?)?;
            let tree = Worktree::allocate(&source, &path.join("state/worktrees"), run.id)?;
            fs::write(tree.path().join("index.html"), "changed")?;
            fs::write(tree.path().join("ignored"), "local only")?;
            git(tree.path(), &["add", "index.html"])?;
            git(tree.path(), &["commit", "-qm", "Change screen"])?;
            let tested = git(tree.path(), &["rev-parse", "HEAD"])?;
            if issue == 1 {
                revision.clone_from(&tested);
            }
            db.execute(
                "INSERT INTO attempts(id,run_id,status,role,started_at,finished_at)
                VALUES(?1,?1,'completed','review',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
                [run.id.get()],
            )?;
            db.execute("INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings)
                VALUES(?1,?1,?2,'fixture','fixture',?3,0)", params![run.id.get(),tested,tree.path().to_str()])?;
        }
        let fixture = Self {
            root,
            store,
            revision,
        };
        fixture.configure("127.0.0.1", 60, 1)?;
        Ok(fixture)
    }

    fn configure(&self, host: &str, seconds: u64, memory: u64) -> Result<()> {
        let command = |mode: &str| {
            json!([
                "/usr/bin/python3",
                "-I",
                "-B",
                "app.py",
                mode,
                "{data}",
                "{name}",
                "{port}"
            ])
        };
        fs::write(
            self.root.path().join("factory.json"),
            json!({
                "version":1,"state_dir":"state","preview":{
                    "prepare":command("seed"),"start":command(host),"stop":command("stop"),"health_path":"/",
                    "max_concurrent":2,"lifetime_seconds":seconds,"min_free_memory_bytes":memory
                }
            })
            .to_string(),
        )?;
        Ok(())
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.root.path().join("state/previews").join(id)
    }

    fn invoke(&self, args: &[&str]) -> Result<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(self.root.path())
            .env("DATABASE_URL", "secret-canary")
            .args(args)
            .output()?)
    }

    fn cli(&self, args: &[&str]) -> Result<Value> {
        let result = self.invoke(args)?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(serde_json::from_slice(&result.stdout)?)
    }

    fn gone(&self, id: &str, view: &Value) -> Result<()> {
        let start = Instant::now();
        while self.dir(id).exists() && start.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        ensure!(!self.dir(id).exists(), "preview directory was not removed");
        assert!(TcpStream::connect(view["address"].as_str().unwrap()).is_err());
        Ok(())
    }
}

#[test]
fn separate_apps_use_tested_copies_and_end_on_approval_or_stop() -> Result<()> {
    let fixture = Fixture::new()?;
    let first = fixture.cli(&["preview", "start", "1"])?;
    let second = fixture.cli(&["preview", "start", "2"])?;
    assert_eq!(first["revision"], fixture.revision);
    assert_eq!(first["healthy"], true);
    assert_ne!(first["address"], second["address"]);
    assert_ne!(first["name"], second["name"]);
    for (id, view) in [("1", &first), ("2", &second)] {
        let mut stream = TcpStream::connect(view["address"].as_str().unwrap())?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        assert!(response.ends_with("changed"));
        let db = Connection::open(fixture.dir(id).join("data/db"))?;
        let seed: String = db.query_row("SELECT name FROM seed", [], |row| row.get(0))?;
        assert_eq!(seed, view["name"]);
    }
    assert_eq!(
        fixture.cli(&["preview", "list"])?.as_array().unwrap().len(),
        2
    );
    let third = fixture.invoke(&["preview", "start", "3"])?;
    assert!(!third.status.success());
    assert!(String::from_utf8_lossy(&third.stderr).contains("limit reached"));
    let mut status = fs::File::open(fixture.dir("1").join("data/status"))?;
    fixture
        .store
        .approve("1".parse()?, fixture.revision.clone().try_into()?, "owner")?;
    fixture.gone("1", &first)?;
    let mut stopped = String::new();
    status.read_to_string(&mut stopped)?;
    assert_eq!(stopped, first["name"]);
    fixture.cli(&["preview", "stop", "2"])?;
    fixture.gone("2", &second)
}

#[test]
fn failed_and_public_listeners_and_low_memory_leave_no_app() -> Result<()> {
    let fixture = Fixture::new()?;
    for (host, memory) in [("fail", 1), ("0.0.0.0", 1), ("127.0.0.1", u64::MAX)] {
        fixture.configure(host, 60, memory)?;
        // The preview frees its port before the app binds it. A connection of
        // another test can take the port in between.
        let taken = b"Address already in use";
        let mut result = fixture.invoke(&["preview", "start", "1"])?;
        for _ in 0..3 {
            if !result.stderr.windows(taken.len()).any(|part| part == taken) {
                break;
            }
            result = fixture.invoke(&["preview", "start", "1"])?;
        }
        assert!(!result.status.success());
        assert!(!fixture.dir("1").exists());
        assert!(result.stderr.len() < 4096);
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!error.contains("secret-canary"));
        let expected = match host {
            "fail" => "[redacted]",
            "0.0.0.0" => "loopback",
            _ => "memory",
        };
        assert!(error.contains(expected), "{error}");
    }
    Ok(())
}

#[test]
fn expired_preview_ends_without_a_second_command() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.configure("127.0.0.1", 4, 1)?;
    let view = fixture.cli(&["preview", "start", "1"])?;
    fixture.gone("1", &view)
}

#[test]
fn newer_head_marks_preview_outdated() -> Result<()> {
    let fixture = Fixture::new()?;
    let server = super::Server::configured(&fixture.root.path().join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    let page = || server.request("GET", "/runs/1", &cookie);
    assert!(page()?.contains("preview start 1"));
    assert!(!fixture.dir("1").exists());
    let view = fixture.cli(&["preview", "start", "1"])?;
    let link = format!("href=\"http://{}/\"", view["address"].as_str().unwrap());
    assert!(page()?.contains(&link));
    git(
        &fixture.root.path().join("state/worktrees/run-1"),
        &["commit", "--allow-empty", "-qm", "Later"],
    )?;
    let listed = fixture.cli(&["preview", "list"])?;
    assert_eq!(listed[0]["state"], "outdated");
    assert_eq!(listed[0]["revision"], fixture.revision);
    let stale = page()?;
    assert!(stale.contains("outdated"));
    assert!(!stale.contains(&link));
    fixture.cli(&["preview", "stop", "1"])?;
    fixture.gone("1", &view)
}

#[test]
fn recover_after_supervisor_crash() -> Result<()> {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let fixture = Fixture::new()?;
    let view = fixture.cli(&["preview", "start", "1"])?;
    let record: Value = serde_json::from_slice(&fs::read(fixture.dir("1").join("record.json"))?)?;
    kill(
        Pid::from_raw(record["supervisor"].as_i64().unwrap().try_into()?),
        Signal::SIGKILL,
    )?;
    fixture.cli(&["run", "recover", "1", "--confirmed-stopped"])?;
    fixture.gone("1", &view)
}

#[test]
fn absent_settings_preserve_audit_and_do_not_allocate_state() -> Result<()> {
    let fixture = Fixture::new()?;
    let before = fixture.cli(&["run", "audit", "1"])?;
    let root = fixture.root.path();
    fs::write(
        root.join("policy.json"),
        r#"{"version":1,"attempts":1,"timeout_seconds":5,
        "write_paths":["src"],"gates":[{"name":"check","operation":{"kind":"native","program":"unused","args":["original"]}}]}"#,
    )?;
    fs::write(root.join("task.md"), "Check the local change")?;
    let plan = ["plan", "--policy", "policy.json", "--root", "source"];
    let prompt = [
        "prompt",
        "preview",
        "--role",
        "review",
        "--policy",
        "policy.json",
        "--task",
        "task.md",
        "--root",
        "source",
        "--revision",
        "HEAD",
    ];
    let original = fixture.invoke(&prompt)?;
    ensure!(
        original.status.success(),
        "{}",
        String::from_utf8_lossy(&original.stderr)
    );
    let expected = fixture.cli(&plan)?;
    fs::write(
        fixture.root.path().join("factory.json"),
        r#"{"version":1,"state_dir":"state"}"#,
    )?;
    assert!(!fixture.invoke(&["preview", "start", "1"])?.status.success());
    assert_eq!(fixture.cli(&["preview", "list"])?, json!([]));
    assert_eq!(fixture.cli(&["run", "audit", "1"])?, before);
    assert_eq!(fixture.cli(&plan)?, expected);
    assert_eq!(fixture.invoke(&prompt)?.stdout, original.stdout);
    assert!(!fixture.dir("1").parent().unwrap().exists());
    Ok(())
}

#[test]
fn superseded_review_cannot_start_or_link_another_preview() -> Result<()> {
    let fixture = Fixture::new()?;
    let view = fixture.cli(&["preview", "start", "1"])?;
    let db = Connection::open(fixture.root.path().join("state/factory.sqlite3"))?;
    db.execute(
        "INSERT INTO run_coordination(run_id,predecessor) VALUES(2,1)",
        [],
    )?;
    assert_eq!(
        fixture.cli(&["run", "show", "1"])?["preview"]["state"],
        "outdated"
    );
    fixture.cli(&["preview", "stop", "1"])?;
    fixture.gone("1", &view)?;
    assert!(!fixture.invoke(&["preview", "start", "1"])?.status.success());
    Ok(())
}

#[test]
fn rejecting_a_review_finding_stops_the_preview() -> Result<()> {
    let fixture = Fixture::new()?;
    let db = Connection::open(fixture.root.path().join("state/factory.sqlite3"))?;
    db.execute_batch("UPDATE reviews SET findings=1 WHERE run_id=1;
        INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
        VALUES(1,'sample','major','test',1,'sample','scenario','fix');")?;
    let view = fixture.cli(&["preview", "start", "1"])?;
    fixture.cli(&[
        "run",
        "finding",
        "reject",
        "1",
        "sample",
        "--revision",
        &fixture.revision,
        "--operator",
        "owner",
        "--reason",
        "inapplicable",
    ])?;
    fixture.gone("1", &view)
}
