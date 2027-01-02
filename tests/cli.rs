use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

fn factory(config: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .arg("--config")
        .arg(config)
        .args(args)
        .output()?)
}

#[cfg(unix)]
#[test]
fn plan_checks_policy_and_shows_gate_order_without_loading_config() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("absent.json");
    let policy_path = dir.path().join("policy.json");
    let policy_arg = policy_path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("policy path"))?;
    let mut policy = json!({
        "version": 1,
        "write_paths": ["docs/"],
        "attempts": 2,
        "timeout_seconds": 90,
        "gates": [
            {"name": "Native tests", "operation": {"kind": "native", "program": "cargo", "args": ["opaque-argument"]}},
            {"name": "Fixture health", "operation": {"kind": "orcargo", "command": "status", "config": "/fixture/orcargo.yaml", "target": "local"}}
        ]
    });
    fs::write(&policy_path, serde_json::to_vec(&policy)?)?;
    let result = factory(&config, &["plan", "--policy", policy_arg])?;
    ensure!(
        result.status.success(),
        "plan failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains("opaque-argument"));
    let plan: Value = serde_json::from_slice(&result.stdout)?;
    let steps = plan["steps"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("plan steps"))?;
    assert_eq!(steps.len(), 5);
    assert_eq!(steps[0]["kind"], "implement");
    assert_eq!(steps[1]["kind"], "native_gate");
    assert_eq!(steps[2]["kind"], "orcargo_gate");
    assert_eq!(steps[2]["depends_on"], "gate-0");
    assert_eq!(steps[3]["depends_on"], "gate-1");
    assert_eq!(steps[4]["kind"], "human_approval");
    assert_eq!(steps[4]["depends_on"], "review");
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);

    policy["gates"][1]["name"] = json!(" Native tests ");
    fs::write(&policy_path, serde_json::to_vec(&policy)?)?;
    let result = factory(&config, &["plan", "--policy", policy_arg])?;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("duplicate quality gate name"));

    policy["gates"][0]["operation"]["program"] = json!(" ");
    fs::write(&policy_path, serde_json::to_vec(&policy)?)?;
    let result = factory(&config, &["plan", "--policy", policy_arg])?;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("must be explicitly named"));
    Ok(())
}

#[test]
fn run_can_be_read_by_a_new_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;

    let registered = factory(
        &config,
        &[
            "run",
            "register",
            "--tracker",
            "metaphor-dit",
            "--issue",
            "13",
        ],
    )?;
    ensure!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let run: Value = serde_json::from_slice(&registered.stdout)?;
    let id = run
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow::anyhow!("missing run ID"))?;
    assert_eq!(
        run,
        json!({ "id": id, "task": { "tracker": "metaphor-dit", "issue": 13 }, "status": "registered" })
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&registered.stderr)?,
        json!({ "event": "run_registered", "run_id": id })
    );
    assert!(dir.path().join("state/factory.sqlite3").is_file());

    let reopened = factory(&config, &["run", "show", &id.to_string()])?;
    ensure!(
        reopened.status.success(),
        "{}",
        String::from_utf8_lossy(&reopened.stderr)
    );
    let run = {
        let mut expected = run;
        expected["remaining"] = json!({
            "version":1,"state":"not_started","seconds":null,
            "reason":"The stored policy is unavailable.","step":null,"basis":null
        });
        expected
    };
    assert_eq!(serde_json::from_slice::<Value>(&reopened.stdout)?, run);
    Ok(())
}

#[test]
fn audit_exports_metadata_without_local_paths_or_operator_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let registered = factory(
        &config,
        &["run", "register", "--tracker", "test-dit", "--issue", "42"],
    )?;
    ensure!(
        registered.status.success(),
        "could not register fixture run"
    );
    let db = rusqlite::Connection::open(dir.path().join("state/factory.sqlite3"))?;
    db.execute_batch(
        "INSERT INTO attempts(id, run_id, status, role, started_at, finished_at)
         VALUES (1, 1, 'completed', 'review', '2026-01-01 00:00:00', '2026-01-01 00:00:12');
         INSERT INTO attempt_events(attempt_id, name) VALUES (1, 'provider_completed');
         INSERT INTO reviews(run_id, attempt_id, revision, environment, policy, worktree, findings)
         VALUES (1, 1, 'tested-revision', 'fixture', 'policy-digest', '/private-path-canary', 0);
         INSERT INTO approvals(run_id, attempt_id, revision, policy, operator)
         VALUES (1, 1, 'tested-revision', 'policy-digest', 'private-operator-canary');",
    )?;
    db.execute_batch(
        "DROP TABLE attempt_models;
         DROP TABLE review_findings;
         ALTER TABLE reviews DROP COLUMN blocking_findings;
         PRAGMA user_version = 6;",
    )?;
    assert!(factory(&config, &["run", "audit", "1"])?.status.success());
    metaphor_factory::store::Store::open_for_write(&dir.path().join("state/factory.sqlite3"))?;
    let output = factory(&config, &["run", "audit", "1"])?;
    ensure!(output.status.success(), "could not export fixture audit");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("canary"));
    let audit: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(audit["run"]["task"]["issue"], 42);
    assert_eq!(audit["attempts"][0]["duration_seconds"], 12);
    assert_eq!(audit["attempts"][0]["event_count"], 1);
    assert_eq!(audit["review"]["environment"], "fixture");
    assert_eq!(audit["review"]["blocking_findings"], 0);
    assert_eq!(audit["approvals"][0]["revision"], "tested-revision");
    assert_eq!(audit["remaining_quota"], Value::Null);
    #[cfg(unix)]
    {
        let console = factory(&config, &["console", "show", "1"])?;
        ensure!(
            console.status.success(),
            "could not read fixture in the console"
        );
        let lines = String::from_utf8(console.stdout)?;
        assert!(lines.contains("Run 1  approved  DIT test-dit #42"));
        assert!(lines.contains("Review findings  0"));
        assert!(lines.contains("12s"));
        assert!(!lines.contains("canary"));
        let artifacts = dir.path().join("state/artifacts/run-1");
        fs::create_dir_all(&artifacts)?;
        let finding = |severity, summary, anchored| {
            json!({
                "id": severity, "severity": severity, "anchored": anchored, "category": "fixture",
                "file": "fixture.rs", "line": 7, "summary": summary,
                "failure_scenario": "An input reaches the fixture", "suggested_fix": "Validate the fixture"
            })
        };
        fs::write(
            artifacts.join("review-details.json"),
            serde_json::to_vec(&json!({
                "summary": "reviewed", "findings": [
                    finding("nit", "cosmetic fixture", true), finding("critical", "critical fixture", false),
                ],
            }))?,
        )?;
        let details = factory(&config, &["console", "show", "1", "--findings"])?;
        ensure!(details.status.success(), "could not display findings");
        let details = String::from_utf8(details.stdout)?;
        let critical = details
            .find("\n  critical\n")
            .ok_or_else(|| anyhow::anyhow!("missing critical group"))?;
        let nit = details
            .find("\n  nit\n")
            .ok_or_else(|| anyhow::anyhow!("missing nit group"))?;
        assert!(critical < nit);
        assert!(details.contains("fixture.rs:7 (unanchored)  critical fixture"));
        let legacy = factory(&config, &["console", "plan", "1"])?;
        assert!(!legacy.status.success());
        assert!(String::from_utf8_lossy(&legacy.stderr).contains("no execution plan recorded"));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn console_shows_gate_diagnostics_and_reads_legacy_receipts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let registered = factory(
        &config,
        &["run", "register", "--tracker", "test-dit", "--issue", "42"],
    )?;
    ensure!(registered.status.success(), "could not register the run");
    let artifacts = dir.path().join("state/artifacts/run-1");
    fs::create_dir_all(&artifacts)?;
    let revision = "a".repeat(40);
    fs::write(
        artifacts.join("gate-0.json"),
        serde_json::to_vec(&json!({
            "name": "legacy check", "revision": revision, "environment": "local",
            "outcome": "passed", "exit_code": 0, "orcargo": null,
        }))?,
    )?;

    let repo = tempfile::tempdir()?;
    let git = |args: &[&str]| -> Result<String> {
        let output = Command::new("git")
            .current_dir(repo.path())
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        ensure!(output.status.success(), "fixture Git command failed");
        Ok(String::from_utf8(output.stdout)?)
    };
    git(&["init", "-q"])?;
    git(&["commit", "--allow-empty", "-qm", "Create fixture revision"])?;
    let revision = git(&["rev-parse", "HEAD"])?.trim().to_owned().try_into()?;
    let gate: metaphor_factory::gates::Gate = serde_json::from_value(json!({
        "name": "test check",
        "operation": {
            "kind": "native", "program": "/bin/sh",
            "args": ["-c", "echo 'test fixture_failure ... FAILED' >&2; echo 'test rejects_expired_token ... FAILED' >&2; echo 'TOKEN=canary-synthetic-gate' >&2; exit 1"]
        },
    }))?;
    let mut receipt = gate.run(
        repo.path(),
        &revision,
        "local",
        std::time::Duration::from_secs(120),
        &std::sync::atomic::AtomicBool::new(false),
    )?;
    receipt.persist(&artifacts.join("gate-1.json"))?;
    let output = factory(&config, &["console", "show", "1"])?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let view = String::from_utf8(output.stdout)?;
    for item in [
        "legacy check",
        "fixture_failure",
        "test rejects_expired_token ... FAILED",
        "exit_nonzero",
        "Duration",
        "/bin/sh",
    ] {
        assert!(view.contains(item), "missing {item} in the gate console");
    }
    assert!(!view.contains("canary-synthetic-gate"));
    let audit = factory(&config, &["run", "audit", "1"])?;
    ensure!(audit.status.success(), "could not export the audit");
    let audit = String::from_utf8(audit.stdout)?;
    for local in [
        "fixture_failure",
        "rejects_expired_token",
        "gate-1.log",
        "/bin/sh",
        "canary-synthetic-gate",
    ] {
        assert!(!audit.contains(local), "audit included gate diagnostics");
    }
    let database = fs::read(dir.path().join("state/factory.sqlite3"))?;
    assert!(!String::from_utf8_lossy(&database).contains("canary-synthetic-gate"));
    Ok(())
}

#[test]
fn configuration_validation_does_not_create_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    for value in [
        "{",
        r#"{"version":2,"state_dir":"state"}"#,
        r#"{"version":1,"state_dir":""}"#,
        r#"{"version":1,"state_dir":"state","unexpected":true}"#,
    ] {
        fs::write(&config, value)?;
        let checked = factory(&config, &["check-config"])?;
        assert!(!checked.status.success());
        assert!(!dir.path().join("state").exists());
    }
    Ok(())
}

#[test]
fn resolves_existing_git_project_and_rejects_paths_outside_workspace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().canonicalize()?;
    let workspace = base.join("workspace");
    let project = workspace.join("storefront");
    fs::create_dir_all(&project)?;
    for repo in [&workspace, &project] {
        let init = Command::new("git")
            .args(["init", "-q"])
            .arg(repo)
            .output()?;
        ensure!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
    }

    let config = base.join("factory.json");
    fs::write(
        &config,
        r#"{
        "version": 1,
        "state_dir": "state",
        "workspaces": {
            "shop": { "root": "workspace", "source": "git", "environments": { "local": {} } }
        }
    }"#,
    )?;
    let select = |path| {
        factory(
            &config,
            &[
                "resolve",
                "--workspace",
                "shop",
                "--project",
                path,
                "--environment",
                "local",
            ],
        )
    };

    let selected = select("storefront")?;
    ensure!(
        selected.status.success(),
        "{}",
        String::from_utf8_lossy(&selected.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&selected.stdout)?,
        json!({
            "workspace_root": workspace,
            "project_root": project,
            "environment": "local",
            "orcargo": { "status": "unsupported" }
        })
    );
    let rejected = select("..")?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("outside the workspace root"));
    assert!(!base.join("state").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn queue_status_is_read_only_and_detects_the_worker_lease() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let config = directory.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let expected =
        json!({"worker_active":false,"running":0,"pending":0,"paused":0,"held":0,"decisions":0});
    let status = || -> Result<Value> {
        let output = factory(&config, &["queue", "status"])?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    assert_eq!(status()?, expected);
    assert!(!directory.path().join("state").exists());

    let db = directory.path().join("state/factory.sqlite3");
    let store = metaphor_factory::store::Store::open_for_write(&db)?;
    let worker = store.lock_queue()?;
    assert_eq!(status()?["worker_active"], true);
    drop(worker);
    assert_eq!(status()?, expected);
    let task = metaphor_factory::run::TaskRef::new("fixture".to_owned(), 1.try_into()?)?;
    let run = store.register(task)?.id;
    store.enqueue_run(run, "00000000000000000000000001", "{}")?;
    assert_eq!(status()?["pending"], 1);
    store.hold_queued(run, metaphor_factory::queue::QueueHold::InputsChanged)?;
    assert_eq!(status()?["held"], 1);
    store.set_queue_paused(run, true)?;
    assert_eq!(status()?["paused"], 1);
    store.set_queue_paused(run, false)?;
    assert_eq!(status()?["pending"], 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn unattended_work_requires_an_isolated_worker() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let config = fixture.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    for args in [
        ["queue", "work", "--scheduled", "--intake", "missing.json"].as_slice(),
        ["queue", "work", "--watch"].as_slice(),
    ] {
        let output = factory(&config, args)?;
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("unattended queue work requires an isolated worker")
        );
    }
    assert!(!fixture.path().join("state").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn plan_distinguishes_gate_resources_from_provider_budgets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version":1, "state_dir":"state",
            "provider_limits":{"run":{"attempts":4}},
            "resource_limits":{"counts":{"rust-build":2}}
        }))?,
    )?;
    let policy = dir.path().join("policy.json");
    fs::write(
        &policy,
        serde_json::to_vec(&json!({
            "version":1,"write_paths":["src"],"timeout_seconds":20,"attempts":1,
            "context":{"budget_bytes":4096},
            "slot":{"first_port":32000,"ports_per_slot":2,"count":3},
            "gates":[{"name":"build","resources":["rust-build"],
                "operation":{"kind":"native","program":"true","args":[]}}]
        }))?,
    )?;
    let result = factory(&config, &["plan", "--policy", &policy.to_string_lossy()])?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let plan: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(plan["implementation_attempts"], 1);
    assert_eq!(plan["context"]["budget_bytes"], 4096);
    assert_eq!(plan["gate_resources"]["build"], json!(["rust-build"]));
    assert_eq!(plan["slot"]["count"], 3);
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_pipe_cannot_raise_a_run_limit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(
        &config,
        r#"{"version":1,"state_dir":"state","limits":{"day":{"attempts":1}}}"#,
    )?;
    let result = factory(
        &config,
        &[
            "run",
            "raise-limit",
            "1",
            "--scope",
            "day",
            "--metric",
            "attempts",
            "--value",
            "2",
            "--reason",
            "one review",
            "--operator",
            "owner",
        ],
    )?;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("interactive operator"));
    assert!(!dir.path().join("state").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn restart_and_queue_start_cannot_bypass_an_offline_stop() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let result = factory(&config, &["stop", "--all", "--reason", "owner drill"])?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!dir.path().join("state/factory.sqlite3").exists());
    assert!(factory(&config, &["queue", "start"])?.status.success());
    assert!(
        !factory(&config, &["start", "--all", "--operator", "owner"])?
            .status
            .success()
    );
    for args in [
        &["queue", "status"][..],
        &["queue", "work", "--scheduled", "--intake", "missing"],
        &["console"],
    ] {
        let result = factory(&config, args)?;
        assert!(result.status.success());
        assert!(String::from_utf8_lossy(&result.stdout).contains("owner drill"));
    }
    let direct = factory(
        &config,
        &[
            "run",
            "execute",
            "1",
            "--workspace",
            "example",
            "--project",
            ".",
            "--environment",
            "local",
            "--base",
            "missing",
            "--policy",
            "missing",
            "--task",
            "missing",
        ],
    )?;
    assert!(!direct.status.success());
    assert!(String::from_utf8_lossy(&direct.stderr).contains("owner drill"));
    let flag = dir.path().join("state/stop-all");
    fs::remove_file(&flag)?;
    std::os::unix::fs::symlink("missing", flag)?;
    let status: Value = serde_json::from_slice(&factory(&config, &["queue", "status"])?.stdout)?;
    assert_eq!(status["stopped"], true);
    assert!(
        status["stop_reason"]
            .as_str()
            .is_some_and(|s| s.contains("unreadable"))
    );
    fs::write(dir.path().join("state/factory.sqlite3"), b"broken database")?;
    let status = factory(&config, &["queue", "status"])?;
    assert!(status.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&status.stdout)?["stopped"],
        true
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn agent_catalogue_and_policy_checks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("absent.json");
    let list: Value = serde_json::from_slice(&factory(&config, &["agent", "list"])?.stdout)?;
    let agents = list.as_array().ok_or_else(|| anyhow::anyhow!("list"))?;
    assert_eq!(agents.len(), 16);
    assert!(factory(&config, &["agent", "check"])?.status.success());
    for id in [
        "product-analyst",
        "lead-architect",
        "architecture-critic",
        "finding-critic",
        "domain-expert",
        "backend-engineer",
        "frontend-engineer",
        "mobile-engineer",
        "database-engineer",
        "infrastructure-engineer",
        "security-engineer",
        "quality-engineer",
        "code-reviewer",
        "release-manager",
        "incident-responder",
        "technical-writer",
    ] {
        let show = factory(&config, &["agent", "show", id])?;
        let file: Value = serde_json::from_slice(&show.stdout)?;
        assert_eq!(file["id"], id);
        assert!(agents.iter().any(|a| a["id"] == id));
        assert_eq!(file["sha256"].as_str().map(str::len), Some(64));
    }
    let path = dir.path().join("review.json");
    let arg = path.to_str().unwrap();
    let mut file: Value =
        serde_json::from_str(include_str!("../agents/quality/security-engineer.json"))?;
    fs::write(&path, serde_json::to_vec(&file)?)?;
    assert!(factory(&config, &["agent", "check", arg])?.status.success());
    file["tool_permissions"]["review"] = json!("filtered_read");
    fs::write(&path, serde_json::to_vec(&file)?)?;
    let default = factory(&config, &["agent", "check", arg])?;
    assert!(!default.status.success());
    check_review_refusal(&default, arg, "assumed", true);
    assert!(String::from_utf8_lossy(&default.stderr).contains(&format!(
        "metaphor-factory --config {} agent check",
        metaphor_factory::commands::quote(config.to_str().unwrap())
    )));
    let policy = dir.path().join("policy.json");
    let policy_arg = policy.to_str().unwrap();
    let mut doc = json!({
        "version":1,"write_paths":["src"],"timeout_seconds":10,"attempts":1,
        "review":{"mode":"context"},
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
    });
    fs::write(&policy, serde_json::to_vec(&doc)?)?;
    assert!(
        factory(&config, &["agent", "check", arg, "--policy", policy_arg])?
            .status
            .success()
    );
    doc["review"]["mode"] = json!("patch_only");
    fs::write(&policy, serde_json::to_vec(&doc)?)?;
    let explicit = factory(&config, &["agent", "check", arg, "--policy", policy_arg])?;
    assert_eq!(explicit.status.code(), default.status.code());
    check_review_refusal(&explicit, arg, "policy", true);
    doc["review"]["mode"] = json!("context");
    for assignments in [
        json!({"implement":"security-engineer"}),
        json!({"review":"database-engineer"}),
        json!({"review":"missing"}),
    ] {
        doc["agents"] = assignments;
        fs::write(&policy, serde_json::to_vec(&doc)?)?;
        assert!(
            !factory(&config, &["plan", "--policy", policy_arg])?
                .status
                .success()
        );
    }
    Ok(())
}

#[cfg(unix)]
fn check_review_refusal(output: &Output, file: &str, detail: &str, policy_help: bool) {
    let error = String::from_utf8_lossy(&output.stderr);
    for expected in [
        "agent permissions exceed the policy or provider profile",
        "security-engineer",
        "tool_permissions.review = filtered_read",
        detail,
    ] {
        assert!(error.contains(expected), "{error}");
    }
    if policy_help {
        assert!(
            error.contains("patch_only") && error.contains("context"),
            "{error}"
        );
        assert!(
            error.contains(&format!(
                "agent check '{}' --policy POLICY",
                file.replace('\'', "'\\''")
            )),
            "{error}"
        );
    } else {
        assert!(!error.contains("--policy"), "{error}");
    }
}

#[cfg(unix)]
#[test]
fn agent_check_explains_the_codex_reviewer_profile() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    let candidate = dir.path().join("review.json");
    let policy = dir.path().join("policy.json");
    fs::write(
        &config,
        r#"{"version":1,"state_dir":"state","providers":[
            {"id":"writer","adapter":"claude","roles":["implement"]},
            {"id":"reader","adapter":"codex","roles":["review"]}]}"#,
    )?;
    let mut file: Value =
        serde_json::from_str(include_str!("../agents/quality/security-engineer.json"))?;
    file["tool_permissions"]["review"] = json!("filtered_read");
    fs::write(&candidate, serde_json::to_vec(&file)?)?;
    let doc = json!({
        "version":1,"write_paths":["src"],"timeout_seconds":10,"attempts":1,
        "review":{"mode":"patch_only"},
        "providers":{"current":{
            "implement":{"provider":"writer","model":"sample","accepted_tool_version":"1"},
            "review":{"provider":"reader","model":"sample","accepted_tool_version":"1"}
        }},
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
    });
    let arg = candidate.to_str().unwrap();
    fs::write(&policy, serde_json::to_vec(&doc)?)?;
    let output = factory(
        &config,
        &["agent", "check", arg, "--policy", policy.to_str().unwrap()],
    )?;
    assert!(!output.status.success());
    check_review_refusal(
        &output,
        arg,
        "Codex reviewer profile has no file tools",
        false,
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("patch_only"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn imported_instructions_are_pinned_scanned_and_bounded() -> Result<()> {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    let path = dir.path().join("guide.md");
    for (text, valid) in [
        ("Check rollback steps.".to_owned(), true),
        ("-----BEGIN PRIVATE KEY-----".to_owned(), false),
        ("x".repeat(65537), false),
    ] {
        fs::write(&path, &text)?;
        let mut hash = String::new();
        for byte in Sha256::digest(text.as_bytes()) {
            use std::fmt::Write;
            write!(hash, "{byte:02x}")?;
        }
        fs::write(
            &config,
            serde_json::to_vec(&json!({
                "version":1,"state_dir":"state",
                "agents":[{"id":"local","version":"2","path":"guide.md","sha256":hash,"capability":"review"}]
            }))?,
        )?;
        let result = factory(&config, &["agent", "show", "local"])?;
        assert_eq!(result.status.success(), valid);
        if valid {
            let shown: Value = serde_json::from_slice(&result.stdout)?;
            assert_eq!(shown["sha256"], hash);
            assert_eq!(shown["instructions"], text);
            fs::write(&path, "Other instructions.")?;
            assert!(!factory(&config, &["agent", "check"])?.status.success());
        } else {
            assert!(!String::from_utf8_lossy(&result.stderr).contains(&text));
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn local_messages_and_duties_are_readable_without_providers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("factory.json");
    let duties: Value = serde_json::from_slice(&factory(&config, &["agent", "duties"])?.stdout)?;
    assert_eq!(duties.as_array().unwrap().len(), 6);
    fs::write(&config, r#"{"version":1,"state_dir":"state"}"#)?;
    let registered = factory(
        &config,
        &["run", "register", "--tracker", "fixture", "--issue", "1"],
    )?;
    ensure!(registered.status.success());
    let read = || factory(&config, &["run", "messages", "1", "--json"]);
    assert_eq!(serde_json::from_slice::<Value>(&read()?.stdout)?, json!([]));
    let db = rusqlite::Connection::open(dir.path().join("state/factory.sqlite3"))?;
    db.execute_batch(
        "INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reason,evidence)
        VALUES(1,'objection','tester','implementer','handover','Missing criterion','{}')",
    )?;
    let rows: Value = serde_json::from_slice(&read()?.stdout)?;
    assert_eq!(rows[0]["reason"], "Missing criterion");
    let text = String::from_utf8(factory(&config, &["run", "messages", "1"])?.stdout)?;
    assert!(text.contains("tester -> implementer") && text.contains("Missing criterion"));
    let audit: Value = serde_json::from_slice(&factory(&config, &["run", "audit", "1"])?.stdout)?;
    assert_eq!(audit["team"]["open_disagreements"], 1);
    assert!(!audit.to_string().contains("Missing criterion"));
    Ok(())
}
