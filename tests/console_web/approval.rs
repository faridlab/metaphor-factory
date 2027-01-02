use super::{Command, Connection, Path, Result, Server, Store, ensure, fs, json};
use p256::ecdsa::{Signature, SigningKey, signature::Signer as _};
use serde_json::Value;
use sha2::{Digest, Sha256};

const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn cli(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn check_views(root: &Path, server: &Server, cookie: &str, problem: &str) -> Result<()> {
    let read = |args: &[&str]| -> Result<Value> { Ok(serde_json::from_str(&cli(root, args)?)?) };
    let show = read(&["run", "show", "1"])?;
    let audit = read(&["run", "audit", "1"])?;
    let queue = read(&["queue", "list"])?;
    assert_eq!(show["status"], "approved");
    assert_eq!(queue[0]["run"]["status"], "approved");
    assert_eq!(queue[0]["pending_failure"], false);
    let stop = &show["stop"];
    assert_eq!(stop["code"], "approval_invalid", "{show}");
    assert_eq!(stop, &audit["stop"]);
    assert_eq!(stop, &queue[0]["stop"]);
    let error = audit["approvals"][0]["error"].as_str().unwrap();
    assert!(error.contains(problem), "{error}");
    assert!(stop["reason"].as_str().unwrap().contains(error));
    assert!(
        stop["next_step"]
            .as_str()
            .unwrap()
            .contains(&format!("run approve 1 --revision {REVISION} --operator"))
    );
    assert_eq!(read(&["queue", "decisions"])?, json!([]));
    let counts = read(&["queue", "status"])?;
    for field in ["decisions", "running", "held"] {
        assert_eq!(counts[field], 0);
    }

    let page = |path| server.request("GET", path, cookie);
    let detail = page("/runs/1")?;
    assert!(detail.contains("Waiting · approve"));
    assert!(!detail.contains(&format!("Approved {REVISION}")));
    for view in [
        cli(root, &["console"])?,
        cli(root, &["console", "show", "1"])?,
        cli(root, &["console", "follow", "1"])?,
        page("/")?,
        page("/runs")?,
        page("/projects")?,
        page("/queue")?,
        detail,
    ] {
        assert!(view.contains("approved (not valid)"), "{view}");
        assert!(view.contains(problem), "{view}");
    }
    Ok(())
}

#[test]
fn required_proof_is_visible_across_run_views() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    let db = Connection::open(path)?;
    db.execute_batch(
        r#"INSERT INTO runs VALUES(1,'fixture',1,'awaiting_approval');
        INSERT INTO attempts(id,run_id,status,role) VALUES(1,1,'completed','review');
        INSERT INTO queue_entries(run_id,issue_id,request,dispatched)
          VALUES(1,'issue','{"spec":{"target":{"workspace":"demo","project":"sample"}}}',1);"#,
    )?;
    db.execute(
        "INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings)
        VALUES(1,1,?1,'test','policy','repo',0)",
        [REVISION],
    )?;
    db.execute(
        "INSERT INTO approvals(run_id,attempt_id,revision,policy,operator)
        VALUES(1,1,?1,'policy','owner')",
        [REVISION],
    )?;
    let artifacts = root.join("state/artifacts/run-1");
    fs::create_dir_all(&artifacts)?;
    fs::write(
        artifacts.join("plan.json"),
        r#"{"steps":[{"id":"approve","kind":"human_approval"},{"id":"deliver","kind":"integrate"}]}"#,
    )?;
    let config = root.join("factory.json");
    let plain = r#"{"version":1,"state_dir":"state"}"#;
    fs::write(&config, plain)?;
    let before = cli(root, &["run", "show", "1"])?;
    let mut shown: serde_json::Value = serde_json::from_str(&before)?;
    assert_eq!(shown["remaining"]["state"], "finished");
    shown.as_object_mut().unwrap().remove("remaining");
    assert_eq!(
        shown,
        json!({"id":1,"task":{"tracker":"fixture","issue":1},"status":"approved"})
    );
    let overview = cli(root, &["console"])?;
    assert!(overview.contains("1  approved  fixture #1"));

    fs::write(
        &config,
        r#"{"version":1,"state_dir":"state","approval":{"presence":"touch-id","enrolment":"keys","key_file":"blob"}}"#,
    )?;
    let server = Server::configured(&config, &[])?;
    let cookie = server.cookie()?;
    check_views(root, &server, &cookie, "unsigned approval")?;
    let terminal = r#"{"purpose":"metaphor-factory approval","version":1,"operation":"approve-run","run":1,"attempt":1,"issue":null,"revision":"REV","policy":"policy","accepted_findings":[],"skipped_gates":[],"operator":"owner","method":"terminal","key":null,"signed_at":123}"#.replace("REV", REVISION);
    db.execute(
        "INSERT INTO approval_proofs(run_id,attempt_id,method,statement) VALUES(1,1,'terminal',?1)",
        [&terminal],
    )?;
    check_views(root, &server, &cookie, "terminal approval is insufficient")?;

    let signature = damaged_proof(&db, root, &terminal)?;
    check_views(root, &server, &cookie, "invalid approval signature")?;
    fs::write(
        artifacts.join("integration.json"),
        json!({"branch":"feature","revision":REVISION,"issue":"issue"}).to_string(),
    )?;
    let delivered = server.request("GET", "/runs/1", &cookie)?;
    assert!(delivered.contains("Not valid · approve"));
    assert!(delivered.contains("Finished · deliver"));
    assert_eq!(cli(root, &["queue", "decisions"])?, "[]\n");
    db.execute(
        "UPDATE approval_proofs SET signature=?1",
        [signature.to_bytes().to_vec()],
    )?;
    assert_eq!(cli(root, &["run", "show", "1"])?, before);
    let page = server.request("GET", "/runs/1", &cookie)?;
    assert!(page.contains("Finished · approve"));
    assert!(!page.contains("not valid"));
    let stored: String = db.query_row("SELECT status FROM runs", [], |row| row.get(0))?;
    assert_eq!(stored, "awaiting_approval");
    db.execute("DELETE FROM approval_proofs", [])?;
    fs::write(&config, plain)?;
    assert_eq!(cli(root, &["run", "show", "1"])?, before);
    assert_eq!(cli(root, &["console"])?, overview);
    Ok(())
}

fn damaged_proof(db: &Connection, root: &Path, terminal: &str) -> Result<Signature> {
    let signer = SigningKey::from_slice(&[7; 32]).unwrap();
    let public = signer.verifying_key().to_sec1_point(false);
    let hex = |bytes: &[u8]| {
        db.query_row("SELECT lower(hex(?1))", [bytes], |row| {
            row.get::<_, String>(0)
        })
    };
    let encoded = hex(public.as_bytes())?;
    fs::write(root.join("keys"), json!({"format":1,"keys":[{"public_key":encoded,"method":"touch-id","added":"2027-01-01"}]}).to_string())?;
    let key = hex(&Sha256::digest(public.as_bytes()))?;
    let statement = terminal
        .replace("terminal", "touch-id")
        .replace(r#""key":null"#, &format!(r#""key":"{key}""#));
    db.execute("UPDATE approval_proofs SET method='touch-id',statement=?1,key=?2,enrolment='account',signature=zeroblob(64)", (&statement, &key))?;
    Ok(signer.sign(statement.as_bytes()))
}
