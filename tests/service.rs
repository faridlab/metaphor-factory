#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU16, Ordering::Relaxed};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use metaphor_factory::store::Store;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_metaphor-factory");

struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Factory {
    root: tempfile::TempDir,
    // Zero until the service reports the port that the system chose.
    port: AtomicU16,
}

impl Drop for Factory {
    fn drop(&mut self) {
        let _ = self.command(&["service", "stop"]).output();
    }
}

fn success(output: &Output) -> Result<Value> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn wait_until(mut ready: impl FnMut() -> Result<bool>) -> Result<()> {
    let start = Instant::now();
    while !ready()? {
        ensure!(start.elapsed() < Duration::from_secs(12), "timed out");
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

impl Factory {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        fs::write(
            root.path().join("factory.json"),
            r#"{"version":1,"state_dir":"state"}"#,
        )?;
        Ok(Self {
            root,
            port: AtomicU16::new(0),
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(self.root.path())
            .args(["--config", "./factory.json"])
            .args(args);
        cmd
    }

    fn cli(&self, args: &[&str]) -> Result<Value> {
        success(&self.command(args).output()?)
    }

    fn service(&self, action: &str) -> Result<Value> {
        self.cli(&["service", action])
    }

    fn start(&self) -> Result<Value> {
        let reply = self.cli(&[
            "service",
            "start",
            "--port",
            &self.port.load(Relaxed).to_string(),
        ])?;
        let port = u16::deserialize(&self.read("service.json")?["port"])?;
        self.port.store(port, Relaxed);
        Ok(reply)
    }

    fn console(&self) -> Result<Owned> {
        let mut child = Owned(
            self.command(&["console", "serve"])
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let mut line = String::new();
        BufReader::new(child.0.stdout.take().unwrap()).read_line(&mut line)?;
        ensure!(line.starts_with("http://"));
        Ok(child)
    }

    fn file(&self, name: &str) -> std::path::PathBuf {
        self.root.path().join("state").join(name)
    }

    fn read(&self, name: &str) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(self.file(name))?)?)
    }

    fn request(&self, method: &str, path: &str, cookie: &str) -> Result<String> {
        let host = format!("127.0.0.1:{}", self.port.load(Relaxed));
        let mut stream = TcpStream::connect(&host)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{cookie}\r\n"
        )?;
        let mut body = Vec::new();
        stream.read_to_end(&mut body)?;
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    fn exchange(&self, reply: &Value, status: u16) -> Result<String> {
        let path = reply["link"]
            .as_str()
            .unwrap()
            .strip_prefix("http://127.0.0.1:")
            .unwrap();
        let path = &path[path.find('/').unwrap()..];
        let (prefix, token) = path.split_once("/app/?token=").unwrap();
        assert!(prefix.starts_with("/console-"));
        let response = self.request("GET", path, "")?;
        ensure!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{response}"
        );
        assert!(!response.contains(token));
        if status == 303 {
            assert!(response.contains(&format!("Location: {prefix}/app/\r\n")));
            let cookie = response
                .split_once("Set-Cookie: ")
                .unwrap()
                .1
                .split(';')
                .next()
                .unwrap();
            return Ok(format!("Cookie: {cookie}\r\n"));
        }
        assert!(!response.contains("Set-Cookie"));
        Ok(String::new())
    }

    fn page(&self, path: &str, cookie: &str) -> Result<String> {
        let record = self.read("service.json")?;
        self.request(
            "GET",
            &format!("{}{path}", record["prefix"].as_str().unwrap()),
            cookie,
        )
    }
}

#[test]
fn starts_once_returns_through_pipes_and_exchanges_fresh_links() -> Result<()> {
    let factory = Factory::new()?;
    let first = factory.start()?;
    assert_eq!(first["already_running"], false);
    let initial = factory.read("service.json")?;
    let second = factory.start()?;
    assert_eq!(second["already_running"], true);
    assert_eq!(factory.read("service.json")?, initial);
    assert_ne!(first["link"], second["link"]);
    let status = factory.service("status")?;
    assert_eq!(status["port"], factory.port.load(Relaxed));
    assert_eq!(status["restart_needed"], false);
    assert!(status.get("link").is_none());
    assert!(
        !status
            .to_string()
            .contains(initial["prefix"].as_str().unwrap())
    );
    assert!(!factory.file("factory.sqlite3").exists());
    assert_eq!(
        fs::metadata(factory.file(""))?.permissions().mode() & 0o777,
        0o700
    );
    let token = second["link"].as_str().unwrap().split_once('=').unwrap().1;
    assert!(!status.to_string().contains(token));
    for name in [
        "service.lock",
        "service.json",
        "service.sign-in",
        "service.log",
    ] {
        let path = factory.file(name);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert!(!fs::read_to_string(path)?.contains(token));
    }
    factory.exchange(&first, 403)?;
    let original = factory.exchange(&second, 303)?;
    let cookie = original.trim().split_once('=').unwrap().1;
    for text in [
        status.to_string(),
        initial.to_string(),
        fs::read_to_string(factory.file("service.log"))?,
    ] {
        assert!(!text.contains(cookie) && !text.contains(token));
    }
    factory.exchange(&second, 403)?;
    for _ in 0..2 {
        factory.exchange(&factory.service("link")?, 303)?;
    }
    assert!(
        factory
            .page("/app/", &original)?
            .starts_with("HTTP/1.1 200 ")
    );
    let expired = factory.service("link")?;
    let mut file = factory.read("service.sign-in")?;
    file["expires_at"] = json!(0);
    fs::write(factory.file("service.sign-in"), file.to_string())?;
    factory.exchange(&expired, 403)?;
    let other = factory
        .command(&["service", "start", "--port", "1"])
        .output()?;
    assert!(!other.status.success());
    assert!(
        String::from_utf8_lossy(&other.stderr).contains(&factory.port.load(Relaxed).to_string())
    );
    for _ in 0..2 {
        assert_eq!(factory.service("stop")?, json!({"running":false}));
    }
    for name in ["service.json", "service.sign-in", "service.stop"] {
        assert!(!factory.file(name).exists());
    }
    let absent = factory.command(&["service", "link"]).output()?;
    assert!(!absent.status.success());
    assert!(String::from_utf8_lossy(&absent.stderr).contains("service start"));
    Ok(())
}

#[test]
fn crash_and_stale_files_cannot_control_another_instance() -> Result<()> {
    let factory = Factory::new()?;
    let mut child = Owned(
        factory
            .command(&[
                "service",
                "run",
                "--port",
                &factory.port.load(Relaxed).to_string(),
            ])
            .stdout(Stdio::null())
            .spawn()?,
    );
    wait_until(|| Ok(factory.file("service.json").exists()))?;
    let old = factory.service("link")?;
    let mut record = factory.read("service.json")?;
    child.0.kill()?;
    child.0.wait()?;
    assert_eq!(factory.service("status")?["running"], false);
    let mut foreign = factory.console()?;
    record["pid"] = json!(foreign.0.id());
    fs::write(factory.file("service.json"), record.to_string())?;
    assert_eq!(factory.service("status")?["running"], false);
    assert_eq!(factory.service("stop")?["running"], false);
    assert!(foreign.0.try_wait()?.is_none());
    let stale = record["instance"].as_str().unwrap();
    fs::write(factory.file("service.stop"), stale)?;
    let current = factory.start()?;
    assert_ne!(factory.read("service.json")?["instance"], stale);
    assert!(!factory.file("service.stop").exists());
    fs::write(factory.file("service.stop"), stale)?;
    std::thread::sleep(Duration::from_millis(350));
    factory.exchange(&old, 403)?;
    factory.exchange(&current, 303)?;
    Ok(())
}

#[test]
fn foreground_ends_cleanly_on_signals_and_never_prints_a_link() -> Result<()> {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let factory = Factory::new()?;
    for signal in [Signal::SIGTERM, Signal::SIGINT] {
        let mut child = Owned(
            factory
                .command(&[
                    "service",
                    "run",
                    "--port",
                    &factory.port.load(Relaxed).to_string(),
                ])
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let mut line = String::new();
        BufReader::new(child.0.stdout.take().unwrap()).read_line(&mut line)?;
        let ready: Value = serde_json::from_str(&line)?;
        assert_eq!(ready["running"], true);
        assert!(ready.get("link").is_none());
        let duplicate = factory.service("run")?;
        assert_eq!(duplicate["already_running"], true);
        assert!(duplicate.get("link").is_none());
        kill(Pid::from_raw(i32::try_from(child.0.id())?), signal)?;
        wait_until(|| Ok(child.0.try_wait()?.is_some()))?;
        assert!(child.0.wait()?.success());
        assert!(!factory.file("service.json").exists());
    }
    Ok(())
}

#[test]
fn sign_in_refuses_links_oversized_records_and_other_instances() -> Result<()> {
    let factory = Factory::new()?;
    let reply = factory.start()?;
    let file = factory.file("service.sign-in");
    let saved = factory.root.path().join("original");
    fs::rename(&file, &saved)?;
    std::os::unix::fs::symlink(&saved, &file)?;
    factory.exchange(&reply, 403)?;
    assert!(file.is_symlink());
    fs::remove_file(&file)?;
    let valid = fs::read_to_string(&saved)?;
    fs::write(&file, format!("{valid}{}", " ".repeat(9000)))?;
    factory.exchange(&reply, 403)?;
    let mut record: Value = serde_json::from_str(&valid)?;
    record["instance"] = json!("a".repeat(64));
    fs::write(&file, record.to_string())?;
    factory.exchange(&reply, 403)?;
    factory.exchange(&factory.service("link")?, 303)?;
    Ok(())
}

#[test]
fn concurrent_sign_ins_consume_one_token() -> Result<()> {
    let factory = Factory::new()?;
    let reply = factory.start()?;
    let path = reply["link"]
        .as_str()
        .unwrap()
        .strip_prefix(&format!("http://127.0.0.1:{}", factory.port.load(Relaxed)))
        .unwrap();
    let request = || factory.request("GET", path, "");
    let (first, second) = std::thread::scope(|scope| {
        let other = scope.spawn(request);
        (request(), other.join().unwrap())
    });
    let responses = [first?, second?];
    assert_eq!(
        responses
            .iter()
            .filter(|r| r.contains("Set-Cookie:"))
            .count(),
        1
    );
    assert_eq!(
        responses
            .iter()
            .filter(|r| r.starts_with("HTTP/1.1 403 "))
            .count(),
        1
    );
    Ok(())
}

#[test]
fn concurrent_starts_share_a_listener() -> Result<()> {
    let factory = Factory::new()?;
    let (first, second) = std::thread::scope(|scope| {
        let other = scope.spawn(|| factory.start());
        (factory.start(), other.join().unwrap())
    });
    let replies = [first?, second?];
    assert_ne!(replies[0]["already_running"], replies[1]["already_running"]);
    assert!(replies.iter().all(|v| v["running"] == true));
    assert_eq!(
        factory.service("status")?["port"],
        factory.port.load(Relaxed)
    );
    Ok(())
}

#[test]
fn busy_port_reports_recovery_and_releases_the_lease() -> Result<()> {
    let factory = Factory::new()?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    factory.port.store(listener.local_addr()?.port(), Relaxed);
    let busy = factory
        .command(&[
            "service",
            "start",
            "--port",
            &factory.port.load(Relaxed).to_string(),
        ])
        .output()?;
    assert!(!busy.status.success());
    let error = String::from_utf8_lossy(&busy.stderr);
    assert!(
        error.contains("--port") && error.contains(&factory.port.load(Relaxed).to_string()),
        "{error}"
    );
    assert_eq!(factory.service("status")?["running"], false);
    drop(listener);
    factory.start()?;
    Ok(())
}

fn seed(factory: &Factory) -> Result<()> {
    let path = factory.file("factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    rusqlite::Connection::open(path)?.execute_batch(
        "INSERT INTO runs VALUES(1,'demo',11,'registered');
         INSERT INTO queue_entries(run_id,issue_id,request) VALUES(1,'a','{}');",
    )?;
    Ok(())
}

fn hashes(dir: &std::path::Path) -> Result<BTreeMap<std::path::PathBuf, Vec<u8>>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(hashes(&path)?);
        } else {
            files.insert(path.clone(), Sha256::digest(fs::read(path)?).to_vec());
        }
    }
    Ok(files)
}

#[test]
fn authenticated_reads_match_the_terminal_and_leave_no_writes() -> Result<()> {
    let factory = Factory::new()?;
    seed(&factory)?;
    let cookie = factory.exchange(&factory.start()?, 303)?;
    let before = hashes(&factory.file(""))?;
    for (path, query) in [
        ("decisions", "decisions"),
        ("now", "now"),
        ("work", "work"),
        ("runs/1", "run 1"),
    ] {
        let mut args = vec!["console", "data"];
        args.extend(query.split_whitespace());
        let mut expected = factory.cli(&args)?;
        let response = factory.page(&format!("/api/v1/{path}"), &cookie)?;
        let mut actual: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1)?;
        expected["read_at"] = Value::Null;
        actual["read_at"] = Value::Null;
        assert_eq!(actual, expected);
    }
    for path in [
        "/",
        "/queue",
        "/now",
        "/work",
        "/runs",
        "/runs/1",
        "/projects",
        "/limits",
        "/agents",
        "/workflows",
        "/app/",
        "/app/app.js",
        "/app/app.css",
        "/app/app.woff2",
        "/app/licenses.md",
    ] {
        assert!(
            factory.page(path, &cookie)?.starts_with("HTTP/1.1 200 "),
            "{path}"
        );
    }
    let record = factory.read("service.json")?;
    for method in ["POST", "PUT", "DELETE"] {
        let path = format!("{}/api/v1/now", record["prefix"].as_str().unwrap());
        assert!(
            factory
                .request(method, &path, &cookie)?
                .starts_with("HTTP/1.1 405 ")
        );
    }
    assert_eq!(hashes(&factory.file(""))?, before);
    Ok(())
}

#[test]
fn run_cost_uses_the_spending_precision() -> Result<()> {
    let factory = Factory::new()?;
    seed(&factory)?;
    rusqlite::Connection::open(factory.file("factory.sqlite3"))?.execute_batch(
        "INSERT INTO attempts(id,run_id,status,role,started_at,finished_at) VALUES
            (1,1,'completed','plan',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
            (2,1,'completed','implement',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
        INSERT INTO attempt_usage(attempt_id,project,source,cost_usd,cost_source)
            VALUES(1,'sample','reported',0.1,'estimated'),(2,'sample','reported',0.2,'estimated');",
    )?;
    let answer = factory.cli(&["console", "data", "run", "1"])?;
    assert_eq!(answer["data"]["run"]["cost"]["usd"], json!(0.3));
    Ok(())
}

#[test]
fn upgrade_reports_both_restart_commands() -> Result<()> {
    let factory = Factory::new()?;
    seed(&factory)?;
    let cookie = factory.exchange(&factory.start()?, 303)?;
    rusqlite::Connection::open(factory.file("factory.sqlite3"))?.pragma_update(
        None,
        "user_version",
        50000,
    )?;
    for path in ["/", "/api/v1/now"] {
        let response = factory.page(path, &cookie)?;
        assert!(
            response.contains("service stop") && response.contains("service start"),
            "{response}"
        );
        if path.starts_with("/api/") {
            assert!(response.contains("newer_records"));
        }
    }
    let mut record = factory.read("service.json")?;
    for key in ["version", "schema_version"] {
        let original = record[key].take();
        record[key] = if key == "version" {
            json!("0.0.1")
        } else {
            json!(0)
        };
        fs::write(factory.file("service.json"), record.to_string())?;
        for answer in [factory.service("status")?, factory.start()?] {
            assert_eq!(answer["restart_needed"], true);
            let steps = answer["next_step"].to_string();
            assert!(steps.contains("service stop") && steps.contains("service start"));
        }
        record[key] = original;
    }
    Ok(())
}

#[test]
fn safety_stop_ends_only_the_temporary_console() -> Result<()> {
    let factory = Factory::new()?;
    seed(&factory)?;
    let cookie = factory.exchange(&factory.start()?, 303)?;
    let mut console = factory.console()?;
    factory.cli(&["stop", "--all", "--reason", "maintenance"])?;
    wait_until(|| Ok(console.0.try_wait()?.is_some()))?;
    assert!(console.0.wait()?.success());
    assert!(factory.page("/queue", &cookie)?.contains("Queue stopped"));
    assert!(
        factory
            .page("/api/v1/now", &cookie)?
            .contains("\"code\":\"stopped\"")
    );
    Ok(())
}

#[test]
fn stopped_queue_is_visible_even_without_records() -> Result<()> {
    let factory = Factory::new()?;
    let cookie = factory.exchange(&factory.start()?, 303)?;
    metaphor_factory::safety::stop(&factory.file(""), "maintenance")?;
    for path in ["/now", "/api/v1/now"] {
        assert!(factory.page(path, &cookie)?.contains("Queue stopped"));
    }
    assert!(!factory.file("factory.sqlite3").exists());
    Ok(())
}

#[test]
fn start_files_preserve_arguments_and_reject_controls() -> Result<()> {
    use metaphor_factory::service::{System, start_file};
    use std::path::Path;
    let program = Path::new("/tools/$factory %");
    let config = Path::new(r#"/sample/a & <"b">%$\'c"#);
    let state = Path::new("/sample/state");
    let plist = start_file(System::Launchd, program, config, state, 7420)?;
    assert_eq!(
        plist,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>metaphor-factory</string>
  <key>ProgramArguments</key>
  <array>
    <string>/tools/$factory %</string>
    <string>--config</string>
    <string>/sample/a &amp; &lt;&quot;b&quot;&gt;%$\&apos;c</string>
    <string>service</string>
    <string>run</string>
    <string>--port</string>
    <string>7420</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>15</integer>
  <key>Umask</key><integer>63</integer>
  <key>StandardErrorPath</key><string>/sample/state/service.log</string>
</dict>
</plist>
"#
    );
    let unit = start_file(System::Systemd, program, config, state, 7420)?;
    assert_eq!(
        unit,
        r#"[Unit]
Description=Metaphor Factory local service

[Service]
ExecStart="/tools/$factory %%" --config "/sample/a & <\"b\">%%$$\\'c" service run --port 7420
Restart=on-failure
RestartSec=15

[Install]
WantedBy=default.target
"#
    );
    let factory = Factory::new()?;
    for (system, name) in [(System::Launchd, "launchd"), (System::Systemd, "systemd")] {
        assert!(start_file(system, program, Path::new("/bad\npath"), state, 7420).is_err());
        let output = factory
            .command(&["service", "file", "--system", name])
            .output()?;
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("service status"));
        assert!(!factory.file("").exists());
        if name == "launchd" {
            let path = factory.root.path().join("output.plist");
            fs::write(&path, output.stdout)?;
            match Command::new("plutil").arg("-lint").arg(path).output() {
                Ok(result) => assert!(result.status.success(), "{result:?}"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}
