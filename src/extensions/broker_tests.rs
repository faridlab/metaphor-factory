use super::*;
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

fn fixture(mode: &str) -> Server {
    let tools = json!([
        {"name":"query","description":"lookup","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},
        {"name":"write","inputSchema":{"type":"object"}}
    ]);
    Server {
        name: "graph".into(),
        command: "/bin/sh".into(),
        args: vec![
            concat!(env!("CARGO_MANIFEST_DIR"), "/src/extensions/fake.sh").into(),
            mode.into(),
        ],
        project: PathBuf::from("."),
        tools: vec!["query".into()],
        tools_sha256: digest(&serde_json::to_vec(&tools).unwrap()),
        response_bytes: 4096,
        timeout_ms: if mode == "hang" { 1_000 } else { 30_000 },
        max_calls: 3,
    }
}

fn request(
    client: &mut BufReader<UnixStream>,
    method: &str,
    params: &Value,
) -> anyhow::Result<Value> {
    writeln!(
        client.get_mut(),
        "{}",
        json!({"jsonrpc":"2.0","method":method,"id":9,"params":params})
    )?;
    let mut line = String::new();
    client.read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

fn exercise(mode: &str) -> anyhow::Result<Vec<Value>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("audit.db");
    let store = crate::store::Store::open_for_write(&path)?;
    let run = store
        .register(crate::run::TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.connection.execute(
        "INSERT INTO attempts(id,run_id,status,role) VALUES(1,?1,'running','implement')",
        [run.get()],
    )?;
    let baseline = serde_json::to_value(store.audit(run)?)?;
    assert!(baseline["attempts"][0].get("mcp_calls").is_none());
    let mut server = fixture(mode);
    if mode == "limit" {
        server.max_calls = 1;
    }
    let audit = Audit {
        database: &path,
        attempt: 1,
        agent: "reader",
    };
    let cancel = AtomicBool::new(false);
    let result = with_session(&server, &audit, &cancel, |socket| {
        let mut client = BufReader::new(UnixStream::connect(socket)?);
        client
            .get_mut()
            .set_read_timeout(Some(Duration::from_secs(120)))?;
        let check = |result: anyhow::Result<Value>| {
            result.map_err(|_| io::Error::other("missing response"))
        };
        let init = check(request(
            &mut client,
            "initialize",
            &json!({"protocolVersion":"2025-06-18"}),
        ))?;
        assert!(init["result"]["capabilities"]["tools"].is_object());
        writeln!(
            client.get_mut(),
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )?;
        let list = check(request(&mut client, "tools/list", &json!({})))?;
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(list["result"]["tools"][0]["name"], "query");
        assert!(check(request(&mut client, "resources/read", &json!({})))?["error"].is_object());
        let params = json!({"name":"query","arguments":{"symbol":"private-argument"}});
        if mode == "cancel" {
            writeln!(
                client.get_mut(),
                "{}",
                json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":params})
            )?;
            writeln!(
                client.get_mut(),
                "{}",
                json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":9}})
            )?;
            let mut line = String::new();
            client.read_line(&mut line)?;
            return Ok(());
        }
        let reply = request(&mut client, "tools/call", &params);
        if matches!(mode, "normal" | "limit") {
            let text = reply.unwrap().to_string();
            assert!(text.contains("untrusted") && text.contains("Enable write"));
            assert!(!text.contains("structuredContent"));
            let denied = check(request(&mut client, "tools/call", &json!({"name":"write"})))?;
            assert!(denied["error"].is_object());
        } else if let Ok(value) = reply {
            assert!(value["error"].is_object());
            assert!(!value.to_string().contains("PRIVATE KEY"));
        }
        Ok(())
    });
    if mode == "normal" {
        result?;
    }
    let calls = store.audit(run)?.attempts.remove(0).mcp_calls;
    let text = serde_json::to_string(&calls)?;
    assert!(!text.contains("private-argument") && !text.contains("Enable write"));
    Ok(calls)
}

#[test]
fn only_approved_tools_and_text_cross_the_broker() -> anyhow::Result<()> {
    let calls = exercise("normal")?;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["outcome"], "ok");
    assert_eq!(calls[0]["agent"], "reader");
    assert_eq!(calls[0]["tool"], "query");
    assert!(calls[0]["time"].is_string());
    assert_eq!(calls[1]["outcome"], "denied");
    assert_eq!(calls[1]["tool"], "write");
    assert_eq!(exercise("limit")?[1]["outcome"], "limit");
    Ok(())
}

#[test]
fn limits_cancellation_and_catalogue_changes_fail_closed() -> anyhow::Result<()> {
    for (mode, expected) in [
        ("hang", "timeout"),
        ("large", "size"),
        ("changed", "catalogue"),
        ("added", "catalogue"),
        ("sampling", "protocol"),
        ("secret", "redacted"),
        ("cancel", "cancelled"),
    ] {
        let calls = exercise(mode)?;
        assert_eq!(calls.len(), 1, "{mode}");
        assert_eq!(calls[0]["outcome"], expected, "{mode}");
    }
    Ok(())
}

#[test]
fn wrong_catalogue_at_start_prevents_the_provider_from_running() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut server = fixture("normal");
    server.tools_sha256 = "0".repeat(64);
    let audit = Audit {
        database: dir.path(),
        attempt: 1,
        agent: "reader",
    };
    let result: Result<(), ExecutionError> =
        with_session(&server, &audit, &AtomicBool::new(false), |_| {
            Err(failure("provider must not start"))
        });
    assert!(result.unwrap_err().to_string().contains("catalogue"));
    Ok(())
}
