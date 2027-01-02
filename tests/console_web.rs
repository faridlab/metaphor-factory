#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use metaphor_factory::{safety, store::Store};
use rusqlite::Connection;
use serde_json::json;

#[path = "console_web/approval.rs"]
mod approval;
#[path = "console_web/data.rs"]
mod data;
#[path = "console_web/graph.rs"]
mod graph;
#[path = "console_web/now.rs"]
mod now;
#[path = "console_web/preview.rs"]
mod preview;
#[path = "console_web/work.rs"]
mod work;

const HOSTILE: &str = "\"'><script>alert(1)</script>&\u{202e}";
const ESCAPED: &str = "&quot;&#39;&gt;&lt;script&gt;alert(1)&lt;/script&gt;&amp;";

struct Server {
    child: Child,
    addr: SocketAddr,
    login: String,
    scope: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(root: &Path) -> Result<Self> {
        Self::with_args(root, &[])
    }

    fn with_args(root: &Path, args: &[&str]) -> Result<Self> {
        let config = root.join("factory.json");
        fs::write(&config, json!({
            "version":1, "state_dir":"state",
            "workspaces":{(HOSTILE):{"root":HOSTILE,"source":"git","environments":{(HOSTILE):{}}}}
        }).to_string())?;
        Self::configured(&config, args)
    }

    fn configured(config: &Path, args: &[&str]) -> Result<Self> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .arg("--config")
            .arg(config)
            .args(["console", "serve"])
            .args(args)
            .stdout(Stdio::piped())
            .spawn()?;
        let mut url = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut url)?;
        let (host, login) = url
            .trim()
            .strip_prefix("http://")
            .and_then(|s| s.split_once('/'))
            .ok_or_else(|| anyhow::anyhow!("expected a local console URL"))?;
        let addr: SocketAddr = host.parse()?;
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        assert_ne!(addr.port(), 0);
        let (scope, query) = login.split_once('?').unwrap();
        assert!(scope.ends_with('/') && scope.len() > 1);
        Ok(Self {
            scope: format!("/{}", scope.trim_end_matches('/')),
            child,
            addr,
            login: format!("/?{query}"),
        })
    }

    fn connect(&self) -> Result<TcpStream> {
        let socket = TcpStream::connect(self.addr)?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        Ok(socket)
    }

    fn request(&self, method: &str, path: &str, headers: &str) -> Result<String> {
        let mut socket = self.connect()?;
        let request = format!(
            "{method} {}{path} HTTP/1.1\r\nHost: {}\r\n{headers}\r\n",
            self.scope, self.addr
        );
        socket.write_all(request.as_bytes())?;
        let mut response = String::new();
        socket.read_to_string(&mut response)?;
        Ok(response)
    }

    fn cookie(&self) -> Result<String> {
        let response = self.request("GET", &self.login, "")?;
        ensure!(response.starts_with("HTTP/1.1 303 "));
        assert!(response.contains(&format!("\r\nLocation: {}/\r\n", self.scope)));
        assert!(response.contains(&format!("Path={}/;", self.scope)));
        assert!(response.contains("HttpOnly") && response.contains("SameSite=Strict"));
        let cookie = response
            .lines()
            .find_map(|line| line.strip_prefix("Set-Cookie: "))
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert!(!response.contains(self.login.split_once('=').unwrap().1));
        Ok(format!("Cookie: {cookie}\r\n"))
    }
}

#[test]
fn only_local_authenticated_reads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let server = Server::start(dir.path())?;
    let mut wrong = server.login.clone();
    let last = wrong.pop().unwrap();
    wrong.push(if last == '0' { '1' } else { '0' });
    for (path, headers) in [
        ("/", ""),
        (&wrong, ""),
        (&server.login, "Origin: https://example.org\r\n"),
        (&server.login, "Sec-Fetch-Site: cross-site\r\n"),
        (&server.login, "Sec-Fetch-Site: same-site\r\n"),
        (&server.login, "Host: example.org\r\n"),
    ] {
        assert!(!server.request("GET", path, headers)?.contains("Set-Cookie"));
    }
    let cookie = server.cookie()?;
    for path in ["/", &server.login] {
        assert!(
            server
                .request("GET", path, "")?
                .starts_with("HTTP/1.1 403 ")
        );
    }
    let mut bad_cookie = cookie.clone();
    let index = bad_cookie.len() - 3;
    let replacement = if bad_cookie.as_bytes()[index] == b'0' {
        "1"
    } else {
        "0"
    };
    bad_cookie.replace_range(index..=index, replacement);
    for extra in [
        "Origin: null\r\n",
        "origin: http://127.0.0.1:1\r\n",
        "Sec-Fetch-Site: cross-site\r\n",
    ] {
        assert!(
            server
                .request("GET", "/", &format!("{cookie}{extra}"))?
                .starts_with("HTTP/1.1 403 ")
        );
    }
    assert!(
        server
            .request("GET", "/", &bad_cookie)?
            .starts_with("HTTP/1.1 403 ")
    );
    let mut socket = server.connect()?;
    write!(
        socket,
        "GET {}/ HTTP/1.1\r\nHost: localhost:{}\r\n{cookie}\r\n",
        server.scope,
        server.addr.port()
    )?;
    let mut response = String::new();
    socket.read_to_string(&mut response)?;
    assert!(response.starts_with("HTTP/1.1 403 "));
    for path in [
        "/../factory.json",
        "/%2e%2e/state",
        "/runs/1/../../",
        "/runs/-1",
        "/runs/1?after=-1",
    ] {
        assert!(
            server
                .request("GET", path, &cookie)?
                .starts_with("HTTP/1.1 4")
        );
    }
    assert!(
        server
            .request("POST", "/", &cookie)?
            .starts_with("HTTP/1.1 405 ")
    );
    let same = format!(
        "Origin: http://{}\r\nSec-Fetch-Site: same-origin\r\n{cookie}",
        server.addr
    );
    let head = server.request("HEAD", "/", &same)?;
    assert!(head.starts_with("HTTP/1.1 200 ") && head.ends_with("\r\n\r\n"));
    for header in [
        "default-src 'none'",
        "frame-ancestors 'none'",
        "nosniff",
        "no-referrer",
        "no-store",
        "X-Frame-Options: DENY",
        "Connection: close",
    ] {
        assert!(head.contains(header), "{header}");
    }
    assert!(!dir.path().join("state").exists());
    Ok(())
}

#[test]
fn limits_request_size_count_and_time() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let server = Server::start(dir.path())?;
    let mut many = String::new();
    for index in 0..40 {
        use std::fmt::Write as _;
        write!(many, "X-{index}: a\r\n")?;
    }
    for headers in [
        many,
        format!("X: {}\r\n", "a".repeat(2100)),
        "Transfer-Encoding: chunked\r\n".into(),
        "Host : invalid\r\n".into(),
    ] {
        assert!(
            server
                .request("GET", "/", &headers)?
                .starts_with("HTTP/1.1 400 ")
        );
    }
    // Fill the entire buffer without a terminator or any overlong line.
    let mut oversized = String::from("GET / HTTP/1.1\r\n");
    for index in 0..8 {
        use std::fmt::Write as _;
        write!(oversized, "X-{index}: {}\r\n", "a".repeat(1000))?;
    }
    oversized.push_str(&"a".repeat(8192 - oversized.len()));
    let mut full = server.connect()?;
    full.write_all(oversized.as_bytes())?;
    let mut error = String::new();
    full.read_to_string(&mut error)?;
    assert!(error.starts_with("HTTP/1.1 400 "));
    let mut socket = server.connect()?;
    socket.write_all(b"GET / HTTP/1.1\r\nHost: ")?;
    let mut response = String::new();
    socket.read_to_string(&mut response)?;
    assert!(response.starts_with("HTTP/1.1 408 "));
    Ok(())
}

fn seed(path: &Path) -> Result<Connection> {
    drop(Store::open_for_write(path)?);
    let db = Connection::open(path)?;
    db.execute_batch("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<1000)
        INSERT INTO runs SELECT n,'demo',n,CASE n WHEN 1 THEN 'awaiting_approval'
          WHEN 2 THEN 'implementing' WHEN 3 THEN 'failed' ELSE 'registered' END FROM ids;
        INSERT INTO attempts(id,run_id,status,role,finished_at) VALUES(1,1,'completed','review',CURRENT_TIMESTAMP);")?;
    for sql in [
        "INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings)
            VALUES(1,1,?1,?1,?1,'private-worktree',2)",
        "INSERT INTO attempt_models VALUES(1,?1,?1,?1,?1,?1,?1)",
        "INSERT INTO attempt_usage(attempt_id,project,source,input_tokens) VALUES(1,?1,'reported',12345)",
        "INSERT INTO gate_baselines(run_id,name,revision,outcome) VALUES(1,?1,?1,'failed')",
        "INSERT INTO attempt_events(id,attempt_id,name,observed_at) VALUES(1,1,?1,?1)",
        "INSERT INTO event_details(event_id,summary) VALUES(1,?1)",
        "INSERT INTO run_controls(run_id,workspace,project) VALUES(1,?1,?1)",
        "INSERT INTO queue_entries(run_id,issue_id,request,hold_reason) VALUES(3,'demo','{}',?1)",
        "INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
            VALUES(1,'sample','major',?1,1,?1,?1,?1)",
    ] {
        db.execute(sql,[HOSTILE])?;
    }
    db.execute("INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
        VALUES(1,'hidden-finding','major','test',1,?1,'private-scenario','private-fix')",
        [format!("Missing timeout in ghp_{}", "x".repeat(20))])?;
    Ok(db)
}

#[test]
fn run_views_note_legacy_provider_coverage_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    let db = Connection::open(&path)?;
    db.execute_batch(
        "INSERT INTO runs VALUES(1,'fixture',1,'approved');
         INSERT INTO attempts(id,run_id,status,role) VALUES(1,1,'completed','review'),(2,1,'completed','review');
         INSERT INTO approvals(run_id,attempt_id,revision,policy,operator)
            SELECT 1,id,'rev','policy','owner' FROM attempts;",
    )?;
    let server = Server::start(dir.path())?;
    let cookie = server.cookie()?;
    let check = |count: usize| -> Result<()> {
        let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .args(["console", "show", "1"])
            .output()?;
        ensure!(output.status.success());
        for view in [
            String::from_utf8(output.stdout)?,
            server.request("GET", "/runs/1", &cookie)?,
        ] {
            assert_eq!(
                view.matches("approval proof does not cover providers")
                    .count(),
                count
            );
        }
        Ok(())
    };
    check(0)?;
    db.execute_batch(r#"INSERT INTO approval_proofs(run_id,attempt_id,method,statement)
        SELECT 1,id,'terminal','{"purpose":"metaphor-factory approval","version":1,"operation":"approve-run","run":1,"attempt":'||id||',"issue":null,"revision":"rev","policy":"policy","accepted_findings":[],"skipped_gates":[],"operator":"owner","method":"terminal","key":null,"signed_at":123}' FROM attempts;"#)?;
    check(1)
}

#[test]
fn stops_match_across_cli_and_web_views() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    let db = Connection::open(&path)?;
    let cases = [
        (1, "failed", "outside_paths"),
        (2, "gate_held", "gate"),
        (3, "failed", "provider"),
        (4, "gate_held", "secret"),
        (5, "tracker_held", "tracker"),
    ];
    for (id, status, code) in cases {
        db.execute(
            "INSERT INTO runs(id,tracker,issue,status) VALUES(?1,'demo',?1,?2)",
            (id, status),
        )?;
        db.execute(
            "INSERT INTO queue_entries(run_id,issue_id,request) VALUES(?1,?2,'{}')",
            (id, format!("item-{id}")),
        )?;
        db.execute(
            "INSERT INTO run_stops(run_id,code,reason) VALUES(?1,?2,?3)",
            (id, code, format!("Run {id} stopped.")),
        )?;
    }
    let checkout = dir.path().join("state/worktrees/run-1");
    fs::create_dir_all(&checkout)?;
    let server = Server::start(dir.path())?;
    let cookie = server.cookie()?;
    let history = server.request("GET", "/runs", &cookie)?;
    let cli = |args: &[&str]| -> Result<String> {
        let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let rows: Vec<serde_json::Value> = serde_json::from_str(&cli(&["queue", "list"])?)?;
    assert_eq!(rows.len(), cases.len());
    for ((id, status, code), row) in cases.into_iter().zip(rows) {
        let number = id.to_string();
        let show: serde_json::Value = serde_json::from_str(&cli(&["run", "show", &number])?)?;
        let audit: serde_json::Value = serde_json::from_str(&cli(&["run", "audit", &number])?)?;
        assert_eq!(show["status"], status);
        assert_eq!(show["stop"], audit["stop"]);
        assert_eq!(show["stop"], row["stop"]);
        assert_eq!(show["stop"]["code"], code);
        assert_eq!(show["stop"]["worktree"].is_string(), id == 1);
        let note = format!("[{code}] Run {id} stopped.");
        assert!(history.contains(&note));
        assert!(
            server
                .request("GET", &format!("/runs/{id}"), &cookie)?
                .contains(&note)
        );
        for view in ["show", "follow"] {
            assert_eq!(cli(&["console", view, &number])?.matches(&note).count(), 1);
        }
    }
    let refused = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(dir.path())
        .args(["console", "patch", "1"])
        .output()?;
    let error = String::from_utf8(refused.stderr)?;
    assert!(error.contains("not committed") && error.contains("worktrees/run-1"));
    Ok(())
}

#[test]
fn renders_committed_evidence_without_touching_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let path = state.join("factory.sqlite3");
    let db = seed(&path)?;
    let artifacts = state.join("artifacts/run-1");
    fs::create_dir_all(&artifacts)?;
    fs::write(artifacts.join("review-details.json"), "private-artifact")?;
    let before = fs::read(&path)?;
    let mut server = Server::start(dir.path())?;
    let cookie = server.cookie()?;
    db.execute_batch("BEGIN IMMEDIATE; UPDATE runs SET tracker='uncommitted' WHERE id=1;")?;
    let start = Instant::now();
    let home = server.request("GET", "/", &cookie)?;
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(home.contains("No reason was recorded for this run."));
    assert!(
        server
            .request("GET", "/runs/3", &cookie)?
            .contains("No reason was recorded for this run.")
    );
    let mut rest = home.as_str();
    for marker in [
        "Owner decisions",
        "/runs/1\"",
        "Running",
        "/runs/2\"",
        "Blocked",
        "/runs/3\"",
        "Recent",
        "/runs/1000\"",
    ] {
        rest = rest
            .split_once(marker)
            .ok_or_else(|| anyhow::anyhow!("missing {marker}"))?
            .1;
    }
    for route in [
        "/",
        "/now",
        "/projects",
        "/runs",
        "/runs/1",
        "/queue",
        "/agents",
        "/limits",
    ] {
        let page = server.request("GET", route, &cookie)?;
        ensure!(page.starts_with("HTTP/1.1 200 "), "{route}");
        for hidden in [
            "<script",
            "\u{202e}",
            "private-artifact",
            "private-worktree",
            "hidden-finding",
            "ghp_",
            "private-scenario",
            "private-fix",
            "console approve",
            "uncommitted",
            "<form",
            "<button",
            server.login.split_once('=').unwrap().1,
        ] {
            assert!(!page.contains(hidden), "{route}");
        }
        assert!(page.contains(&format!("href=\"{}/runs\"", server.scope)));
        assert_eq!(page.matches("href=\"#main\"").count(), 1);
        assert!(page.contains("<h1>") && page.contains(":focus-visible"));
        if matches!(route, "/" | "/projects" | "/runs/1" | "/queue") {
            assert!(page.contains(ESCAPED), "{route}");
        }
        if route == "/runs/1" {
            for marker in [
                "Timeline",
                "Gates",
                "Findings",
                "sample",
                "Usage",
                "12345",
                "console show 1 --findings",
            ] {
                assert!(page.contains(marker), "{marker}");
            }
        }
    }
    let older = server.request("GET", "/runs?before=3", &cookie)?;
    assert!(older.contains("/runs/2\"") && !older.contains("/runs/3\""));
    db.execute_batch("ROLLBACK")?;
    assert_eq!(fs::read(path)?, before);
    let revision = "a".repeat(40);
    db.execute(
        "UPDATE reviews SET revision=?1,blocking_findings=0 WHERE run_id=1",
        [&revision],
    )?;
    let updated = server.request("GET", "/runs/1", &cookie)?;
    assert!(updated.contains(&format!("console approve 1 --revision {revision}")));
    safety::stop(&state, "test complete")?;
    wait_for_exit(&mut server)
}

fn wait_for_exit(server: &mut Server) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(4);
    while server.child.try_wait()?.is_none() {
        ensure!(Instant::now() < deadline, "console did not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn a_slow_connection_does_not_block_reads_or_shutdown() -> Result<()> {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let dir = tempfile::tempdir()?;
    let mut server = Server::start(dir.path())?;
    let mut idle = server.connect()?;
    idle.write_all(b"GET /")?;
    let cookie = server.cookie()?;
    let page = server.request("GET", "/", &cookie)?;
    assert!(page.starts_with("HTTP/1.1 200 "));
    assert_eq!(page.matches("HTTP/1.1 ").count(), 1);
    kill(
        Pid::from_raw(i32::try_from(server.child.id())?),
        Signal::SIGINT,
    )?;
    wait_for_exit(&mut server)
}
