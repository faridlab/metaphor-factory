use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use super::{Policy, Run, digest};
use crate::{
    gates::{Gate, GateFailure, GateRecord, Operation},
    git,
    handoff::{GateOutcome, Revision},
    secret_scan::Scanner,
};

// A busy host may delay the fixture. Each check ends as soon as its work is done.
const CHECK_LIMIT: Duration = Duration::from_secs(120);

const FAKE: &str = r#"#!/bin/sh
set -eu
if test "$*" = "--version"; then
    echo 'dit 0.23.0'
    exit 0
fi
test "$*" = "morse run read --env test"
test -d "$HOME"
origin=$(sed -n 's/^    server: "\(.*\)"$/\1/p' .dit/morse.local.yaml)
test -n "$origin"
green() {
    echo "ok    GET    200      0ms  $origin/items"
    echo '      | {"id":1,"title":"Book"}'
    echo
    echo '1 step(s), all green'
}
failed() {
    echo "FAIL  GET    200      8ms  $origin/items"
    echo '      missing title'
    echo '      | {"id":1,"label":"confidential"}'
    exit 1
}
"#;

fn spec(field: &str) -> Value {
    json!({"openapi":"3.0.3","info":{"title":"Catalog","version":"1"},"paths":{
        "/items":{"get":{"operationId":"readItem","responses":{"200":{"description":"item","content":{
            "application/json":{"schema":{"type":"object","properties":{(field):{"type":"string"}}}
        }}}}}}
    }})
}

fn reply(stream: &mut TcpStream, revision: &Revision, item: &str) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(CHECK_LIMIT))?;
    let mut request = [0; 4096];
    let mut count = 0;
    while count < request.len() && !request[..count].ends_with(b"\r\n\r\n") {
        let size = stream.read(&mut request[count..])?;
        if size == 0 {
            return Ok(());
        }
        count += size;
    }
    let (kind, body) = if request[..count].starts_with(b"GET /version ") {
        ("text/plain", revision.as_str())
    } else if request[..count].starts_with(b"GET /items ") {
        ("application/json", item)
    } else {
        return Ok(());
    };
    let response = format!(
        "HTTP/1.0 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())
}

struct Fixture {
    dir: tempfile::TempDir,
    base: Revision,
    tested: Revision,
    config: Value,
}

impl Fixture {
    fn new() -> Result<Self> {
        Self::with_inputs("old assertion", "expect title")
    }

    fn with_inputs(before: &str, after: &str) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("source");
        fs::create_dir(&root)?;
        git::output(&root, &["init", "-q"])?;
        fs::create_dir(root.join("docs"))?;
        git::output(&root, &["config", "user.name", "Fixture"])?;
        git::output(&root, &["config", "user.email", "test@example.invalid"])?;
        let commit = |api: &Value, scenario: &str| -> Result<Revision> {
            fs::write(root.join("api.json"), api.to_string())?;
            fs::write(root.join("docs/read.md"), scenario)?;
            git::output(&root, &["add", "."])?;
            git::output(&root, &["commit", "--no-gpg-sign", "-qm", "fixture"])?;
            Ok(git::text(&root, &["rev-parse", "HEAD"])?
                .trim()
                .to_owned()
                .try_into()?)
        };
        let mut original = spec("title");
        original["paths"]["/old"] = json!({"delete":{"operationId":"removeItem","responses":{"204":{"description":"removed"}}}});
        let base = commit(&original, before)?;
        let mut changed = spec("label");
        changed["paths"]["/new"] = json!({"post":{"operationId":"createItem","responses":{"201":{"description":"created"}}}});
        let tested = commit(&changed, after)?;
        let config = json!({"dit":dir.path().join("dit"),"dit_version":"0.23.0","environments":{"test":{
            "address":"127.0.0.1:1","version_path":"/version",
            "spec_id":"catalog","vars":{"item":"book-1"},
            "specification":"api.json","scenarios":{"read":{
                "file":"docs/read.md","operations":["GET /items"]
            }}
        }}});
        Ok(Self {
            dir,
            base,
            tested,
            config,
        })
    }

    fn gate(&self, script: &str) -> Result<Gate> {
        let dit = self.dir.path().join("dit");
        fs::write(&dit, format!("{FAKE}{script}\n"))?;
        fs::set_permissions(dit, fs::Permissions::from_mode(0o700))?;
        self.bound_gate()
    }

    fn bound_gate(&self) -> Result<Gate> {
        let file = self.dir.path().join("operator.json");
        fs::write(&file, self.config.to_string())?;
        let mut gate: Gate = serde_json::from_value(json!({"name":"flow","operation":{
            "kind":"morse","environment":"test","scenarios":["read"]
        }}))?;
        gate.validate_definition()?;
        let Operation::Morse(policy) = &mut gate.operation else {
            unreachable!()
        };
        policy.bind(&file)?;
        Ok(gate)
    }

    fn run(&mut self, script: &str, stale: bool, timeout: Duration) -> Result<GateRecord> {
        let service = TcpListener::bind("127.0.0.1:0")?;
        self.config["environments"]["test"]["address"] = json!(service.local_addr()?.to_string());
        let gate = self.gate(script)?;
        self.with_service(&gate, &service, stale, timeout)
    }

    fn with_service(
        &self,
        gate: &Gate,
        listener: &TcpListener,
        stale: bool,
        timeout: Duration,
    ) -> Result<GateRecord> {
        let revision = if stale { &self.base } else { &self.tested };
        let source = self.dir.path().join("source");
        let api: Value = serde_json::from_slice(&fs::read(source.join("api.json"))?)?;
        let schema = &api["paths"]["/items"]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"];
        let item = if schema["properties"].get("title").is_some() {
            r#"{"id":1,"title":"Book"}"#
        } else {
            r#"{"id":1,"label":"Book"}"#
        };
        listener.set_nonblocking(true)?;
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            let service = &ready;
            scope.spawn(move || {
                service.wait();
                while let Err(std::sync::mpsc::TryRecvError::Empty) = stopped.try_recv() {
                    if let Ok((mut stream, _)) = listener.accept() {
                        // A timed-out client may drop the connection during the reply.
                        let _ = reply(&mut stream, revision, item);
                    } else {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            });
            // Start the gate clock only after the responder is running.
            ready.wait();
            let result = self.check(gate, None, timeout);
            drop(stop);
            result
        })
    }

    fn check(&self, gate: &Gate, port: Option<u16>, timeout: Duration) -> Result<GateRecord> {
        let Operation::Morse(policy) = &gate.operation else {
            unreachable!()
        };
        Ok(policy.run(&Run {
            gate,
            root: &self.dir.path().join("source"),
            base: &self.base,
            tested: &self.tested,
            environment: "fixture",
            timeout,
            cancel: &AtomicBool::new(false),
            port,
            scanner: Scanner::default(),
        })?)
    }
}

#[test]
fn changed_field_fails_and_contract_gaps_are_reported() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let record = fixture.run(
        r#"
        test "$(git show HEAD:docs/read.md)" = "$(cat docs/read.md)"
        git show HEAD:api.json | grep -q '"label"'
        test "$(git show HEAD:.dit/config.yaml)" = "$(cat .dit/config.yaml)"
        test "$(git log -1 --format=%ae)" = "factory@example.invalid"
        test -z "$(git ls-files .dit/morse.local.yaml)"
        grep -Fxq '  - { id: catalog, path: "api.json" }' .dit/config.yaml
        grep -Fxq '    vars:' .dit/morse.local.yaml
        grep -Fxq '      item: "book-1"' .dit/morse.local.yaml
        grep -Fxq "  - \"$(echo "$origin" | cut -d/ -f3)\"" .dit/morse.local.yaml
        if grep -q '"title":{' api.json; then green; else failed; fi
    "#,
        false,
        CHECK_LIMIT,
    )?;
    assert!(record.outcome == GateOutcome::Failed);
    assert!(!record.redacted_log().contains("confidential"));
    let receipt = record.morse.as_ref().unwrap();
    assert_eq!(receipt.scenarios[0].sha256, digest(b"expect title"));
    assert_eq!(receipt.revision, fixture.tested);
    assert_eq!(receipt.environment, "test");
    assert!(receipt.changes.changed.contains("GET /items"));
    assert!(receipt.scenarios[0].affected.contains("GET /items"));
    assert!(receipt.changes.removed.contains("DELETE /old"));
    assert!(
        receipt
            .findings
            .iter()
            .any(|f| f.summary.contains("POST /new"))
    );
    assert!(receipt.findings.iter().any(|f| f.summary.contains("read")));
    Ok(())
}

#[test]
fn refuses_production_unlisted_and_nonlocal_targets() -> Result<()> {
    for environment in ["prod", "Production", "eu-PRD", "live", "not-listed"] {
        let mut policy: Policy =
            serde_json::from_value(json!({"environment":environment,"scenarios":["read"]}))?;
        let fixture = Fixture::new()?;
        fixture.gate("exit 0")?;
        let mut config = fixture.config;
        if environment != "not-listed" {
            let entry = config["environments"]["test"].take();
            config["environments"][environment] = entry;
        }
        let file = fixture.dir.path().join("operator.json");
        fs::write(&file, config.to_string())?;
        assert!(policy.bind(&file).is_err());
    }
    let mut fixture = Fixture::new()?;
    for address in ["192.0.2.1:80", "localhost.example:80", "0.0.0.0:80"] {
        fixture.config["environments"]["test"]["address"] = json!(address);
        assert!(fixture.gate("exit 0").is_err());
    }
    let mut fixture = Fixture::new()?;
    fixture.config["environments"]["test"]["scenarios"]["read"]["file"] = json!("flows/read.md");
    assert!(fixture.gate("exit 0").is_err());
    Ok(())
}

#[test]
fn stale_unknown_and_timeout_cannot_pass() -> Result<()> {
    let mut fixture = Fixture::new()?;
    for (script, stale, reason) in [
        ("green", true, GateFailure::StaleRevision),
        ("echo confidential", false, GateFailure::InvalidReport),
        (
            "echo '      | 1 step(s), all green'",
            false,
            GateFailure::InvalidReport,
        ),
        (
            "echo '1 step(s), all green'",
            false,
            GateFailure::InvalidReport,
        ),
        (
            "echo 'host refused' >&2; exit 1",
            false,
            GateFailure::InvalidReport,
        ),
        (
            "echo 'dit: no scenario read' >&2; exit 2",
            false,
            GateFailure::InvalidReport,
        ),
        (
            r#"echo "FAIL  GET    ---      0ms  $origin/items"; echo '      io: refused'; exit 1"#,
            false,
            GateFailure::InvalidReport,
        ),
        (
            r#"echo "FAIL  GET    200      0ms  $origin/items"; green"#,
            false,
            GateFailure::InvalidReport,
        ),
        (
            r#"echo "ok    GET    200      0ms  $origin/items"; echo '      | 1 step(s), all green'"#,
            false,
            GateFailure::InvalidReport,
        ),
        (
            r#"echo "ok    GET    200      0ms  $origin/items"; echo '2 step(s), all green'"#,
            false,
            GateFailure::InvalidReport,
        ),
        (
            r#"echo "ok    GET    200      0ms  $origin@outside.invalid/items"; green"#,
            false,
            GateFailure::InvalidReport,
        ),
        ("green; echo warning >&2", false, GateFailure::InvalidReport),
        (
            "echo '0 step(s), all green'",
            false,
            GateFailure::InvalidReport,
        ),
        ("green; echo unexpected", false, GateFailure::InvalidReport),
        (
            "echo warning >&2; failed",
            false,
            GateFailure::InvalidReport,
        ),
        ("head -c 1048577 /dev/zero", false, GateFailure::OutputLimit),
        ("green; exit 1", false, GateFailure::InvalidReport),
        ("exec /bin/sleep 30", false, GateFailure::TimedOut),
    ] {
        let limit = if reason == GateFailure::TimedOut {
            Duration::from_secs(1)
        } else {
            CHECK_LIMIT
        };
        let record = fixture.run(script, stale, limit)?;
        assert!(record.outcome == GateOutcome::Unavailable);
        assert!(record.diagnostics.as_ref().unwrap().failure_reason == Some(reason));
        assert!(!record.redacted_log().contains("confidential"));
    }
    Ok(())
}

#[test]
fn a_pass_is_bound_to_the_exact_inputs() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let mut record = fixture.run(r#"echo "ok    GET    200     12ms  $origin/items"; echo '      | 1 step(s), all green'; green"#, false, CHECK_LIMIT)?;
    assert!(record.outcome == GateOutcome::Passed);
    let gate = fixture.gate("green")?;
    let Operation::Morse(policy) = &gate.operation else {
        unreachable!()
    };
    let root = fixture.dir.path().join("source");
    let receipt = record.morse.as_mut().unwrap();
    assert!(policy.matches(receipt, &root, &fixture.tested)?);
    assert!(!policy.matches(receipt, &root, &fixture.base)?);
    receipt.environment = "another".into();
    assert!(!policy.matches(receipt, &root, &fixture.tested)?);
    receipt.environment = "test".into();
    receipt.specification_sha256 = digest(b"other");
    assert!(!policy.matches(receipt, &root, &fixture.tested)?);
    receipt.specification_sha256 = digest(&fs::read(root.join("api.json"))?);
    receipt.scenarios[0].sha256 = digest(b"other");
    assert!(!policy.matches(receipt, &root, &fixture.tested)?);
    Ok(())
}

#[test]
fn local_settings_and_spec_cannot_redirect_the_gate() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let gate = fixture.gate("exit 0")?;
    let Operation::Morse(policy) = &gate.operation else {
        unreachable!()
    };
    fixture.config["environments"]["test"]["local"]["allow"] = json!(["{host}", "outside.invalid"]);
    assert!(fixture.gate("exit 0").is_err());
    assert!(policy.fingerprint().is_err());
    let socket = "127.0.0.1:8080".parse()?;
    for address in [
        "http://outside.invalid",
        "http://127.0.0.1:9000",
        "//outside.invalid",
    ] {
        let mut api = spec("label");
        api["paths"]["/items"]["get"]["servers"] = json!([{"url":address}]);
        assert!(super::contract::check_servers(&serde_json::to_vec(&api)?, socket).is_err());
    }
    Ok(())
}

#[test]
fn mapped_rules_need_a_pass_for_each_named_scenario() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let mut record = fixture.run("green", false, CHECK_LIMIT)?;
    let receipt = record.morse.as_mut().unwrap();
    let id = crate::acceptance::criterion_id("A reader sees the title");
    receipt.rules.push(super::Rule {
        name: "visible".into(),
        scenario: "read".into(),
        criterion: id.clone(),
    });
    assert!(receipt.proves(&id));
    receipt.scenarios[0].outcome = GateOutcome::Unavailable;
    assert!(!receipt.proves(&id));
    receipt.scenarios.clear();
    assert!(!receipt.proves(&id));
    Ok(())
}

#[test]
fn launched_service_returns_the_changed_response() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let launcher = fixture.dir.path().join("start");
    fs::write(
        &launcher,
        r#"#!/bin/sh
exec /usr/bin/python3 -I - "$1" "$(git rev-parse HEAD)" <<'PY'
import http.server, json, socketserver, sys
with open('api.json') as f:
    response = json.load(f)['paths']['/items']['get']['responses']['200']
fields = response['content']['application/json']['schema']['properties']
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        body = sys.argv[2] if self.path == '/version' else json.dumps(dict.fromkeys(fields, 'example'))
        self.wfile.write(body.encode())
# HTTPServer looks up the host name on start, which can take longer than the test.
socketserver.TCPServer(('127.0.0.1',int(sys.argv[1])),Handler).serve_forever()
PY
"#,
    )?;
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700))?;
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    fixture.config["environments"]["test"]["address"] = json!("127.0.0.1:{port}");
    fixture.config["environments"]["test"]["start"] = json!([launcher, "{port}"]);
    let gate = fixture.gate(
        r#"
if /usr/bin/python3 -I - "$origin" <<'PY'
import http.client, json, sys
conn = http.client.HTTPConnection(sys.argv[1].removeprefix('http://'))
conn.request('GET', '/items')
raise SystemExit(0 if 'title' in json.load(conn.getresponse()) else 1)
PY
then green; else failed; fi
"#,
    )?;
    let record = fixture.check(&gate, Some(port), CHECK_LIMIT)?;
    assert!(record.outcome == GateOutcome::Failed);
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    Ok(())
}

#[test]
fn different_dit_version_is_unavailable_before_any_scenario() -> Result<()> {
    let fixture = Fixture::new()?;
    let gate = fixture.gate("green")?;
    let dit = fixture.dir.path().join("dit");
    fs::write(&dit, FAKE.replace("dit 0.23.0", "dit 0.24.0"))?;
    let record = fixture.check(&gate, None, CHECK_LIMIT)?;
    assert!(record.outcome == GateOutcome::Unavailable);
    assert!(record.redacted_log().contains("version"));
    assert!(!record.redacted_log().contains("0.24.0"));
    Ok(())
}

#[test]
fn unsafe_variables_and_identifiers_are_refused() -> Result<()> {
    let mut fixture = Fixture::new()?;
    for vars in [
        json!({"item":format!("ghp_{}","A7".repeat(16))}),
        json!({"item":"book\nallow_hosts:"}),
        json!({"item: v":"value"}),
    ] {
        fixture.config["environments"]["test"]["vars"] = vars;
        assert!(fixture.gate("green").is_err());
    }
    fixture.config["environments"]["test"]["vars"] = json!({});
    fixture.config["environments"]["test"]["spec_id"] = json!("bad, path: other");
    assert!(fixture.gate("green").is_err());
    Ok(())
}

#[test]
#[ignore = "requires FACTORY_REAL_DIT with the path to DIT 0.23.0"]
fn real_dit_checks_the_response_field() -> Result<()> {
    // The same assertion must hold on the original response and fail on the renamed field.
    let scenario = r#"```dit-morse
scenario: read
spec: { id: catalog, commit: 0000000000000000000000000000000000000000 }
steps:
  - id: read
    operation: catalog/readItem
    expect:
      status: 200
      jsonpath:
        $.title: "Book"
```
"#;
    let mut fixture = Fixture::with_inputs(scenario, scenario)?;
    let binary = std::path::PathBuf::from(
        std::env::var_os("FACTORY_REAL_DIT").expect("absolute path to DIT"),
    );
    fixture.config["dit"] = json!(binary.canonicalize()?);
    let source = fixture.dir.path().join("source");
    for (revision, expected) in [
        (fixture.base.clone(), GateOutcome::Passed),
        (fixture.tested.clone(), GateOutcome::Failed),
    ] {
        git::output(&source, &["checkout", "-q", "--detach", revision.as_str()])?;
        fixture.tested = revision;
        let service = TcpListener::bind("127.0.0.1:0")?;
        fixture.config["environments"]["test"]["address"] =
            json!(service.local_addr()?.to_string());
        let gate = fixture.bound_gate()?;
        let record = fixture.with_service(&gate, &service, false, CHECK_LIMIT)?;
        assert!(record.outcome == expected, "{}", record.redacted_log());
    }
    Ok(())
}
