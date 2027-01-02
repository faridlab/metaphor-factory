use super::*;
use std::os::unix::fs::DirBuilderExt;

fn configure(site: &Site, kind: &str, body: &str) -> Result<Value> {
    let root = &site.root;
    let mut cfg: Value = serde_json::from_str(&site.file("factory.json"))?;
    let program = script(
        root,
        "restart",
        &format!("#!/bin/sh\necho call >> restarted\n{body}\n"),
    )?;
    let fake = script(
        root,
        "orcargo",
        include_str!("../../src/workflow/weekly/deploy/fake.py"),
    )?;
    fs::write(root.join("orcargo.yaml"), "name: sample")?;
    fs::write(
        root.join("state.json"),
        json!({"version":"1.0.0","mode":"unhealthy","calls":[],"history":{"attempts":[]}})
            .to_string(),
    )?;
    let target = &mut cfg["deployments"]["sample"];
    target["kind"] = json!(kind);
    target["settings"] = json!(root.join("orcargo.yaml"));
    target["services"] = json!(["app"]);
    target["orcargo"] = json!(fake);
    target["restart"] = json!([program]);
    target["seconds"] = json!(30);
    cfg["approval"] = json!({"presence":"terminal","enrolment":"keys.json"});
    let rule = &mut cfg["watch"]["targets"]["sample"];
    // Recovery ends when the service is measured healthy, so long limits cost no
    // time. Short ones would report a slow machine as a failed recovery.
    rule["recovery"] =
        json!({"after_release_seconds":60,"confirm_seconds":120,"approval_seconds":300});
    rule["settle_seconds"] = json!(120);
    script(
        root,
        "claude",
        &site.file("claude").replace("wake_a_person", "roll_back"),
    )?;
    fs::write(root.join("factory.json"), cfg.to_string())?;
    Ok(cfg)
}

fn allow(site: &Site, step: &str) -> Result<()> {
    let tomorrow: String = rusqlite::Connection::open_in_memory()?.query_row(
        "SELECT date('now','+1 day')",
        [],
        |r| r.get(0),
    )?;
    let status = terminal(
        site,
        &[
            "recovery",
            "allow",
            "sample",
            "--step",
            step,
            "--until",
            &tomorrow,
            "--operator",
            "owner",
        ],
    )?;
    ensure!(status.success(), "terminal rule");
    Ok(())
}

fn terminal(site: &Site, args: &[&str]) -> Result<std::process::ExitStatus> {
    Ok(site
        .isolated("python3")
        .current_dir(&site.root)
        .args([
            "-c",
            r"
import os, pty, subprocess, sys
master, slave = pty.openpty()
os.write(master, b'sample\n')
result = subprocess.run(sys.argv[1:], stdin=slave, stderr=slave, timeout=15)
sys.exit(result.returncode)
",
            env!("CARGO_BIN_EXE_metaphor-factory"),
        ])
        .args(args)
        .env_remove("CODEX_THREAD_ID")
        .env_remove("CODEX_SANDBOX")
        .env_remove("CI")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .status()?)
}

fn state(site: &Site) -> Value {
    site.view(&["recovery", "show", "1"])
}

#[test]
fn recovery_restarts_once_then_stops_on_return() -> Result<()> {
    let mut site = Site::new("normal")?;
    configure(
        &site,
        "test",
        &format!("/usr/bin/curl -fsS http://{}/restore", site.address),
    )?;
    allow(&site, "restart")?;
    site.launch()?;
    site.outage();
    wait(|| site.file("comments").contains("Recovery recovered"));
    assert_eq!(state(&site)["state"], "recovered");
    assert_eq!(
        site.view(&["watch", "show", "1"])["recovery"]["state"],
        "recovered"
    );
    site.code.store(500, Ordering::Relaxed);
    wait(|| state(&site)["reason"] == "failed-again");
    wait(|| site.file("comments").contains("failed-again"));
    site.stop(Signal::SIGTERM)?;
    site.launch()?;
    wait(|| site.status()["incidents"][0]["returns"] == 1);
    assert_eq!(site.file("restarted"), "call\n");
    assert_eq!(site.file("comments").matches("Recovery running").count(), 1);
    assert_eq!(site.view(&["audit", "verify"])["state"], "intact");
    let history = String::from_utf8(site.command(&["audit", "export"]).output()?.stdout)?;
    assert_eq!(history.matches("recovery-restart").count(), 2);
    assert!(history.contains("recovery-rule") && history.contains("recovery-result"));
    Ok(())
}

#[test]
fn production_only_proposes_despite_a_test_rule_and_model_advice() -> Result<()> {
    let mut site = Site::new("normal")?;
    let mut cfg = configure(&site, "test", "exit 0")?;
    allow(&site, "restart")?;
    cfg["deployments"]["sample"]["kind"] = json!("production");
    fs::write(site.root.join("factory.json"), cfg.to_string())?;
    site.launch()?;
    site.outage();
    wait(|| {
        site.file("messages")
            .contains("Recovery step waits for approval.")
    });
    wait(|| site.file("comments").contains("roll_back"));
    let proposal = state(&site);
    assert_eq!(proposal["state"], "proposed");
    assert_eq!(proposal["plan"]["step"], "restart");
    assert_eq!(proposal["plan"]["production"], true);
    assert_eq!(site.file("restarted"), "");
    assert!(!site.file("state.json").contains("rollback"));
    let result = site
        .command(&[
            "recovery",
            "approve",
            "1",
            "--plan",
            proposal["digest"].as_str().unwrap(),
            "--operator",
            "owner",
        ])
        .output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("Touch ID"));
    Ok(())
}

#[test]
fn zero_exit_needs_measurements_and_a_crash_never_retries() -> Result<()> {
    for crash in [true, false] {
        let mut site = Site::new("normal")?;
        let mut cfg = configure(&site, "test", if crash { "exec sleep 3" } else { "exit 0" })?;
        cfg["watch"]["targets"]["sample"]["recovery"]["confirm_seconds"] = json!(6);
        fs::write(site.root.join("factory.json"), cfg.to_string())?;
        allow(&site, "restart")?;
        site.launch()?;
        site.outage();
        wait(|| site.file("restarted").contains("call"));
        if crash {
            site.stop(Signal::SIGKILL)?;
            site.launch()?;
        }
        wait(|| state(&site)["state"] == "stopped");
        assert_eq!(
            state(&site)["reason"],
            if crash {
                "outcome-unknown"
            } else {
                "not-recovered"
            }
        );
        assert_eq!(site.file("restarted"), "call\n");
    }
    Ok(())
}

#[test]
fn emergency_stop_before_and_during_restart() -> Result<()> {
    for before in [true, false] {
        let mut site = Site::new("normal")?;
        configure(&site, "test", "exec sleep 5")?;
        allow(&site, "restart")?;
        site.launch()?;
        let stop = || site.view(&["stop", "--all", "--reason", "hold"]);
        if before {
            stop();
        }
        site.outage();
        if !before {
            wait(|| site.file("restarted").contains("call"));
            stop();
        }
        wait(|| site.file("messages").contains("Recovery stopped."));
        assert_eq!(state(&site)["reason"], "emergency-stop");
        assert_eq!(site.file("restarted"), if before { "" } else { "call\n" });
    }
    Ok(())
}

#[test]
fn invalid_recovery_settings() -> Result<()> {
    let site = Site::new("normal")?;
    let original = configure(&site, "test", "exit 0")?;
    for (key, value) in [
        ("after_release_seconds", 59),
        ("after_release_seconds", 86401),
        ("approval_seconds", 59),
        ("approval_seconds", 3601),
        ("confirm_seconds", 1),
        ("confirm_seconds", 86401),
    ] {
        let mut cfg = original.clone();
        cfg["watch"]["targets"]["sample"]["recovery"][key] = json!(value);
        fs::write(site.root.join("factory.json"), cfg.to_string())?;
        assert!(!site.command(&["check-config"]).output()?.status.success());
    }
    Ok(())
}

#[test]
fn editing_a_running_test_target_cannot_bypass_production_approval() -> Result<()> {
    let mut site = Site::new("normal")?;
    let mut config = configure(&site, "test", "exit 0")?;
    allow(&site, "restart")?;
    site.launch()?;
    config["deployments"]["sample"]["kind"] = json!("production");
    fs::write(site.root.join("factory.json"), config.to_string())?;
    site.outage();
    wait(|| site.file("messages").contains("Recovery stopped."));
    assert_eq!(state(&site)["reason"], "configuration-changed");
    assert_eq!(site.file("restarted"), "");
    Ok(())
}

#[test]
fn missing_restart_does_not_disable_emergency_stop() -> Result<()> {
    let site = Site::new("normal")?;
    configure(&site, "test", "exit 0")?;
    fs::remove_file(site.root.join("restart"))?;
    assert_eq!(
        site.view(&["stop", "--all", "--reason", "hold"])["stopped"],
        true
    );
    let result = site.command(&["check-config"]).output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("restart program"));
    Ok(())
}

#[test]
fn recovery_requires_an_explicit_known_kind() -> Result<()> {
    let site = Site::new("normal")?;
    let mut cfg = configure(&site, "test", "exit 0")?;
    site.view(&["check-config"]);
    cfg["deployments"]["sample"]
        .as_object_mut()
        .unwrap()
        .remove("kind");
    for kind in [None, Some("unknown")] {
        if let Some(value) = kind {
            cfg["deployments"]["sample"]["kind"] = json!(value);
        }
        fs::write(site.root.join("factory.json"), cfg.to_string())?;
        assert!(
            !site
                .command(&["watch", "status"])
                .output()?
                .status
                .success()
        );
    }
    Ok(())
}

#[test]
fn estimate_is_posted_while_waiting_for_measurements() -> Result<()> {
    let mut site = Site::new("normal")?;
    configure(&site, "test", "exit 0")?;
    allow(&site, "restart")?;
    site.launch()?;
    site.outage();
    wait(|| {
        let comments = site.file("comments");
        comments.contains("Recovery confirming") && comments.contains("Impact  Requests fail")
    });
    assert_eq!(state(&site)["state"], "confirming");
    let comments = site.file("comments");
    assert!(comments.contains(" UTC") && comments.contains("Signal  check:api"));
    assert!(comments.contains("latest exit 22"));
    assert!(!comments.contains("Unix seconds"));
    assert!(comments.contains(state(&site)["message"].as_str().unwrap()));
    Ok(())
}

#[test]
fn terminal_approval_is_bound_to_one_proposal_and_spent_once() -> Result<()> {
    let mut site = Site::new("normal")?;
    configure(
        &site,
        "test",
        &format!("/usr/bin/curl -fsS http://{}/restore", site.address),
    )?;
    site.launch()?;
    site.outage();
    wait(|| {
        site.file("messages")
            .contains("Recovery step waits for approval.")
    });
    let proposal = state(&site);
    assert_eq!(proposal["state"], "proposed");
    assert_eq!(proposal["plan"]["step"], "restart");
    let inbox = site.view(&["console", "data", "decisions"]);
    let options = inbox["data"]["groups"]["blocking"]["items"][0]["options"]
        .as_array()
        .unwrap();
    let approve = options
        .iter()
        .find(|o| o["label"] == "Approve the recovery")
        .unwrap();
    assert_eq!(approve["refused"], false);
    assert_eq!(
        approve["command"],
        format!(
            r#"metaphor-factory --config {} recovery approve 1 --plan {} --operator "$OPERATOR""#,
            metaphor_factory::commands::quote(
                site.root
                    .canonicalize()?
                    .join("factory.json")
                    .to_str()
                    .unwrap()
            ),
            proposal["digest"].as_str().unwrap()
        )
    );
    let page = site.view(&["console", "data", "production"]);
    assert_eq!(page["data"]["watcher"]["state"]["code"], "watching");
    let mut command = [
        "recovery",
        "approve",
        "1",
        "--plan",
        proposal["digest"].as_str().unwrap(),
        "--operator",
        "owner",
    ];
    refused_copy(&site, &command)?;
    let refusal = site.command(&command).stdin(Stdio::null()).output()?;
    assert!(!refusal.status.success());
    assert!(String::from_utf8(refusal.stderr)?.contains("terminal"));
    assert_eq!(state(&site)["state"], "proposed");
    assert_eq!(site.file("restarted"), "");
    let wrong = "0".repeat(64);
    command[4] = &wrong;
    assert!(!terminal(&site, &command)?.success());
    assert_eq!(site.file("restarted"), "");
    command[4] = proposal["digest"].as_str().unwrap();
    assert!(terminal(&site, &command)?.success());
    wait(|| state(&site)["state"] == "recovered");
    assert!(!terminal(&site, &command)?.success());
    wait(|| site.file("comments").contains("Recovery recovered"));
    assert_eq!(site.file("restarted"), "call\n");
    assert!(site.view(&["watch", "show", "1"])["recovered_at"].is_number());
    let history = String::from_utf8(site.command(&["audit", "export"]).output()?.stdout)?;
    let entries = history
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(
        entries
            .iter()
            .filter(|row| {
                row["action"] == "recovery-approval"
                    && row["decision"] == "approved"
                    && row["actor"] == "operator"
            })
            .count(),
        1
    );
    assert_eq!(site.view(&["audit", "verify"])["state"], "intact");
    Ok(())
}

fn refused_copy(site: &Site, command: &[&str]) -> Result<()> {
    let copy = tempfile::tempdir()?;
    let root = copy.path();
    fs::create_dir(root.join("state"))?;
    fs::copy(site.root.join("factory.json"), root.join("factory.json"))?;
    let path = root.join("state/factory.sqlite3");
    rusqlite::Connection::open(site.root.join("state/factory.sqlite3"))?
        .execute("VACUUM INTO ?1", [path.to_str().unwrap()])?;
    let db = rusqlite::Connection::open(path)?;
    let snapshot = || -> rusqlite::Result<Vec<Vec<rusqlite::types::Value>>> {
        let mut saved = Vec::new();
        for table in ["recoveries", "recovery_events", "runs"] {
            let mut query = db.prepare(&format!("SELECT * FROM {table} ORDER BY 1"))?;
            let columns = query.column_count();
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                saved.push(
                    (0..columns)
                        .map(|i| row.get(i))
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                );
            }
        }
        Ok(saved)
    };
    let before = snapshot()?;
    let result = site
        .command(command)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("terminal"));
    assert_eq!(snapshot()?, before);
    assert!(!root.join("state/deployments").exists());
    assert!(!root.join("restarted").exists());
    Ok(())
}

#[test]
fn stale_watcher_can_be_restarted_on_a_copy() -> Result<()> {
    let mut site = Site::new("normal")?;
    site.launch()?;
    site.stop(Signal::SIGTERM)?;
    let original = site.root.join("original-state");
    fs::rename(site.root.join("state"), &original)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(site.root.join("state"))?;
    let path = site.root.join("state/factory.sqlite3");
    rusqlite::Connection::open(original.join("factory.sqlite3"))?
        .execute("VACUUM INTO ?1", [path.to_str().unwrap()])?;
    rusqlite::Connection::open(path)?.execute_batch("UPDATE watcher SET beat=1,off_at=NULL")?;
    let answer = site.view(&["console", "data", "decisions"]);
    let stopped = &answer["data"]["groups"]["blocking"]["items"][0];
    assert_eq!(stopped["kind"], "watcher_stopped");
    assert_eq!(
        stopped["options"][0]["command"],
        format!(
            "metaphor-factory --config {} watch run",
            metaphor_factory::commands::quote(
                site.root
                    .canonicalize()?
                    .join("factory.json")
                    .to_str()
                    .unwrap()
            )
        )
    );
    site.launch()?;
    assert!(
        !site
            .view(&["console", "data", "decisions"])
            .to_string()
            .contains("watcher_stopped")
    );
    site.stop(Signal::SIGTERM)?;
    Ok(())
}
