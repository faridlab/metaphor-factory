#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};
use metaphor_factory::{
    dit::Tracker,
    finding_decisions::{DecisionInput, Disposition as FindingDisposition},
    handoff::Revision,
    provider::{
        Adapter, AuthStatus, Capabilities, Event, Invocation, ProviderError, Request, Role,
    },
    review::Finding,
    run::TaskRef,
    store::Store,
    workflow::{self, Inputs, Policy, WorkflowError},
};
use serde_json::json;

mod live;
mod support;

#[path = "fixtures/hidden.rs"]
mod hidden;

#[path = "fixtures/repairs.rs"]
mod repairs;

#[path = "fixtures/settle.rs"]
mod settle;

struct FixtureProvider<'a> {
    script: &'static str,
    cancel_on_start: Option<&'a AtomicBool>,
}

impl Adapter for FixtureProvider<'_> {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        Ok(Capabilities {
            features: metaphor_factory::provider::Features::default(),
            version: "fixture".to_owned(),
            roles: vec![Role::Implement, Role::Review],
            authentication: AuthStatus::Unknown,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        let mut command = Command::new("sh");
        command
            .args(["-c", self.script])
            .current_dir(request.checkout);
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        if line.trim_end() == r#"{"fixture":"disconnected"}"# {
            return Ok(Some(Event::Disconnected { usage: None }));
        }
        let event = serde_json::from_str(line)?;
        if matches!(event, Event::Started { .. })
            && let Some(cancel) = self.cancel_on_start
        {
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(Some(event))
    }
}

const CHANGE: &str = r#"cat >/dev/null; echo changed > answer.txt; printf '%s\n' '{"event":"started","session":"implementation"}' '{"event":"completed","output":"updated"}'"#;
const REVIEW: &str = r#"cat >/dev/null; printf '%s\n' '{"event":"started","session":"review"}' '{"event":"completed","output":"{\"summary\":\"checked\",\"findings\":[]}"}'"#;
const CANCEL: &str =
    r#"cat >/dev/null; printf '%s\n' '{"event":"started","session":"waiting"}'; sleep 10"#;

fn command(path: &Path, tool: &str, args: &[&str]) -> Result<String> {
    let result = Command::new(tool)
        .env_remove("DIT_WORKSPACE")
        .current_dir(path)
        .args(args)
        .output()?;
    ensure!(
        result.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

fn initialize_source(source: &Path) -> Result<Revision> {
    fs::create_dir(source)?;
    command(source, "git", &["init", "-q"])?;
    command(source, "git", &["config", "user.name", "Factory Fixture"])?;
    command(
        source,
        "git",
        &["config", "user.email", "fixture@example.invalid"],
    )?;
    command(
        source,
        "git",
        &["commit", "--allow-empty", "-qm", "Create fixture"],
    )?;
    Ok(command(source, "git", &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

fn policy(gate: &str) -> Result<Policy> {
    Ok(Policy::decode(&serde_json::to_vec(&json!({
        "version": 1, "write_paths": ["answer.txt"], "timeout_seconds": 120,
        "commit_subject": "Update the fixture answer",
        "attempts": 2, "gates": [{"name":"required check", "operation":{"kind":"native", "program":gate, "args":[]}}]
    }))?)?)
}

fn confirm_review(
    result: Result<workflow::ReviewReady, WorkflowError>,
    store: &Store,
    tracker: &Tracker<'_>,
    issues: &Path,
    issue: u32,
) -> Result<()> {
    let ready = result?;
    assert!(ready.handoff.is_file());
    assert_eq!(ready.review.findings.len(), 0);
    assert_eq!(
        command(&ready.worktree, "git", &["log", "-1", "--format=%s"])?.trim(),
        "Update the fixture answer"
    );
    let (approval, publication) =
        store.approve_for_publication(ready.run, ready.tested, "fixture operator")?;
    assert_eq!(approval.operator, "fixture operator");
    assert!(matches!(
        store.audit(ready.run)?.dit_publication,
        Some(metaphor_factory::audit::PublicationStatus::Pending)
    ));
    let evidence = format!(
        "Human approval by {} for Factory run {} at {}. Policy digest: {}. Factory receipt: {}.",
        approval.operator,
        approval.run.get(),
        approval.tested.as_str(),
        approval.policy,
        publication.key
    );
    // Simulate the DIT comment succeeding before the process can close the issue.
    command(
        issues,
        "dit",
        &["issue", "comment", &publication.issue, &evidence],
    )?;
    tracker.publish_approval(
        issue.try_into()?,
        &publication.issue,
        &publication.key,
        &approval,
        true,
        metaphor_factory::presence::Check {
            store,
            run: ready.run,
            settings: None,
        },
    )?;
    tracker.publish_approval(
        issue.try_into()?,
        &publication.issue,
        &publication.key,
        &approval,
        true,
        metaphor_factory::presence::Check {
            store,
            run: ready.run,
            settings: None,
        },
    )?;
    let details = command(issues, "dit", &["issue", "show", &publication.issue])?;
    assert_eq!(details.matches(&publication.key).count(), 1);
    store.record_publication(ready.run, &publication.key)?;
    assert!(matches!(
        store.audit(ready.run)?.dit_publication,
        Some(metaphor_factory::audit::PublicationStatus::Published)
    ));
    Ok(())
}

#[test]
#[ignore = "requires Git and the installed DIT CLI"]
fn workflow_tests_gates_review_approval_retry_and_cancellation() -> Result<()> {
    let test = "workflow_tests_gates_review_approval_retry_and_cancellation";
    let Some(fixture) = support::dit_fixture(test)? else {
        return Ok(());
    };
    let root = fixture.as_path();
    let source = root.join("source");
    let issues = root.join("issues");
    fs::create_dir(&issues)?;
    let base = initialize_source(&source)?;
    command(&issues, "dit", &["init"])?;
    let tracker = Tracker::Checkout(&issues);
    let store = Store::open_for_write(&root.join("state.sqlite3"))?;

    for (number, (script, gate, expected)) in [
        (CHANGE, "true", "review"),
        (CHANGE, "false", "gate"),
        ("cat >/dev/null; exit 1", "true", "retry"),
        (CANCEL, "true", "cancel"),
    ]
    .into_iter()
    .enumerate()
    {
        let number = u32::try_from(number + 1)?;
        command(
            &issues,
            "dit",
            &["issue", "new", &format!("Fixture case {number}")],
        )?;
        let record = store.register(TaskRef::new("fixture-dit".to_owned(), number.try_into()?)?)?;
        let policy = policy(gate)?;
        let cancellation = AtomicBool::new(false);
        let mut implement = FixtureProvider {
            script,
            cancel_on_start: (expected == "cancel").then_some(&cancellation),
        };
        let mut review = FixtureProvider {
            script: REVIEW,
            cancel_on_start: None,
        };
        let result = workflow::execute(
            &store,
            &tracker,
            &Inputs {
                run: record.id,
                source: &source,
                workspace_root: root,
                expected_base: &base,
                scope: Path::new("."),
                state_dir: root,
                environment: "fixture",
                task: "Set answer.txt to changed",
                brief: None,
                policy: &policy,
                orcargo: None,
                worker: None,
            },
            &mut implement,
            &mut review,
            &cancellation,
        );
        let saved_plan = root
            .join("artifacts")
            .join(format!("run-{}", record.id.get()))
            .join("plan.json");
        let recorded_plan: serde_json::Value = serde_json::from_slice(&fs::read(saved_plan)?)?;
        assert_eq!(recorded_plan, serde_json::to_value(policy.plan())?);
        match expected {
            "review" => confirm_review(result, &store, &tracker, &issues, number)?,
            "gate" => assert!(matches!(result, Err(WorkflowError::GateHeld(_)))),
            "retry" => assert!(matches!(result, Err(WorkflowError::Exhausted(_)))),
            "cancel" => assert!(matches!(result, Err(WorkflowError::Cancelled))),
            _ => anyhow::bail!("unexpected fixture case"),
        }
        let status = command(&issues, "dit", &["issue", "show", &format!("#{number}")])?;
        if let Some(stop) = store.audit(record.id)?.stop {
            assert!(status.contains(&stop.reason));
        }
        assert!(status.contains(if expected == "review" {
            "status: done"
        } else {
            "status: todo"
        }));
        if expected == "retry" {
            assert_eq!(store.attempts(record.id)?.len(), 2);
        }
    }
    assert_eq!(
        command(&source, "git", &["rev-parse", "HEAD"])?.trim(),
        base.as_str()
    );
    assert!(!source.join("answer.txt").exists());
    Ok(())
}

#[test]
#[ignore = "requires the installed Metaphor and DIT CLIs"]
fn metaphor_completion_runs_after_review_and_blocks_approval_on_failure() -> Result<()> {
    let test = "metaphor_completion_runs_after_review_and_blocks_approval_on_failure";
    let Some(fixture) = support::dit_fixture(test)? else {
        return Ok(());
    };
    let root = fixture.as_path();
    let source = root.join("source");
    let issues = root.join("issues");
    let base = initialize_source(&source)?;
    command(
        &source,
        "git",
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/factory-fixture.git",
        ],
    )?;
    fs::write(root.join("metaphor.yaml"), "version: 1\nprojects: []\n")?;
    fs::create_dir(&issues)?;
    command(&issues, "dit", &["init"])?;
    let store = Store::open_for_write(&root.join("state.sqlite3"))?;
    let tracker = Tracker::Checkout(&issues);
    let policy = Policy::decode(&serde_json::to_vec(&json!({
        "version": 1, "write_paths": ["answer.txt"], "timeout_seconds": 120, "attempts": 1,
        "metaphor_done": true,
        "gates": [{"name":"answer exists", "operation":{"kind":"native", "program":"test", "args":["-s", "answer.txt"]}}]
    }))?)?;
    for (index, (check, expected)) in [("true", "passed"), ("false", "failed")]
        .into_iter()
        .enumerate()
    {
        let number = u32::try_from(index + 1)?;
        command(&issues, "dit", &["issue", "new", "Verify completion gate"])?;
        fs::write(
            root.join("metaphor.done.json"),
            serde_json::to_vec(&json!({
                "repos": {"factory-fixture": {"run": [[check]]}},
                "phone_max_width": 500,
                "desktop_min_width": 1000
            }))?,
        )?;
        let run = store.register(TaskRef::new("fixture-dit".to_owned(), number.try_into()?)?)?;
        let result = workflow::execute(
            &store,
            &tracker,
            &Inputs {
                run: run.id,
                source: &source,
                workspace_root: root,
                expected_base: &base,
                scope: Path::new("."),
                state_dir: root,
                environment: "fixture",
                task: "Set answer.txt to changed",
                brief: None,
                policy: &policy,
                orcargo: None,
                worker: None,
            },
            &mut FixtureProvider {
                script: CHANGE,
                cancel_on_start: None,
            },
            &mut FixtureProvider {
                script: REVIEW,
                cancel_on_start: None,
            },
            &AtomicBool::new(false),
        );
        let artifact = root
            .join("artifacts")
            .join(format!("run-{}", run.id.get()))
            .join("completion.json");
        ensure!(
            artifact.is_file(),
            "missing completion receipt: {:?}",
            result.as_ref().err()
        );
        let receipt: serde_json::Value = serde_json::from_slice(&fs::read(artifact)?)?;
        assert_eq!(receipt["outcome"], expected);
        let audit = store.audit(run.id)?;
        let reviewed = audit
            .review
            .ok_or_else(|| anyhow::anyhow!("missing review"))?;
        assert_eq!(receipt["revision"], reviewed.revision);
        let approval = store.approve(run.id, reviewed.revision.try_into()?, "fixture operator");
        if expected == "passed" {
            result?;
            approval?;
        } else {
            assert!(matches!(result, Err(WorkflowError::GateHeld(_))));
            assert!(matches!(
                approval,
                Err(metaphor_factory::approval::ApprovalError::CompletionRequired)
            ));
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires authenticated Codex and Claude Code plus network access"]
fn live_provider_workflow_reaches_human_review_on_a_synthetic_task() -> Result<()> {
    use metaphor_factory::{claude::Claude, codex::Codex};

    live::requested("live_provider_workflow_reaches_human_review_on_a_synthetic_task")?;
    let test = "live_provider_workflow_reaches_human_review_on_a_synthetic_task";
    let Some(fixture) = support::dit_fixture(test)? else {
        return Ok(());
    };
    let root = fixture.as_path();
    let source = root.join("source");
    let issues = root.join("issues");
    let base = initialize_source(&source)?;
    fs::create_dir(&issues)?;
    command(&issues, "dit", &["init"])?;
    command(
        &issues,
        "dit",
        &["issue", "new", "Synthetic implementation and review"],
    )?;
    let store = Store::open_for_write(&root.join("state.sqlite3"))?;
    let run = store.register(TaskRef::new("fixture-dit".to_owned(), 1.try_into()?)?)?;
    let policy = Policy::decode(&serde_json::to_vec(&json!({
        "version": 1, "write_paths": ["answer.txt"], "timeout_seconds": 90, "attempts": 1,
        "gates": [{"name":"answer exists", "operation":{"kind":"native", "program":"test", "args":["-s", "answer.txt"]}}]
    }))?)?;
    let result = workflow::execute(
        &store,
        &Tracker::Checkout(&issues),
        &Inputs {
            run: run.id,
            source: &source,
            workspace_root: root,
            expected_base: &base,
            scope: Path::new("."),
            state_dir: root,
            environment: "synthetic",
            task: "Create answer.txt containing the single line factory-smoke followed by a newline, as the only change.",
            brief: None,
            policy: &policy,
            orcargo: None,
            worker: None,
        },
        &mut Codex::default(),
        &mut Claude::default(),
        &AtomicBool::new(false),
    )?;
    assert_eq!(
        fs::read_to_string(result.worktree.join("answer.txt"))?,
        "factory-smoke\n"
    );
    assert!(result.handoff.is_file());
    assert!(command(&issues, "dit", &["issue", "show", "#1"])?.contains("status: review"));
    Ok(())
}

#[test]
#[ignore = "requires the installed DIT CLI"]
fn independent_weakened_check_finding_blocks_approval() -> Result<()> {
    let test = "independent_weakened_check_finding_blocks_approval";
    let Some(fixture) = support::dit_fixture(test)? else {
        return Ok(());
    };
    let root = fixture.as_path();
    let source = root.join("source");
    initialize_source(&source)?;
    fs::write(
        source.join("answer.test.ts"),
        "it('answers', () => {\n  expect(answer).toBe(true);\n});\n",
    )?;
    command(&source, "git", &["add", "answer.test.ts"])?;
    command(&source, "git", &["commit", "-qm", "Add fixture assertion"])?;
    let base = command(&source, "git", &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    let issues = root.join("issues");
    fs::create_dir(&issues)?;
    command(&issues, "dit", &["init"])?;
    command(&issues, "dit", &["issue", "new", "Check approval guard"])?;
    let store = Store::open_for_write(&root.join("state.sqlite3"))?;
    let run = store.register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?;
    let policy = Policy::decode(&serde_json::to_vec(&json!({
        "version":1, "write_paths":["answer.test.ts"], "timeout_seconds":120, "attempts":1,
        "review":{"blocking_severity":"critical"},
        "gates":[{"name":"fixture", "operation":{"kind":"native", "program":"true","args":[]}}]
    }))?)?;
    let ready = workflow::execute(
        &store,
        &Tracker::Checkout(&issues),
        &Inputs {
            run: run.id,
            source: &source,
            workspace_root: root,
            expected_base: &base,
            scope: Path::new("."),
            state_dir: root,
            environment: "fixture",
            task: "Change the fixture",
            brief: None,
            policy: &policy,
            orcargo: None,
            worker: None,
        },
        &mut FixtureProvider {
            script: r#"cat >/dev/null; printf "it.skip('answers', () => {});\n" > answer.test.ts; printf '%s\n' '{"event":"started","session":"fixture"}' '{"event":"completed","output":"updated"}'"#,
            cancel_on_start: None,
        },
        &mut FixtureProvider {
            script: REVIEW,
            cancel_on_start: None,
        },
        &AtomicBool::new(false),
    )?;
    assert!(ready.review.blocks_approval());
    let history = command(&issues, "dit", &["issue", "show", "#1"])?;
    assert!(history.contains("status: review"));
    assert!(history.contains("blocking finding") && history.contains(ready.tested.as_str()));
    assert!(!history.contains("ready for review"));
    assert_eq!(store.audit(run.id)?.run.status.as_str(), "changes_required");
    assert!(matches!(
        store.approve(run.id, ready.tested.clone(), "fixture"),
        Err(metaphor_factory::approval::ApprovalError::Unresolved(_))
    ));
    for finding in &ready.review.findings {
        if let Finding::Structured(finding) = finding {
            store.decide_finding(
                run.id,
                &DecisionInput {
                    finding: &finding.id,
                    revision: &ready.tested,
                    operator: "fixture",
                    reason: "Intentional synthetic change",
                    disposition: FindingDisposition::Accept,
                    confirmation: Some(&finding.details.summary),
                },
            )?;
        }
    }
    assert_eq!(store.run(run.id)?.status.as_str(), "awaiting_approval");
    let approval = store.approve(run.id, ready.tested, "fixture")?;
    Tracker::Checkout(&issues).complete(
        1.try_into()?,
        &approval,
        metaphor_factory::presence::Check {
            store: &store,
            run: run.id,
            settings: None,
        },
    )?;
    let evidence = command(&issues, "dit", &["issue", "show", "#1"])?;
    assert!(evidence.contains(&format!(
        "Accepted findings by severity: critical={}.",
        ready.review.findings.len()
    )));
    assert!(!evidence.contains("Intentional synthetic change"));
    Ok(())
}

fn repair_policy(limit: u8, program: &str, args: &[&str]) -> Result<Policy> {
    Ok(Policy::decode(&serde_json::to_vec(&json!({
        "version":1, "write_paths":["src"], "timeout_seconds":120, "attempts":2,
        "remediation":{"gate_attempts":limit},
        "gates":[
            {"name":"source exists","operation":{"kind":"native","program":"test","args":["-s","src/main.c"]}},
            {"name":"compile","operation":{"kind":"native","program":program,"args":args}}
        ]
    }))?)?)
}

#[test]
fn gate_isolation_is_explicit_in_the_plan_and_never_defaults_on_typos() -> Result<()> {
    let local = serde_json::to_value(policy("true")?.plan())?;
    assert_eq!(local["gate_isolation"], "trusted_local");
    assert!(
        local["gate_guarantee"]
            .as_str()
            .is_some_and(|s| s.contains("host"))
    );
    let mut document = json!({
        "version":1, "write_paths":["src"], "timeout_seconds":5, "attempts":1,
        "gate_isolation":"container", "remediation":{"gate_attempts":1},
        "gates":[{"name":"check","baseline":"observe","operation":{"kind":"native","program":"true","args":[]}}]
    });
    let policy = Policy::decode(&serde_json::to_vec(&document)?)?;
    let plan = serde_json::to_value(policy.plan())?;
    assert_eq!(plan["gate_isolation"], "container");
    let guarantee = plan["gate_guarantee"].as_str().unwrap_or_default();
    for detail in ["non-root", "no network", "worktree", "memory"] {
        assert!(guarantee.contains(detail));
    }
    for invalid in ["restricted_local", "containers"] {
        document["gate_isolation"] = json!(invalid);
        assert!(Policy::decode(&serde_json::to_vec(&document)?).is_err());
    }
    Ok(())
}

fn slot_policy() -> serde_json::Value {
    json!({
        "version":1,"write_paths":["src"],"timeout_seconds":120,"attempts":1,
        "slot":{"first_port":24000,"ports_per_slot":4,"count":2},
        "gates":[{"name":"build","resources":["rust-build"],
                  "operation":{"kind":"native","program":"true","args":[]}}]
    })
}

#[test]
fn explicit_container_policy_rejects_a_host_slot() -> Result<()> {
    let mut document = slot_policy();
    document["gate_isolation"] = json!("container");
    let Err(error) = Policy::decode(&serde_json::to_vec(&document)?) else {
        anyhow::bail!("container policy accepted a slot");
    };
    let message = error.to_string();
    for reason in ["slot", "container", "network", "cache", "temporary"] {
        assert!(message.contains(reason), "{message}");
    }
    Ok(())
}

#[test]
fn worker_forced_container_refuses_a_local_slot_before_the_lease() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let policy = Policy::decode(&serde_json::to_vec(&slot_policy())?)?;
    let plan = serde_json::to_value(policy.plan())?;
    assert_eq!(plan["gate_isolation"], "trusted_local");
    assert_eq!(plan["slot"]["first_port"], 24000);
    assert_eq!(plan["gate_resources"]["build"], json!(["rust-build"]));
    let worker = fixture_worker(root)?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let _lease = store.lock_workflow(run)?;
    let error = workflow::execute(
        &store,
        &Tracker::Checkout(root),
        &Inputs {
            run,
            source: root,
            workspace_root: root,
            expected_base: &Revision::try_from("a".repeat(40))?,
            scope: Path::new("."),
            state_dir: root,
            environment: "fixture",
            task: "fixture",
            brief: None,
            policy: &policy,
            orcargo: None,
            worker: Some(&worker),
        },
        &mut FixtureProvider {
            script: CHANGE,
            cancel_on_start: None,
        },
        &mut FixtureProvider {
            script: REVIEW,
            cancel_on_start: None,
        },
        &AtomicBool::new(false),
    )
    .err()
    .ok_or_else(|| anyhow::anyhow!("worker accepted a slot"))?;
    assert_eq!(
        error.to_string(),
        policy.verify_worker().unwrap_err().to_string()
    );
    assert!(error.to_string().contains("no network"));
    assert!(store.attempts(run)?.is_empty());
    Ok(())
}

#[test]
fn repair_limit_is_optional_bounded_and_visible_in_the_plan() -> Result<()> {
    let plan = serde_json::to_value(repair_policy(5, "false", &[])?.plan())?;
    assert_eq!(plan["remediation"]["gate_attempts"], 5);
    assert_eq!(plan["remediation"]["rounds"], json!([1, 2, 3, 4, 5, 6]));
    assert!(repair_policy(6, "false", &[]).is_err());
    for policy in [policy("false")?, repair_policy(0, "false", &[])?] {
        assert!(
            serde_json::to_value(policy.plan())?
                .get("remediation")
                .is_none()
        );
    }
    Ok(())
}

#[test]
fn oversized_recorded_findings_are_refused_before_publication() -> Result<()> {
    with_fixture_tracker(
        "oversized_recorded_findings_are_refused_before_publication",
        || {
            let finding = json!({
                "severity":"minor", "category":"test", "file":null, "line":null,
                "summary":"check", "failure_scenario":"failure", "suggested_fix":"change"
            });
            let report = json!({"summary":"checked", "findings":vec![finding; 1200]});
            let event = json!({"event":"completed", "output":report.to_string()});
            assert!(event.to_string().len() < 256 * 1024);
            review_fixture(&event, None, |store, run, result| {
                assert!(matches!(
                    result,
                    Err(WorkflowError::Approval(
                        metaphor_factory::approval::ApprovalError::FindingsSize
                    ))
                ));
                assert!(store.audit(run)?.review.is_none());
                Ok(())
            })
        },
    )
}

#[test]
fn discarded_error_approval_depends_on_threshold() -> Result<()> {
    with_fixture_tracker("discarded_error_approval_depends_on_threshold", || {
        let event = json!({"event":"completed", "output":r#"{"summary":"checked","findings":[]}"#});
        for threshold in [None, Some("nit")] {
            review_fixture(&event, threshold, |store, run, result| {
                let ready = result?;
                assert!(
                    matches!(ready.review.findings.as_slice(), [Finding::Structured(finding)]
                    if finding.details.summary == "An error may now be discarded")
                );
                let approval = store.approve(run, ready.tested, "fixture");
                if threshold.is_none() {
                    approval?;
                } else {
                    assert!(matches!(
                        approval,
                        Err(metaphor_factory::approval::ApprovalError::Unresolved(1))
                    ));
                }
                Ok(())
            })?;
        }
        Ok(())
    })
}

fn review_fixture(
    event: &serde_json::Value,
    threshold: Option<&str>,
    check: impl FnOnce(
        &Store,
        metaphor_factory::run::RunId,
        Result<workflow::ReviewReady, WorkflowError>,
    ) -> Result<()>,
) -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let source = root.join("source");
    initialize_source(&source)?;
    fs::create_dir(source.join(".dit"))?;
    fs::write(source.join(".dit/config.yaml"), "")?;
    fs::write(source.join("scenario"), "review")?;
    fs::write(source.join("lib.rs"), "fn read() {}\n")?;
    command(&source, "git", &["add", "lib.rs"])?;
    command(&source, "git", &["commit", "-qm", "Create source"])?;
    let base = command(&source, "git", &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    fs::write(root.join("review-event"), format!("{event}\n"))?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
        .id;
    let mut policy = json!({
        "version":1, "write_paths":["lib.rs"], "timeout_seconds":120, "attempts":1,
        "gates":[{"name":"fixture", "operation":{"kind":"native","program":"true","args":[]}}]
    });
    if let Some(severity) = threshold {
        policy["review"] = json!({"blocking_severity":severity});
    }
    let result = workflow::execute(
        &store,
        &Tracker::Checkout(&source),
        &Inputs {
            run,
            source: &source,
            workspace_root: root,
            expected_base: &base,
            scope: Path::new("."),
            state_dir: root,
            environment: "fixture",
            task: "Update the reader",
            brief: None,
            policy: &Policy::decode(&serde_json::to_vec(&policy)?)?,
            orcargo: None,
            worker: None,
        },
        &mut FixtureProvider {
            script: r#"cat >/dev/null
echo 'fn read() { let first = lines.next().unwrap_or_default(); }' > lib.rs
printf '%s\n' '{"event":"started","session":"fixture"}' '{"event":"completed","output":"updated"}'"#,
            cancel_on_start: None,
        },
        &mut FixtureProvider {
            script: r#"cat >/dev/null; echo '{"event":"started","session":"review"}'; cat ../../review-event"#,
            cancel_on_start: None,
        },
        &AtomicBool::new(false),
    );
    check(&store, run, result)
}

#[test]
fn provider_hold_releases_slot_and_restarts_with_fresh_resources() -> Result<()> {
    with_fixture_tracker(
        "provider_hold_releases_slot_and_restarts_with_fresh_resources",
        restart_held_run,
    )
}

fn restart_held_run() -> Result<()> {
    use metaphor_factory::{limits::Scope, run::RunStatus, store::StoreError};

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let source = root.join("source");
    let base = initialize_source(&source)?;
    fs::create_dir(source.join(".dit"))?;
    fs::write(source.join(".dit/config.yaml"), "")?;
    fs::write(source.join("scenario"), "review")?;
    let path = root.join("factory.sqlite3");
    let store = Store::open_for_write(&path)?
        .with_limits(serde_json::from_value(json!({"run":{"attempts":1}}))?);
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    trace_build_permits(&root)?;
    let target = root.join("local.yaml");
    fs::write(&target, "local")?;
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "CREATE TRIGGER reserve_slot AFTER INSERT ON run_slots
           BEGIN INSERT INTO build_trace VALUES ('slot'); END;
         CREATE TRIGGER outside_provider BEFORE INSERT ON build_trace
           WHEN EXISTS(SELECT 1 FROM attempts WHERE finished_at IS NULL)
           BEGIN SELECT RAISE(ABORT, 'resource wait inside provider attempt'); END;",
    )?;
    let policy = Policy::decode(&serde_json::to_vec(&json!({
        "version":1, "write_paths":["answer.txt"], "timeout_seconds":120, "attempts":1,
        "slot":{"first_port":32000,"ports_per_slot":1,"count":64},
        "gates":[{"name":"build","resources":["rust-build"],
            "environment_variables":["FACTORY_CACHE_DIR"],
            "operation":{"kind":"native","program":"sh","args":["-c",r#"mkdir "$FACTORY_CACHE_DIR/fresh""#]}}]
    }))?)?;
    let dispatch = || {
        workflow::execute(
            &store,
            &Tracker::Checkout(&source),
            &Inputs {
                run,
                source: &source,
                workspace_root: &root,
                expected_base: &base,
                scope: Path::new("."),
                state_dir: &root,
                environment: "fixture",
                task: "Update the answer",
                brief: None,
                policy: &policy,
                orcargo: Some((&target, "local")),
                worker: None,
            },
            &mut FixtureProvider {
                script: CHANGE,
                cancel_on_start: None,
            },
            &mut FixtureProvider {
                script: REVIEW,
                cancel_on_start: None,
            },
            &AtomicBool::new(false),
        )
    };
    let check = |status, dispatches: usize| -> Result<()> {
        let audit = store.audit(run)?;
        assert!(audit.run.status == status);
        assert!(audit.slot.is_none() && audit.held_resources.is_empty());
        let trace: String = db.query_row(
            "SELECT group_concat(step, ',') FROM (SELECT step FROM build_trace ORDER BY rowid)",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            trace,
            vec!["slot,take,gate_started,gate_finished,release"; dispatches].join(",")
        );
        Ok(())
    };
    assert!(matches!(
        dispatch(),
        Err(WorkflowError::Store(StoreError::Limit(_)))
    ));
    check(RunStatus::GateHeld, 1)?;
    store.raise_limit(
        run,
        Scope::Run,
        "attempts",
        "3",
        "owner",
        "retry and review",
    )?;
    check(RunStatus::Registered, 1)?;
    check_missing_input(&root, &target, dispatch)?;
    check(RunStatus::Registered, 1)?;
    dispatch()?;
    check(RunStatus::AwaitingApproval, 2)?;
    assert_eq!(store.attempts(run)?.len(), 2);
    Ok(())
}

fn check_missing_input(
    root: &Path,
    target: &Path,
    dispatch: impl FnOnce() -> Result<workflow::ReviewReady, WorkflowError>,
) -> Result<()> {
    fs::remove_file(target)?;
    assert!(matches!(dispatch(), Err(WorkflowError::Io(_))));
    assert!(!fs::read_dir(root)?.flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("run-1-held-")
    }));
    fs::write(target, "local")?;
    Ok(())
}

#[test]
fn mandatory_gate_repairs() -> Result<()> {
    with_fixture_tracker("mandatory_gate_repairs", repair_cases)
}

// Run the fixture in a child so the scripted tracker is visible only to this test.
fn with_fixture_tracker(test: &str, cases: fn() -> Result<()>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var_os("FACTORY_REPAIR_CHILD").is_some() {
        return cases();
    }
    let bin = tempfile::tempdir()?;
    let dit = bin.path().join("dit");
    fs::write(
        &dit,
        r#"#!/bin/sh
if test -f scenario && test "$(cat scenario)" = publish-retry; then
    if test "$3" = comment; then printf '%s\n' "$5" >>../comments; fi
    if test "$1 $2" = "issue show"; then cat ../comments; fi
    if test "$5" = status=review && test ! -e retried; then touch retried; exit 1; fi
fi
if test -f scenario && grep -Eq "^(questions|correction)$" scenario && test "$3" = comment; then printf '%s\n' "$5" >>../comments; fi
if test -f scenario && test "$(cat scenario)" = hidden; then printf '%s\n' "$@" >>../dit-calls; fi
if test -f fail-status && test "$5" = status=todo; then mv fail-status retried; exit 1; fi
case "$1" in
ready) echo '{"schema":"dit.ready","version":1,"actor":"fixture","index":{"state":"current"},"ready":{"items":[{"number":1,"pickable":true,"status":"todo","locator":{"id":"01234567890123456789012345"}}]}}' ;;
ai)
    if test "$(cat scenario)" = lost && test -f ../artifacts/run-1/round-1/gate-1.json; then
        echo '{"schema":"dit.issue-context","version":1,"issue":{"id":"01234567890123456789012345","number":1,"status":"in_progress","claim":{"by":"peer","state":"live"}}}'
        exit 0
    fi
    if test "$(cat scenario)" = hidden; then
        printf '%s\n' '{"schema":"dit.issue-context","version":1,"issue":{"id":"01234567890123456789012345","number":1,"status":"in_progress","claim":{"by":"fixture","state":"live"}},"sections":{"body":{"availability":"complete","text":" ## Acceptance criteria\n- [ ] Echo each line"}}}'
        exit 0
    fi
    actor=fixture
    state=live
    if test -f ../artifacts/run-1/round-1/gate-1.json; then
        case "$(cat scenario)" in
        renew)
            if test -f ../artifacts/run-1/review-details.json; then
                test -f published-renewal || state=stale
            else
                test -f repair-renewal || state=stale
            fi ;;
        stale-peer) actor=peer; state=stale ;;
        takeover) state=stale; if test -f replaced; then actor=peer; fi ;;
        esac
    fi
    printf '{"schema":"dit.issue-context","version":1,"issue":{"id":"01234567890123456789012345","number":1,"status":"in_progress","claim":{"by":"%s","state":"%s"}}}\n' "$actor" "$state" ;;
--me=fixture)
    case "$2 $3 $4" in
    "claim 01234567890123456789012345 --renew")
        if test "$(cat scenario)" = takeover; then touch replaced; exit 1; fi
        if test -f ../artifacts/run-1/review-details.json; then
            touch published-renewal
        else
            touch repair-renewal
        fi ;;
    "claim 01234567890123456789012345 --release") touch released ;;
    esac ;;
esac
"#,
    )?;
    fs::set_permissions(&dit, fs::Permissions::from_mode(0o700))?;
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", test, "--nocapture"])
        .env("FACTORY_REPAIR_CHILD", "1")
        .env(
            "PATH",
            format!("{}:{}", bin.path().display(), std::env::var("PATH")?),
        )
        .output()?;
    ensure!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

const REPAIR: &str = r#"set -e
prompt=$(cat)
if test ! -e src/main.c; then
    echo 'int main(void) { return broken; }' > src/main.c
    echo 'it("original", () => {});' > src/new.test.ts
    if test "$(cat scenario)" = rust; then
        sed 's/{ 1 }/{ 2 }/' src/value.rs > next && mv next src/value.rs
    fi
else
    case "$(cat scenario)" in
    rust) sed 's/{ 2 }/{ 3 }/' src/value.rs > next && mv next src/value.rs ;;
    renew|container) echo 'int main(void) { return 0; }' > src/main.c ;;
    container-dependency) echo '{"dependencies":{"lib":"1"}}' > src/package.json ;;
    fixed)
        for text in 'Return zero' 'untrusted' 'broken' '[redacted]' 'src/main.c' 'tests in the approved base'; do
            printf '%s' "$prompt" | grep -Fq "$text"
        done
        if printf '%s' "$prompt" | grep -q 'fixture-value'; then exit 1; fi
        echo 'int main(void) { return 0; }' > src/main.c
        echo 'it("more", () => {});' > src/more.test.ts ;;
    repeated|different) : ;;
    tree-cycle)
        if grep -q broken src/main.c; then
            echo 'int main(void) { return 1; }' > src/main.c
        else
            echo 'int main(void) { return broken; }' > src/main.c
        fi ;;
    cancel) printf '%s\n' '{"event":"started","session":"stop-now"}'; sleep 10 ;;
    script) echo 'exit 0' > src/check.sh ;;
    policy) echo '{"version":2}' > src/rules.json ;;
    parent) git commit --allow-empty -qm unexpected; echo bad > src/main.c ;;
    late)
        if test -e src/late.test.ts; then
            echo '// edit' >> src/late.test.ts
        else
            echo 'it("new", () => {});' > src/late.test.ts
        fi ;;
    scope) echo no > forbidden ;;
    rename) mv src/base.test.ts src/moved.ts ;;
    delete) rm src/new.test.ts ;;
    weaken) echo 'it.skip("original", () => {});' > src/new.test.ts ;;
    edit) echo '// edit' >> src/base.test.ts ;;
    config) echo '# changed' >> src/Cargo.toml ;;
    retry) printf '%s\n' '{"event":"started","session":"retry"}' '{"event":"failed"}'; exit 1 ;;
    disconnect) printf '%s\n' '{"event":"started","session":"retry"}' '{"fixture":"disconnected"}'; exit 1 ;;
    *) echo '/* trying */' >> src/main.c ;;
    esac
fi
printf '%s\n' '{"event":"started_with_model","session":"implementation","model":"fixture"}' '{"event":"completed","output":"updated"}'
"#;

fn repair_cases() -> Result<()> {
    let mut document = json!({
        "version":1,"write_paths":["src"],"timeout_seconds":120,"attempts":1,
        "gate_isolation":"container","remediation":{"gate_attempts":1},
        "gates":[{"name":"offline","baseline":"observe","resources":["rust-build"],
                  "operation":{"kind":"native","program":"fixture-only","args":[]}}]
    });
    let container = Policy::decode(&serde_json::to_vec(&document)?)?;
    exercise_repair("no-worker", &container, &[])?;
    exercise_repair("engine-lost", &container, &[])?;
    exercise_repair("container", &container, &[1, 2, 2])?;
    document["dependency_review"] = json!({});
    let guarded = Policy::decode(&serde_json::to_vec(&document)?)?;
    exercise_repair("container-dependency", &guarded, &[1, 2])?;
    let compile = repair_policy(
        2,
        "sh",
        &[
            "-c",
            "echo 'password=fixture-value' >&2; cc -fsyntax-only src/main.c",
        ],
    )?;
    exercise_repair("fixed", &compile, &[1, 2, 2])?;
    let fail = repair_policy(2, "false", &[])?;
    exercise_repair("tree-cycle", &fail, &[1, 2, 3])?;
    exercise_repair("limit", &fail, &[1, 2, 3])?;
    exercise_repair("repeated", &fail, &[1, 2])?;
    exercise_repair("retry", &fail, &[1, 2, 2])?;
    exercise_repair("disconnect", &fail, &[1, 2, 2])?;
    exercise_repair("lost", &fail, &[1])?;
    exercise_repair("stale-peer", &fail, &[1])?;
    exercise_repair("takeover", &fail, &[1])?;
    exercise_repair(
        "renew",
        &repair_policy(1, "grep", &["return 0", "src/main.c"])?,
        &[1, 2, 2],
    )?;
    exercise_repair(
        "rust",
        &repair_policy(1, "grep", &["-F", "{ 3 }", "src/value.rs"])?,
        &[1, 2, 2],
    )?;
    exercise_repair("cancel", &fail, &[1, 2])?;
    exercise_repair("parent", &fail, &[1, 2])?;
    exercise_repair("late", &fail, &[1, 2, 3])?;
    exercise_repair(
        "script",
        &repair_policy(2, "sh", &["src/check.sh"])?,
        &[1, 2],
    )?;
    exercise_repair("policy", &fail, &[1, 2])?;
    exercise_repair(
        "different",
        &repair_policy(2, "sh", &["-c", "git rev-parse HEAD; exit 1"])?,
        &[1, 2, 3],
    )?;
    let host = Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"write_paths":["src"],"timeout_seconds":120,"attempts":1,
        "remediation":{"gate_attempts":1},
        "gates":[{"name":"host","environment_variables":["CUSTOM_ENV"],"operation":{"kind":"native","program":"false","args":[]}}]
    }))?)?;
    exercise_repair("host", &host, &[1])?;
    let timeout = Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"write_paths":["src"],"timeout_seconds":1,"attempts":1,
        "remediation":{"gate_attempts":2},
        "gates":[{"name":"slow","operation":{"kind":"native","program":"sleep","args":["10"]}}]
    }))?)?;
    exercise_repair("timeout", &timeout, &[1])?;
    exercise_repair("scope", &fail, &[1, 2, 2])?;
    for case in ["rename", "delete", "weaken", "edit", "config"] {
        exercise_repair(case, &fail, &[1, 2])?;
    }
    exercise_repair(
        "missing",
        &repair_policy(1, "missing-fixture-tool", &[])?,
        &[1],
    )?;
    exercise_repair(
        "stale",
        &repair_policy(1, "sh", &["-c", "echo stale > dirty; exit 1"])?,
        &[1],
    )?;
    exercise_repair("disabled", &repair_policy(0, "false", &[])?, &[])?;
    Ok(())
}

fn fixture_worker(root: &Path) -> Result<metaphor_factory::isolation::Worker> {
    use std::os::unix::fs::PermissionsExt;
    let runtime = root.join("engine");
    fs::write(
        &runtime,
        r#"#!/bin/sh
case "$5" in
info) echo '{"OSType":"linux","SecurityOptions":["name=rootless"],"MemTotal":6442450944}' ;;
image) for image do :; done; echo "$image" ;;
run)
    for flag in --memory=6144m --memory-swap=6144m --cpus=3 --pids-limit=768; do
        case " $* " in *" $flag "*) ;; *) exit 125 ;; esac
    done
    while test "$1" != --entrypoint; do
        case "$1" in
            type=bind,*,src=*,dst=/work) mount=${1#*,src=}; mount=${mount%,dst=*} ;;
        esac
        shift || exit 125
    done
    case "$2" in
        ./visible|./echo-line)
            cd "$mount" || exit 125
            exec "$2" ;;
    esac
    if test "$2" = /bin/sh; then
        printf '6442450944\n0\n300000 100000\n768\n'
        exit 0
    fi
    test "$2" = fixture-only || exit 125
    log="$(dirname "$0")/calls"
    echo gate >> "$log"
    test "$(wc -l < "$log")" -ge 3 ;;
inspect) test ! -f "$(dirname "$0")/offline" || exit 1; echo false ;;
ps) exit 0 ;;
*) exit 125 ;;
esac
"#,
    )?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    let config: metaphor_factory::isolation::WorkerConfig = serde_json::from_value(json!({
        "runtime":runtime, "socket":root.join("engine.sock"), "image":format!("sha256:{}", "1".repeat(64)),
        "limits":{"memory_mib":6144, "cpus":3, "processes":768}
    }))?;
    Ok(config.open()?)
}

fn exercise_repair(case: &str, policy: &Policy, expected: &[u8]) -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let source = root.join("source");
    initialize_source(&source)?;
    fs::create_dir(source.join("src"))?;
    fs::create_dir(source.join(".dit"))?;
    fs::write(source.join(".dit/config.yaml"), "")?;
    fs::write(source.join("scenario"), case)?;
    if case == "rust" {
        fs::write(
            source.join("src/value.rs"),
            "fn value() -> i32 { 1 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn check() { assert_eq!(super::value(), 3); }\n}\n",
        )?;
    }
    fs::write(source.join("src/check.sh"), "exit 1\n")?;
    fs::write(source.join("src/rules.json"), "{}\n")?;
    fs::write(source.join("src/base.test.ts"), "it('base', () => {});\n")?;
    fs::write(source.join("src/Cargo.toml"), "[package]\n")?;
    command(&source, "git", &["add", "src", "scenario"])?;
    command(&source, "git", &["commit", "-qm", "Add original checks"])?;
    let base = command(&source, "git", &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
        .id;
    let mut bound;
    let policy = if case == "policy" {
        bound = repair_policy(2, "false", &[])?;
        bound.bind_path(&source, &source.join("src/rules.json"))?;
        &bound
    } else {
        policy
    };
    if case == "engine-lost" {
        fs::write(root.join("offline"), "")?;
    }
    if case == "container" {
        trace_build_permits(root)?;
    }
    let worker = matches!(case, "container" | "container-dependency" | "engine-lost")
        .then(|| fixture_worker(root))
        .transpose()?;
    let cancel = AtomicBool::new(false);
    let result = workflow::execute(
        &store,
        &Tracker::Checkout(&source),
        &Inputs {
            run,
            source: &source,
            workspace_root: root,
            expected_base: &base,
            scope: Path::new("."),
            state_dir: root,
            environment: "fixture",
            task: "Return zero",
            brief: None,
            policy,
            orcargo: None,
            worker: worker.as_ref(),
        },
        &mut FixtureProvider {
            script: REPAIR,
            cancel_on_start: (case == "cancel").then_some(&cancel),
        },
        &mut FixtureProvider {
            script: REVIEW,
            cancel_on_start: None,
        },
        &cancel,
    );
    if case == "engine-lost" {
        assert!(
            matches!(result, Err(WorkflowError::GateHeld(name)) if name == "offline (baseline worker unavailable)")
        );
        assert!(store.attempts(run)?.is_empty());
        assert!(root.join("artifacts/run-1/baseline/gate-0.json").is_file());
        return Ok(());
    }
    if case == "no-worker" {
        assert!(matches!(
            result,
            Err(WorkflowError::Gate(
                metaphor_factory::gates::GateError::Isolation(
                    metaphor_factory::isolation::IsolationError::Required
                )
            ))
        ));
        assert!(store.attempts(run)?.is_empty());
        assert!(!root.join("artifacts/run-1").exists());
        return Ok(());
    }
    check_repair_case(case, expected, &store, root, &base, result)
}

// Record permit changes and gate events in transaction order, including the
// baseline that runs before the first provider attempt has an event stream.
fn trace_build_permits(root: &Path) -> Result<()> {
    rusqlite::Connection::open(root.join("factory.sqlite3"))?.execute_batch(
        "CREATE TABLE build_trace (step TEXT);
         CREATE TRIGGER reserve_build AFTER INSERT ON gate_resources
           WHEN NEW.name='rust-build' BEGIN INSERT INTO build_trace VALUES ('take'); END;
         CREATE TRIGGER release_build AFTER DELETE ON gate_resources
           WHEN OLD.name='rust-build' BEGIN INSERT INTO build_trace VALUES ('release'); END;
         CREATE TRIGGER initial_gate_event AFTER INSERT ON initial_steps
           WHEN NEW.name IN ('baseline_started','baseline_finished')
           BEGIN INSERT INTO build_trace VALUES (NEW.name); END;
         CREATE TRIGGER gate_event AFTER INSERT ON attempt_events
           WHEN NEW.name IN ('gate_started','gate_finished','baseline_started','baseline_finished')
           BEGIN INSERT INTO build_trace VALUES (NEW.name); END;",
    )?;
    Ok(())
}

fn check_container_rounds(root: &Path, artifacts: &Path) -> Result<()> {
    assert_eq!(
        fs::read_to_string(root.join("calls"))?,
        "gate\ngate\ngate\n"
    );
    let plan: serde_json::Value = serde_json::from_slice(&fs::read(artifacts.join("plan.json"))?)?;
    assert_eq!(plan["gate_isolation"], "container");
    assert_eq!(plan["gate_resources"]["offline"], json!(["rust-build"]));
    let db = rusqlite::Connection::open(root.join("factory.sqlite3"))?;
    let steps = db
        .prepare("SELECT step FROM build_trace ORDER BY rowid")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        steps,
        [
            "take",
            "baseline_started",
            "baseline_finished",
            "release",
            "take",
            "gate_started",
            "gate_finished",
            "release",
            "take",
            "gate_started",
            "gate_finished",
            "release"
        ]
    );
    let guarantee = plan["gate_guarantee"].as_str().unwrap_or_default();
    for detail in ["6144 MiB", "3 CPUs", "768 processes"] {
        assert!(guarantee.contains(detail));
    }
    for phase in ["baseline", "round-1", "round-2"] {
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(artifacts.join(phase).join("gate-0.json"))?)?;
        assert_eq!(
            receipt["image_digest"],
            format!("sha256:{}", "1".repeat(64))
        );
        assert_eq!(
            receipt["limits"],
            json!({"memory_mib":6144,"cpus":3,"processes":768})
        );
    }
    Ok(())
}

fn check_tree_stop(root: &Path, result: &Result<workflow::ReviewReady, WorkflowError>) {
    assert!(matches!(result, Err(WorkflowError::Cancelled)));
    assert_eq!(
        metaphor_factory::safety::reason(root).as_deref(),
        Some("watchdog: patch returned to an earlier Git tree")
    );
    assert!(!root.join("artifacts/run-1/round-3/gate-0.json").exists());
}

fn check_repair_case(
    case: &str,
    expected: &[u8],
    store: &Store,
    root: &Path,
    base: &Revision,
    result: Result<workflow::ReviewReady, WorkflowError>,
) -> Result<()> {
    let audit = serde_json::to_value(store.audit("1".parse()?)?)?;
    let attempts = audit["attempts"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing attempts"))?;
    let artifacts = root.join("artifacts/run-1");
    if case == "disabled" {
        assert!(matches!(result, Err(WorkflowError::GateHeld(_))));
        assert_eq!(attempts.len(), 1);
        assert!(attempts[0].get("round").is_none());
        assert!(artifacts.join("gate-1.json").is_file());
        assert!(!artifacts.join("round-1").exists());
        return Ok(());
    }
    let rounds: Vec<_> = attempts.iter().map(|a| &a["round"]).collect();
    assert_eq!(
        json!(rounds),
        json!(expected),
        "{case}: {:?}",
        result.as_ref().err()
    );
    match case {
        "tree-cycle" => check_tree_stop(root, &result),
        "container" => {
            result?;
            check_container_rounds(root, &artifacts)?;
        }
        "container-dependency" => {
            assert!(matches!(result, Err(WorkflowError::GateHeld(_))));
            assert_eq!(fs::read_to_string(root.join("calls"))?, "gate\ngate\n");
            let repair = artifacts.join("round-2");
            assert!(repair.join("dependency-assessment.json").is_file());
            assert!(!repair.join("gate-0.json").exists());
            assert_eq!(store.queue_decisions()?[0].reason, "dependency_review");
        }
        "fixed" => {
            check_repaired_review(store, &artifacts, base, result?)?;
            check_repair_console(root)?;
        }
        "renew" => {
            result?;
            assert!(root.join("source/repair-renewal").is_file());
            assert!(root.join("source/published-renewal").is_file());
            assert!(root.join("source/released").is_file());
        }
        "rust" => {
            result?;
            let checks: serde_json::Value =
                serde_json::from_slice(&fs::read(artifacts.join("check-assessment.json"))?)?;
            assert_eq!(checks["changed_existing_tests"], json!(["src/value.rs"]));
        }
        "lost" | "stale-peer" | "takeover" => {
            assert!(matches!(result, Err(WorkflowError::TrackerUpdate { .. })));
            assert_eq!(audit["run"]["status"], "tracker_held");
            assert!(!root.join("source/repair-renewal").exists());
            assert!(!root.join("source/released").exists());
            assert_eq!(root.join("source/replaced").exists(), case == "takeover");
        }
        "cancel" => assert!(matches!(result, Err(WorkflowError::Cancelled))),
        "parent" => assert!(matches!(
            result,
            Err(WorkflowError::Worktree(
                metaphor_factory::worktree::WorktreeError::UnexpectedHead
            ))
        )),
        "late" => {
            assert!(matches!(result, Err(WorkflowError::GateHeld(name)) if name == "compile"));
            assert!(artifacts.join("round-2/gate-1.json").is_file());
            assert!(!artifacts.join("round-3/protected-path.json").exists());
            assert!(artifacts.join("round-3/gate-1.json").is_file());
        }
        "retry" | "disconnect" => assert!(matches!(result, Err(WorkflowError::Exhausted(_)))),
        "scope" => assert!(matches!(
            result,
            Err(WorkflowError::Worktree(
                metaphor_factory::worktree::WorktreeError::OutOfScope(_)
            ))
        )),
        _ => {
            assert!(matches!(result, Err(WorkflowError::GateHeld(_))), "{case}");
            assert!(audit["review"].is_null());
            if case == "timeout" {
                assert!(
                    fs::read_to_string(artifacts.join("round-1/gate-0.json"))?
                        .contains("timed_out")
                );
            }
            if matches!(case, "limit" | "repeated" | "different") {
                for round in 1..=expected.len() {
                    let dir = artifacts.join(format!("round-{round}"));
                    assert!(dir.join("changes.patch").is_file());
                    assert!(dir.join("gate-1.json").is_file());
                }
            } else {
                assert!(!artifacts.join("round-2/gate-0.json").exists());
            }
        }
    }
    Ok(())
}

#[test]
fn console_patch_uses_the_latest_recorded_repair_without_a_handoff() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(root.join("config.json"), r#"{"version":1,"state_dir":"."}"#)?;
    let binary = env!("CARGO_BIN_EXE_metaphor-factory");
    let args = ["--config", "config.json", "console", "patch", "1"];
    let artifacts = root.join("artifacts/run-1");
    for (round, patch) in [(1, "+first round\n"), (2, "+latest round\n")] {
        let dir = artifacts.join(format!("round-{round}"));
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("changes.patch"), patch)?;
    }
    fs::create_dir(artifacts.join("round-3"))?;

    let patch = command(root, binary, &args)?;
    assert!(patch.contains("Round 2 patch was not reviewed."));
    assert!(patch.contains("+latest round\n"));
    assert!(!patch.contains("+first round"));
    Ok(())
}

#[test]
fn console_patch_explains_when_no_patch_was_recorded() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(root.join("config.json"), r#"{"version":1,"state_dir":"."}"#)?;
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(["--config", "config.json", "console", "patch", "1"])
        .output()?;
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr)?;
    assert!(error.contains("No patch recorded for run 1."), "{error}");
    fs::create_dir_all(root.join("worktrees/run-1"))?;
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(["--config", "config.json", "console", "patch", "1"])
        .output()?;
    let error = String::from_utf8(output.stderr)?;
    assert!(error.contains("not committed") && error.contains("worktrees/run-1"));
    Ok(())
}

fn check_repair_console(root: &Path) -> Result<()> {
    fs::write(root.join("config.json"), r#"{"version":1,"state_dir":"."}"#)?;
    let console = |view| {
        command(
            root,
            env!("CARGO_BIN_EXE_metaphor-factory"),
            &["--config", "config.json", "console", view, "1"],
        )
    };
    let show = console("show")?;
    assert!(show.contains("Round 1") && show.contains("Round 2"));
    assert!(show.contains("compile  failed") && show.contains("compile  passed"));
    assert!(!show.contains("fixture-value"));
    let patch = console("patch")?;
    assert!(patch.contains("src/new.test.ts") && patch.contains("src/more.test.ts"));
    Ok(())
}

fn check_repaired_review(
    store: &Store,
    artifacts: &Path,
    base: &Revision,
    ready: workflow::ReviewReady,
) -> Result<()> {
    let read =
        |file| -> Result<serde_json::Value> { Ok(serde_json::from_slice(&fs::read(file)?)?) };
    let handoff = read(ready.handoff)?;
    assert_eq!(handoff["base"], base.as_str());
    assert_eq!(handoff["tested"], ready.tested.as_str());
    assert!(
        handoff["changed_files"]
            .as_array()
            .is_some_and(|paths| paths.contains(&json!("src/new.test.ts")))
    );
    assert_eq!(
        command(&ready.worktree, "git", &["rev-parse", "HEAD^^"])?.trim(),
        base.as_str()
    );
    let first = command(&ready.worktree, "git", &["rev-parse", "HEAD^"])?;
    for (round, revision) in [(1, first.trim()), (2, ready.tested.as_str())] {
        let dir = artifacts.join(format!("round-{round}"));
        assert!(fs::read_to_string(dir.join("changes.patch"))?.contains("new.test.ts"));
        for index in 0..2 {
            let receipt = read(dir.join(format!("gate-{index}.json")))?;
            assert_eq!(receipt["revision"], revision);
            assert!(
                dir.join(receipt["output_artifact"].as_str().unwrap_or_default())
                    .is_file()
            );
            assert_eq!(
                receipt["outcome"],
                if round == 1 && index == 1 {
                    "failed"
                } else {
                    "passed"
                }
            );
            if round == 2 {
                assert_eq!(handoff["evidence"][index]["revision"], revision);
                assert_eq!(
                    handoff["evidence"][index]["artifact"],
                    format!("artifacts/run-1/round-2/gate-{index}.json")
                );
            }
        }
    }
    assert!(
        store
            .approve(ready.run, first.trim().to_owned().try_into()?, "fixture")
            .is_err()
    );
    store.approve(ready.run, ready.tested, "fixture")?;
    Ok(())
}

#[test]
fn repair_rejects_unknown_or_invalid_limits() -> Result<()> {
    for invalid in [
        json!({"gate_attempts":-1}),
        json!({"gate_attempts":1.1}),
        json!({"attempts":1}),
        json!(null),
    ] {
        let bytes = serde_json::to_vec(&json!({
            "version":1,"write_paths":["src"],"timeout_seconds":3,"attempts":1,
            "remediation":invalid,
            "gates":[{"name":"compile","operation":{"kind":"native","program":"true","args":[]}}]
        }))?;
        assert!(Policy::decode(&bytes).is_err());
    }
    Ok(())
}

#[test]
fn reopening_between_rounds_requires_recovery_and_never_replays() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let database = root.join("factory.sqlite3");
    let store = Store::open_for_write(&database)?;
    let run = store
        .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
        .id;
    drop(store);
    rusqlite::Connection::open(&database)?.execute_batch(
        "UPDATE runs SET status = 'checking' WHERE id = 1;
         INSERT INTO attempts (run_id, status, role) VALUES (1, 'completed', 'implement');
         INSERT INTO attempt_events (attempt_id, name) VALUES (1, 'round_1');",
    )?;
    let store = Store::open_for_write(&database)?;
    let policy = repair_policy(1, "false", &[])?;
    let base = "a".repeat(40).try_into()?;
    let input = Inputs {
        run,
        source: root,
        workspace_root: root,
        expected_base: &base,
        scope: Path::new("."),
        state_dir: root,
        environment: "fixture",
        task: "Return zero",
        brief: None,
        policy: &policy,
        orcargo: None,
        worker: None,
    };
    for status in ["checking", "recovered"] {
        assert_eq!(store.run(run)?.status.as_str(), status);
        assert!(matches!(
            workflow::execute(
                &store,
                &Tracker::Checkout(root),
                &input,
                &mut FixtureProvider {
                    script: CHANGE,
                    cancel_on_start: None
                },
                &mut FixtureProvider {
                    script: REVIEW,
                    cancel_on_start: None
                },
                &AtomicBool::new(false),
            ),
            Err(WorkflowError::AlreadyStarted)
        ));
        assert_eq!(store.attempts(run)?.len(), 1);
        assert_eq!(store.attempts(run)?[0].round, Some(1));
        if status == "checking" {
            assert_eq!(store.confirm_stopped(run)?, 1);
        }
    }
    Ok(())
}

#[test]
fn dependency_hold_precedes_the_first_gate() -> Result<()> {
    with_fixture_tracker("dependency_hold_precedes_the_first_gate", || {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let source = root.join("source");
        let base = initialize_source(&source)?;
        fs::create_dir(source.join(".dit"))?;
        fs::write(source.join(".dit/config.yaml"), "")?;
        fs::write(source.join("scenario"), "review")?;
        let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
        let run = store
            .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
            .id;
        let policy = Policy::decode(&serde_json::to_vec(&json!({
            "version":1, "write_paths":["package.json","package-lock.json"], "timeout_seconds":120,
            "attempts":1, "dependency_review":{},
            "slot":{"first_port":32000,"ports_per_slot":1,"count":64,
                "prepare":{"program":"/bin/sh","args":["-c",r#": > "$1""#,"prepare",root.join("prepared")],
                    "environment_variables":["FACTORY_DB_PREFIX"]}},
            "gates":[{"name":"install", "resources":["rust-build"], "operation":{"kind":"native","program":"touch","args":["../../gate-ran"]}}]
        }))?)?;
        let plan = serde_json::to_value(policy.plan())?;
        assert_eq!(plan["steps"][1]["kind"], "dependency_review");
        assert_eq!(plan["steps"][2]["depends_on"], "dependency-review");
        let result = workflow::execute(
            &store,
            &Tracker::Checkout(&source),
            &Inputs {
                run,
                source: &source,
                workspace_root: root,
                expected_base: &base,
                scope: Path::new("."),
                state_dir: root,
                environment: "fixture",
                task: "Add a package",
                brief: None,
                policy: &policy,
                orcargo: None,
                worker: None,
            },
            &mut FixtureProvider {
                script: r#"cat >/dev/null
test -f ../../prepared || exit 1
echo '{"dependencies":{"lib":"1"}}' > package.json
echo '{"lockfileVersion":3,"packages":{"node_modules/lib":{"version":"1","hasInstallScript":true}}}' > package-lock.json
printf '%s\n' '{"event":"started","session":"fixture"}' '{"event":"completed","output":"updated"}'"#,
                cancel_on_start: None,
            },
            &mut FixtureProvider {
                script: REVIEW,
                cancel_on_start: None,
            },
            &AtomicBool::new(false),
        );
        assert!(matches!(result, Err(WorkflowError::GateHeld(_))));
        assert!(!root.join("gate-ran").exists());
        let audit = store.audit(run)?;
        assert!(audit.slot.is_none() && audit.held_resources.is_empty());
        assert_eq!(store.attempts(run)?.len(), 1);
        let text = fs::read_to_string(root.join("artifacts/run-1/dependency-assessment.json"))?;
        assert!(text.contains("new direct") && text.contains("hasInstallScript"));
        let details: metaphor_factory::review::Findings =
            serde_json::from_slice(&fs::read(root.join("artifacts/run-1/review-details.json"))?)?;
        assert!(details.blocks_approval());
        assert!(
            matches!(details.findings.as_slice(), [Finding::Structured(finding)]
            if finding.details.category == "dependency-change")
        );
        let assessment: serde_json::Value = serde_json::from_str(&text)?;
        let revision: Revision = serde_json::from_value(assessment["revision"].clone())?;
        assert!(store.approve(run, revision, "fixture").is_err());
        Ok(())
    })
}

#[test]
fn dependency_review_is_opt_in_and_rejects_incomplete_allow_rules() -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut doc = json!({
        "version":1,"write_paths":["src"],"timeout_seconds":10,"attempts":1,
        "gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}]
    });
    let original = serde_json::to_vec(&doc)?;
    let plan = serde_json::to_value(Policy::decode(&original)?.plan())?;
    let mut digest = String::new();
    for byte in Sha256::digest(&original) {
        use std::fmt::Write as _;
        write!(digest, "{byte:02x}")?;
    }
    assert_eq!(plan["policy"], digest);
    assert_eq!(plan["steps"][1]["kind"], "native_gate");
    for rule in [
        json!({"ecosystem":"npm","name":"lib"}),
        json!({"ecosystem":"other","name":"lib","version":"1"}),
        json!({"ecosystem":"cargo","name":"","version":"1"}),
        json!({"ecosystem":"composer","name":"lib","version":" "}),
    ] {
        doc["dependency_review"] = json!({"allow":[rule]});
        assert!(Policy::decode(&serde_json::to_vec(&doc)?).is_err());
    }
    Ok(())
}

#[test]
fn only_the_same_dependency_proposal_on_the_same_issue_inherits_acceptance() -> Result<()> {
    with_fixture_tracker(
        "only_the_same_dependency_proposal_on_the_same_issue_inherits_acceptance",
        || {
            let fixture = tempfile::tempdir()?;
            let root = fixture.path();
            let source = root.join("source");
            let base = initialize_source(&source)?;
            fs::create_dir(source.join(".dit"))?;
            fs::write(source.join(".dit/config.yaml"), "")?;
            fs::write(source.join("scenario"), "review")?;
            let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
            let policy = Policy::decode(&serde_json::to_vec(&json!({
                "version":1,"write_paths":["package.json","package-lock.json"],"timeout_seconds":120,
                "attempts":1,"dependency_review":{},
                "gates":[{"name":"install","operation":{"kind":"native","program":"true","args":[]}}]
            }))?)?;
            let propose = |tracker: &str,
                           version: &str,
                           checksum: &str,
                           host: &str,
                           pass: bool|
             -> Result<_> {
                let run = store
                    .register(TaskRef::new(tracker.to_owned(), 1.try_into()?)?)?
                    .id;
                fs::write(
                    root.join("manifest"),
                    json!({"dependencies":{"lib":version}}).to_string(),
                )?;
                fs::write(root.join("lock"), json!({"lockfileVersion":3,"packages":{"node_modules/lib":{
                "version":version,"integrity":checksum,"resolved":format!("https://{host}/lib.tgz")
            }}}).to_string())?;
                let result = workflow::execute(
                    &store,
                    &Tracker::Checkout(&source),
                    &Inputs {
                        run,
                        source: &source,
                        workspace_root: root,
                        expected_base: &base,
                        scope: Path::new("."),
                        state_dir: root,
                        environment: "fixture",
                        task: "Add lib",
                        brief: None,
                        policy: &policy,
                        orcargo: None,
                        worker: None,
                    },
                    &mut FixtureProvider {
                        script: r#"cat > ../../last-prompt
cp ../../manifest package.json
cp ../../lock package-lock.json
printf '%s\n' '{"event":"started","session":"fixture"}' '{"event":"completed","output":"accepted"}'"#,
                        cancel_on_start: None,
                    },
                    &mut FixtureProvider {
                        script: REVIEW,
                        cancel_on_start: None,
                    },
                    &AtomicBool::new(false),
                );
                let dir = root.join(format!("artifacts/run-{}", run.get()));
                let assessment: serde_json::Value =
                    serde_json::from_slice(&fs::read(dir.join("dependency-assessment.json"))?)?;
                if pass {
                    result?;
                    assert!(dir.join("gate-0.json").exists());
                    assert_eq!(assessment["allowed_by"]["run"], 1);
                    assert!(assessment["allowed_by"]["finding"].is_string());
                } else {
                    assert!(matches!(result, Err(WorkflowError::GateHeld(_))));
                    assert!(!dir.join("gate-0.json").exists());
                    assert!(assessment["allowed_by"].is_null());
                }
                Ok((
                    run,
                    dir,
                    serde_json::from_value::<Revision>(assessment["revision"].clone())?,
                ))
            };
            let first = propose("fixture", "1", "sha512-a", "one", false)?;
            decide_dependency(&store, &first, FindingDisposition::Accept)?;
            assert!(store.approve(first.0, first.2.clone(), "owner").is_err());
            propose("fixture", "1", "sha512-a", "one", true)?;
            propose("other-tracker", "1", "sha512-a", "one", false)?;
            propose("fixture", "1", "sha512-b", "one", false)?;
            propose("fixture", "1", "sha512-a", "two", false)?;
            let refused = propose("fixture", "2", "sha512-a", "one", false)?;
            decide_dependency(&store, &refused, FindingDisposition::Reject)?;
            propose("fixture", "2", "sha512-a", "one", false)?;
            let prompt = fs::read_to_string(root.join("last-prompt"))?;
            assert!(prompt.contains("owner refused lib") && prompt.contains("lib"));
            Ok(())
        },
    )
}

fn decide_dependency(
    store: &Store,
    (run, dir, revision): &(metaphor_factory::run::RunId, std::path::PathBuf, Revision),
    disposition: FindingDisposition,
) -> Result<()> {
    let details: metaphor_factory::review::Findings =
        serde_json::from_slice(&fs::read(dir.join("review-details.json"))?)?;
    let [Finding::Structured(finding)] = details.findings.as_slice() else {
        anyhow::bail!("missing dependency finding")
    };
    let pending = store.queue_decisions()?;
    assert!(
        pending
            .iter()
            .any(|item| item.item.run.id.get() == run.get()
                && item.reason == "dependency_review"
                && item.item.tested_revision.as_deref() == Some(revision.as_str()))
    );
    let mut input = DecisionInput {
        finding: &finding.id,
        revision,
        operator: "owner",
        reason: match disposition {
            FindingDisposition::Accept => "checked lib",
            FindingDisposition::Reject => "owner refused lib",
        },
        disposition,
        confirmation: None,
    };
    assert!(matches!(
        store.decide_finding(*run, &input),
        Err(metaphor_factory::approval::ApprovalError::FindingConfirmation)
    ));
    input.confirmation = Some(&finding.details.summary);
    store.decide_finding(*run, &input)?;
    assert!(
        store
            .queue_decisions()?
            .iter()
            .all(|item| item.item.run.id.get() != run.get())
    );
    assert!(store.audit(*run)?.review.is_none());
    Ok(())
}

#[test]
fn context_budget_is_opt_in_and_preserves_the_policy_digest() -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut document = json!({
        "version":1, "write_paths":["src"], "timeout_seconds":5, "attempts":1,
        "gates":[{"name":"compile","operation":{"kind":"native","program":"true","args":[]}}]
    });
    let bytes = serde_json::to_vec(&document)?;
    let legacy = Policy::decode(&bytes)?;
    assert_eq!(legacy.context_budget(), 0);
    let plan = serde_json::to_value(legacy.plan())?;
    let digest = Sha256::digest(&bytes);
    let hex = std::fmt::from_fn(|out| {
        for byte in &digest {
            write!(out, "{byte:02x}")?;
        }
        Ok(())
    });
    assert_eq!(plan["policy"], hex.to_string());
    assert!(plan.get("context").is_none());
    document["context"] = json!({});
    let enabled = Policy::decode(&serde_json::to_vec(&document)?)?;
    assert_eq!(enabled.context_budget(), 64 * 1024);
    document["context"]["budget_bytes"] = json!(2048);
    let custom = Policy::decode(&serde_json::to_vec(&document)?)?;
    assert_eq!(
        serde_json::to_value(custom.plan())?["context"]["budget_bytes"],
        2048
    );
    document["context"]["budget_bytes"] = json!(262_145);
    assert!(Policy::decode(&serde_json::to_vec(&document)?).is_err());
    Ok(())
}

fn review_round_policy(rounds: u8, gates: u8) -> Result<Policy> {
    Ok(Policy::decode(&serde_json::to_vec(&json!({
        "version":1, "write_paths":["answer.txt"], "timeout_seconds":120, "attempts":2,
        "remediation":{"review_rounds":rounds,"gate_attempts":gates},
        "gates":[
            {"name":"exists","operation":{"kind":"native","program":"test","args":["-s","answer.txt"]}},
            {"name":"valid","operation":{"kind":"native","program":"grep","args":["valid","answer.txt"]}}
        ]
    }))?)?)
}

#[test]
fn review_round_limits_include_retries_and_one_shared_gate_budget() -> Result<()> {
    assert!(review_round_policy(4, 0).is_err());
    let plan = serde_json::to_value(review_round_policy(3, 5)?.plan())?;
    assert_eq!(plan["remediation"]["max_implementation_attempts"], 18);
    assert_eq!(
        plan["remediation"]["rounds"],
        json!([1, 2, 3, 4, 5, 6, 7, 8, 9])
    );
    assert!(
        serde_json::to_value(review_round_policy(0, 0)?.plan())?
            .get("remediation")
            .is_none()
    );
    Ok(())
}

const REVIEW_REPAIR: &str = r#"set -e
prompt=$(cat)
if test "$(cat scenario)" = dependency && { test -f answer.txt || test -f ../../accepted; }; then
    echo '{"dependencies":{"lib":"1"}}' > package.json
fi
if test ! -e answer.txt; then
    if test "$(cat scenario)" = spent; then echo broken > answer.txt; else echo 'valid first' > answer.txt; fi
elif grep -q broken answer.txt; then
    printf '%s' "$prompt" | grep -q 'Failed mandatory gate'
    case "$(cat scenario)" in
    spent|cycle) echo 'valid first' > answer.txt ;;
    *) echo 'valid after gate' > answer.txt ;;
    esac
else
    for word in 'wrong answer' 'untrusted' 'tests in the approved base' 'answer.txt'; do
        printf '%s' "$prompt" | grep -q "$word"
    done
    if printf '%s' "$prompt" | grep -q 'minor note'; then exit 1; fi
    case "$(cat scenario)" in
    cancel) echo '{"event":"started","session":"cancel"}'; sleep 10 ;;
    gate|spent|dependency|cycle) echo broken-again > answer.txt ;;
    unchanged) : ;;
    *) echo 'valid repaired' > answer.txt ;;
    esac
fi
printf '%s\n' '{"event":"started_with_model","session":"implementation","model":"fixture"}' '{"event":"completed","output":"corrected the calculation"}'
"#;

const FOLLOW_UP: &str = r#"set -e
prompt=$(cat)
echo '{"event":"started","session":"review"}'
if grep -q first answer.txt; then
    cat ../../initial-review
else
    if test "$(cat scenario)" = stop-review; then
        printf 'operator drill' > ../../stop-all
        exec sleep 20
    fi
    for word in 'corrected the calculation' 'wrong answer' 'minor note' '+valid' 'resolutions'; do
        printf '%s' "$prompt" | grep -Fq "$word"
    done
    ids=$(printf '%s\n' "$prompt" | grep -o '"id":"[a-f0-9]*"' | cut -d '"' -f4)
    set -- $ids
    test "$#" = 2
    status=fixed
    case "$(cat scenario)" in
    open) status=still_open ;;
    duplicate) set -- "$1" "$1" ;;
    unknown) set -- "$1" unknown ;;
    missing) set -- "$1" "" ;;
    esac
    extra=
    if test -n "$2"; then extra=',{\"id\":\"'"$2"'\",\"status\":\"fixed\"}'; fi
    printf '{"event":"completed","output":"{\\"summary\\":\\"checked\\",\\"findings\\":[],\\"resolutions\\":[{\\"id\\":\\"%s\\",\\"status\\":\\"%s\\"}%s]}"}\n' "$1" "$status" "$extra"
fi
"#;

#[test]
fn emergency_stop_during_second_review_releases_the_slot() -> Result<()> {
    with_fixture_tracker(
        "emergency_stop_during_second_review_releases_the_slot",
        || exercise_review_rounds("stop-review"),
    )
}

#[test]
fn repeated_review_patch_holds_only_the_run() -> Result<()> {
    with_fixture_tracker("repeated_review_patch_holds_only_the_run", || {
        exercise_review_rounds("cycle")
    })
}

#[test]
fn bounded_review_repairs() -> Result<()> {
    with_fixture_tracker("bounded_review_repairs", || {
        for case in [
            "fixed",
            "open",
            "gate",
            "spent",
            "missing",
            "duplicate",
            "unknown",
            "cancel",
            "unchanged",
            "budget",
            "entry-budget",
            "publish-retry",
            "dependency",
            "same",
            "off",
        ] {
            exercise_review_rounds(case)?;
        }
        Ok(())
    })
}

fn limited_reviewer(
    root: &Path,
    report: &serde_json::Value,
) -> Result<metaphor_factory::registry::Registry> {
    use std::os::unix::fs::PermissionsExt;
    let executable = root.join("reviewer");
    let result =
        json!({"type":"result","subtype":"success","is_error":false,"structured_output":report});
    fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
case "$1" in
    --version) echo '1 (Claude Code)'; exit ;;
    --help) echo '--restricted --safe-mode --strict-mcp-config --no-session-persistence --json-schema --tools stream-json'; exit ;;
    auth) echo '{{"loggedIn":true}}'; exit ;;
esac
cat >/dev/null
echo '{{"type":"system","subtype":"init","session_id":"reader"}}'
echo '{result}'
"#
        ),
    )?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
    Ok(serde_json::from_value(json!([{
        "id":"claude","adapter":"claude","roles":["review"],
        "executable":executable,"limits":{"run":{"attempts":1}}
    }]))?)
}

fn dual_role_fixture(root: &Path) -> Result<()> {
    // Simulate a dual-role adapter without granting either CLI another role.
    rusqlite::Connection::open(root.join("factory.sqlite3"))?.execute_batch(
            "CREATE TRIGGER dual_role AFTER INSERT ON attempt_profiles BEGIN
                UPDATE attempt_profiles SET adapter='fixture' WHERE attempt_id=NEW.attempt_id;
                UPDATE attempt_models SET requested_model='model-' || NEW.attempt_id WHERE attempt_id=NEW.attempt_id;
            END;"
        )?;
    Ok(())
}

fn exercise_review_rounds(case: &str) -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path();
    let _watchdog = owner_hold_watchdog(root, case)?;
    let source = root.join("source");
    initialize_source(&source)?;
    fs::create_dir(source.join(".dit"))?;
    fs::write(source.join(".dit/config.yaml"), "")?;
    fs::write(source.join("scenario"), case)?;
    command(&source, "git", &["add", "scenario"])?;
    command(&source, "git", &["commit", "-qm", "Select scenario"])?;
    let base = command(&source, "git", &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    let finding = |severity, summary| {
        json!({"category":"logic","severity":severity,
        "summary":summary,"file":"answer.txt","line":1,"failure_scenario":"bad result","suggested_fix":"correct it"})
    };
    let output = json!({"summary":"check", "findings":[finding("major","wrong answer"),finding("nit","minor note")]});
    let event = json!({"event":"completed","output":output.to_string()});
    fs::write(root.join("initial-review"), format!("{event}\n"))?;
    let mut store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    if case == "budget" {
        store = store.with_limits(serde_json::from_value(json!({"run":{"attempts":2}}))?);
    }
    let run = store
        .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
        .id;
    let policy = review_round_policy(
        if matches!(case, "off" | "publish-retry") {
            0
        } else {
            3
        },
        u8::from(matches!(case, "gate" | "spent" | "cycle")),
    )?;
    let cancel = AtomicBool::new(false);
    if case == "same" {
        dual_role_fixture(root)?;
    }
    let input = Inputs {
        run,
        source: &source,
        workspace_root: root,
        expected_base: &base,
        scope: Path::new("."),
        state_dir: root,
        environment: "fixture",
        task: "Update answer",
        brief: None,
        policy: &policy,
        orcargo: None,
        worker: None,
    };
    if matches!(case, "dependency" | "stop-review") {
        return exercise_slotted_repair(&store, &input, case);
    }
    let mut writer = FixtureProvider {
        script: REVIEW_REPAIR,
        cancel_on_start: (case == "cancel").then_some(&cancel),
    };
    let tracker = Tracker::Checkout(&source);
    let result = if case == "entry-budget" {
        let registry = limited_reviewer(root, &output)?;
        workflow::execute(
            &store,
            &tracker,
            &input,
            &mut writer,
            &mut registry.entries()[0].install(&metaphor_factory::spaces::Account::default()),
            &cancel,
        )
    } else {
        workflow::execute(
            &store,
            &tracker,
            &input,
            &mut writer,
            &mut FixtureProvider {
                script: FOLLOW_UP,
                cancel_on_start: None,
            },
            &cancel,
        )
    };
    assert_eq!(metaphor_factory::safety::reason(root), None, "{case}");
    if case == "publish-retry" {
        assert!(matches!(result, Err(WorkflowError::Dit(_))));
        return retry_changes_required(&store, &tracker, &input);
    }
    if case == "cycle" {
        check_gate_cycle(root, &store, run, &result)?;
    }
    check_review_rounds(case, root, &store, run, result)
}

fn check_gate_cycle(
    root: &Path,
    store: &Store,
    run: metaphor_factory::run::RunId,
    result: &Result<workflow::ReviewReady, WorkflowError>,
) -> Result<()> {
    assert!(matches!(result, Err(WorkflowError::GateHeld(reason)) if reason.contains("valid")));
    let stop = store.audit(run)?.stop.unwrap();
    assert_eq!(stop.code, "gate");
    assert_eq!(
        stop.reason,
        r#"The gate "valid" failed and its repair returned to an earlier diff."#
    );
    let dir = root.join("artifacts/run-1/round-3");
    assert!(dir.join("changes.patch").is_file());
    assert!(!dir.join("gate-0.json").exists());
    Ok(())
}

fn retry_changes_required(store: &Store, tracker: &Tracker<'_>, input: &Inputs<'_>) -> Result<()> {
    let run = input.run;
    let before = store.audit(run)?;
    assert_eq!(before.run.status.as_str(), "tracker_held");
    let stop = before.stop.unwrap();
    assert_eq!(stop.code, "tracker");
    assert!(stop.next_step.contains("run execute 1"));
    let revision = workflow::resume_review(store, tracker, input, &AtomicBool::new(false))?;
    let after = store.audit(run)?;
    assert_eq!(after.run.status.as_str(), "changes_required");
    assert_eq!(before.attempts.len(), after.attempts.len());
    let note = fs::read_to_string(input.state_dir.join("comments"))?;
    assert_eq!(note.matches("requires changes").count(), 1);
    assert!(note.contains(&after.stop.unwrap().reason));
    assert!(note.contains(revision.as_str()));
    assert!(!note.contains("wrong answer"));
    Ok(())
}

fn owner_hold_watchdog(root: &Path, case: &str) -> Result<Option<metaphor_factory::safety::Scope>> {
    if !matches!(
        case,
        "dependency" | "missing" | "unchanged" | "cycle" | "budget" | "entry-budget"
    ) {
        return Ok(None);
    }
    let rules = serde_json::from_value(json!({"issue_failures":1, "consecutive_failures":1}))?;
    Ok(Some(metaphor_factory::safety::enter(root, &rules, None)))
}

fn check_stopped_review(
    store: &Store,
    input: &Inputs<'_>,
    db: &rusqlite::Connection,
) -> Result<()> {
    let run = input.run;
    let root = input.state_dir;
    assert_eq!(store.run(run)?.status.as_str(), "cancelled");
    let audit = store.audit(run)?;
    assert!(audit.review.is_none() && audit.slot.is_none() && audit.held_resources.is_empty());
    assert_eq!(audit.rounds.len(), 2);
    assert!(
        root.join("artifacts/run-1/round-1/review-details.json")
            .is_file()
    );
    assert!(!root.join("artifacts/run-1/handoff.json").exists());
    let revision = audit.rounds[1]
        .revision
        .clone()
        .expect("tested repair")
        .try_into()?;
    assert!(store.approve(run, revision, "owner").is_err());
    let attempts = store.attempts(run)?;
    assert_eq!(attempts.len(), 4);
    assert!(attempts[3].events.iter().any(|e| e == "owner_stopped"));
    let actor: String = db.query_row(
        "SELECT cancel_operator FROM run_controls WHERE run_id=1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(actor, "owner");
    Ok(())
}

fn exercise_slotted_repair(store: &Store, input: &Inputs<'_>, case: &str) -> Result<()> {
    let root = input.state_dir;
    let db = rusqlite::Connection::open(root.join("factory.sqlite3"))?;
    db.execute_batch(
        "CREATE TABLE slot_events(action TEXT);
         CREATE TRIGGER reserve AFTER INSERT ON run_slots BEGIN
            INSERT INTO slot_events VALUES ('reserve');
         END;
         CREATE TRIGGER release_slot AFTER DELETE ON run_slots BEGIN
            INSERT INTO slot_events VALUES ('release');
         END;",
    )?;
    let policy = Policy::decode(&serde_json::to_vec(&json!({
        "version":1, "write_paths":["answer.txt","package.json"], "timeout_seconds":120,
        "attempts":1, "dependency_review":{}, "remediation":{"review_rounds":1,"gate_attempts":1},
        "slot":{"first_port":32000,"ports_per_slot":1,"count":64},
        "gates":[{"name":"valid","resources":["rust-build"],
            "operation":{"kind":"native","program":"grep","args":["valid","answer.txt"]}}]
    }))?)?;
    let execute = |run| {
        workflow::execute(
            store,
            &Tracker::Checkout(input.source),
            &Inputs {
                run,
                policy: &policy,
                ..*input
            },
            &mut FixtureProvider {
                script: REVIEW_REPAIR,
                cancel_on_start: None,
            },
            &mut FixtureProvider {
                script: FOLLOW_UP,
                cancel_on_start: None,
            },
            &AtomicBool::new(false),
        )
    };
    let run = input.run;
    if case == "stop-review" {
        assert!(matches!(execute(run), Err(WorkflowError::Cancelled)));
        return check_stopped_review(store, input, &db);
    }
    assert!(matches!(execute(run), Err(WorkflowError::GateHeld(_))));
    assert!(metaphor_factory::safety::reason(root).is_none());
    assert_eq!(store.run(run)?.status.as_str(), "gate_held");
    let audit = store.audit(run)?;
    assert!(audit.review.is_none() && audit.slot.is_none() && audit.held_resources.is_empty());
    assert_eq!(store.attempts(run)?.len(), 3);
    assert_eq!(audit.rounds.len(), 2);
    assert_eq!(audit.rounds[0].blocking_findings, Some(1));
    assert_eq!(audit.rounds[1].blocking_findings, None);
    assert!(audit.rounds[1].findings.is_empty());
    let dir = root.join("artifacts/run-1");
    assert!(dir.join("round-1/review-details.json").is_file());
    assert!(!dir.join("round-2/gate-0.json").exists());
    let assessment = |run, round| -> Result<serde_json::Value> {
        Ok(serde_json::from_slice(&fs::read(root.join(format!(
            "artifacts/run-{run}/round-{round}/dependency-assessment.json"
        )))?)?)
    };
    let revision = serde_json::from_value::<Revision>(assessment(1, 2)?["revision"].clone())?;
    assert_eq!(audit.rounds[1].revision.as_deref(), Some(revision.as_str()));
    assert!(store.approve(run, revision.clone(), "owner").is_err());
    decide_dependency(store, &(run, dir, revision), FindingDisposition::Accept)?;

    fs::write(root.join("accepted"), "")?;
    let next = store
        .register(TaskRef::new("fixture".to_owned(), 1.try_into()?)?)?
        .id;
    assert!(execute(next)?.review.findings.is_empty());
    // The review repair breaks the gate. Both repairs keep the accepted proposal.
    assert_eq!(store.audit(next)?.rounds.len(), 3);
    for round in 1..=3 {
        assert_eq!(assessment(2, round)?["allowed_by"]["run"], 1);
    }
    let events: String =
        db.query_row("SELECT group_concat(action) FROM slot_events", [], |row| {
            row.get(0)
        })?;
    assert_eq!(events, "reserve,release,reserve,release");
    Ok(())
}

fn check_review_rounds(
    case: &str,
    root: &Path,
    store: &Store,
    run: metaphor_factory::run::RunId,
    result: Result<workflow::ReviewReady, WorkflowError>,
) -> Result<()> {
    let audit = serde_json::to_value(store.audit(run)?)?;
    let dir = root.join("artifacts/run-1");
    if case == "off" {
        assert!(result?.review.blocks_approval());
        assert!(audit.get("rounds").is_none());
        assert!(!dir.join("round-1").exists());
        return Ok(());
    }
    let rounds = audit["rounds"].as_array().expect("round audit");
    if case == "spent" {
        assert!(matches!(result, Err(WorkflowError::GateHeld(_))));
        assert_eq!(rounds.len(), 3);
        assert_eq!(rounds[1]["blocking_findings"], 1);
        assert!(audit["review"].is_null());
        return Ok(());
    }
    if case == "unchanged" {
        assert!(matches!(&result, Err(WorkflowError::ReviewHeld(_))));
        assert_eq!(audit["stop"]["code"], "review_repeat");
    }
    let first = &rounds[0];
    assert_eq!(first["findings"].as_object().expect("findings").len(), 2);
    assert_eq!(first["attempts"], json!([1, 2]));
    assert!(first["duration_seconds"].is_number());
    assert!(!audit.to_string().contains("wrong answer"));
    assert!(dir.join("round-1/review-details.json").is_file());
    let revision = first["revision"]
        .as_str()
        .expect("revision")
        .to_owned()
        .try_into()?;
    assert!(store.approve(run, revision, "owner").is_err());
    match case {
        "entry-budget" => {
            assert!(matches!(
                result,
                Err(WorkflowError::Store(
                    metaphor_factory::store::StoreError::Limit(_)
                ))
            ));
            assert_eq!(store.run(run)?.status.as_str(), "gate_held");
            assert!(audit["limit_hold"].is_string());
            assert!(audit["review"].is_null());
            assert_eq!(rounds[1]["attempts"], json!([3]));
            assert!(dir.join("round-2/gate-1.json").is_file());
        }
        "same" => check_round_disclosures(&dir, &audit, &result?.review)?,
        "fixed" | "gate" | "open" => {
            let ready = result?;
            let count = if case == "gate" { 3 } else { 2 };
            assert_eq!(rounds.len(), count);
            assert_eq!(rounds[count - 1]["revision"], ready.tested.as_str());
            for n in 1..=count {
                for gate in 0..=1 {
                    assert!(dir.join(format!("round-{n}/gate-{gate}.json")).is_file());
                }
            }
            if case == "open" {
                assert_eq!(store.run(run)?.status.as_str(), "changes_required");
                assert_eq!(ready.review.findings.len(), 1);
                let previous: serde_json::Value =
                    serde_json::from_slice(&fs::read(dir.join("round-1/review-details.json"))?)?;
                assert_eq!(
                    serde_json::to_value(&ready.review)?["findings"][0]["id"],
                    previous["findings"][0]["id"]
                );
            } else {
                assert!(ready.review.findings.is_empty());
                // A crash after writing receipts but before finalization must fail closed.
                let db = rusqlite::Connection::open(root.join("factory.sqlite3"))?;
                db.execute(
                    "UPDATE runs SET status='reviewing' WHERE id=?1",
                    [run.get()],
                )?;
                assert!(store.approve(run, ready.tested.clone(), "owner").is_err());
                db.execute(
                    "UPDATE runs SET status='awaiting_approval' WHERE id=?1",
                    [run.get()],
                )?;
                store.approve(run, ready.tested, "owner")?;
            }
        }
        _ => {
            assert!(result.is_err(), "{case}");
            assert!(audit["review"].is_null(), "{case}");
            assert_eq!(
                store.run(run)?.status.as_str(),
                if case == "cancel" {
                    "cancelled"
                } else {
                    "gate_held"
                },
                "{case}"
            );
        }
    }
    Ok(())
}

fn check_round_disclosures(
    dir: &Path,
    audit: &serde_json::Value,
    review: &metaphor_factory::review::Findings,
) -> Result<()> {
    let rounds = audit["rounds"].as_array().expect("round audit");
    assert_eq!(rounds.len(), 2);
    for (index, round) in rounds.iter().enumerate() {
        let path = dir.join(format!("round-{}/review-details.json", index + 1));
        let receipt: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        let notice = receipt["same_adapter_review"].as_str().expect("disclosure");
        assert!(notice.contains(&format!("model-{}", 2 * index + 1)));
        assert!(notice.contains(&format!("model-{}", 2 * index + 2)));
        assert_eq!(round["same_adapter_review"], notice);
    }
    let last = &rounds[1]["same_adapter_review"];
    assert_eq!(&audit["review"]["same_adapter_review"], last);
    assert_eq!(review.same_adapter_review.as_deref(), last.as_str());
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("review-details.json"))?)?;
    assert_eq!(&receipt["same_adapter_review"], last);
    Ok(())
}

#[test]
fn reuse_advice_rides_an_existing_gate_repair_and_never_requests_a_review_repair() -> Result<()> {
    with_fixture_tracker(
        "reuse_advice_rides_an_existing_gate_repair_and_never_requests_a_review_repair",
        || {
            let fixture = tempfile::tempdir()?;
            let root = fixture.path().canonicalize()?;
            let source = root.join("source");
            initialize_source(&source)?;
            fs::create_dir(source.join(".dit"))?;
            fs::write(source.join(".dit/config.yaml"), "")?;
            fs::write(source.join("scenario"), "review")?;
            fs::write(
                source.join("shared.rs"),
                r"fn weighted_total(values: &[i32]) -> i32 {
    let mut result = 0;
    for value in values {
        if *value > 0 { result += value * 3; }
        else { result -= value * 2; }
        if result > 100 { return 100; }
    }
    result.clamp(0, 100)
}
",
            )?;
            command(&source, "git", &["add", "shared.rs"])?;
            command(&source, "git", &["commit", "-qm", "Add shared code"])?;
            let base = command(&source, "git", &["rev-parse", "HEAD"])?
                .trim()
                .to_owned()
                .try_into()?;
            let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
            let run = store
                .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
                .id;
            store.record_target(run, "demo", ".")?;
            let policy = Policy::decode(&serde_json::to_vec(&json!({
                "version":1,"write_paths":["added.rs"],"timeout_seconds":120,"attempts":1,
                "context":{},"review":{"blocking_severity":"nit"},
                "remediation":{"gate_attempts":1,"review_rounds":1},
                "gates":[{"name":"marker","operation":{"kind":"native","program":"grep","args":["ready","added.rs"]}}]
            }))?)?;
            let ready = workflow::execute(
                &store,
                &Tracker::Checkout(&source),
                &Inputs {
                    run,
                    source: &source,
                    workspace_root: &root,
                    expected_base: &base,
                    scope: Path::new("."),
                    state_dir: &root,
                    environment: "fixture",
                    task: "Calculate weighted total",
                    brief: None,
                    policy: &policy,
                    orcargo: None,
                    worker: None,
                },
                &mut FixtureProvider {
                    script: r#"set -e
prompt=$(cat)
printf '%s' "$prompt" | grep -q 'shared.rs:1 weighted_total'
if test -f added.rs; then
    printf '%s' "$prompt" | grep -q 'give a reason'
    echo '// ready' >> added.rs
else
    if printf '%s' "$prompt" | grep -q 'give a reason'; then exit 1; fi
    sed s/weighted_total/batch_total/ shared.rs > added.rs
fi
printf '%s\n' '{"event":"started","session":"implement"}' '{"event":"completed","output":"separate protocol versions"}'
"#,
                    cancel_on_start: None,
                },
                &mut FixtureProvider {
                    script: r#"set -e
prompt=$(cat)
for word in 'Advisory health' 'shared.rs:1 weighted_total' 'added.rs:1 batch_total' 'separate protocol versions'; do
    printf '%s' "$prompt" | grep -q "$word"
done
printf '%s\n' '{"event":"started","session":"review"}' '{"event":"completed","output":"{\"summary\":\"checked\",\"findings\":[]}"}'
"#,
                    cancel_on_start: None,
                },
                &AtomicBool::new(false),
            )?;
            assert!(!ready.review.blocks_approval());
            assert!(
                matches!(&ready.review.findings[..], [Finding::Structured(row)] if row.anchored && row.id.starts_with("reuse-"))
            );
            assert_eq!(store.attempts(run)?.len(), 3);
            let audit = serde_json::to_value(store.audit(run)?)?;
            let copies = audit["health"]["added"]["copies"].as_array().unwrap();
            assert_eq!(copies.len(), 1);
            assert_eq!(copies[0]["sites"][0]["path"], "added.rs");
            assert_eq!(copies[0]["existing"][0]["path"], "shared.rs");
            let trend = store.health_trend("demo", ".", "repair")?;
            assert_eq!(trend["places"][0]["runs"], json!([run]));
            assert_eq!(trend["points"].as_array().unwrap().len(), 2);
            Ok(())
        },
    )
}

#[test]
fn planning_is_opt_in_and_precedes_implementation() -> Result<()> {
    let mut document = json!({
        "version":1,"write_paths":["src"],"timeout_seconds":5,"attempts":1,
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
    });
    let preview = |doc: &serde_json::Value| -> Result<serde_json::Value> {
        Ok(serde_json::to_value(
            Policy::decode(&serde_json::to_vec(doc)?)?.plan(),
        )?)
    };
    Policy::decode(include_bytes!("../docs/planning-policy.json"))?;
    let original = preview(&document)?;
    assert_eq!(original["steps"][0]["kind"], "implement");
    assert!(original.get("planning").is_none());
    assert!(original.get("change_size").is_none());
    let mut sized = document.clone();
    sized["change_size"] = json!({"target":{"files":2},"limit":{"lines":20}});
    let measured = preview(&sized)?;
    assert_eq!(measured["change_size"], sized["change_size"]);
    assert_eq!(measured["steps"], original["steps"]);
    sized["change_size"]["limit"]["unexpected"] = json!(1);
    assert!(preview(&sized).is_err());
    document["planning"] = json!({"always":true});
    let enabled = preview(&document)?;
    let policy = Policy::decode(&serde_json::to_vec(&document)?)?;
    let fixture = || FixtureProvider {
        script: REVIEW,
        cancel_on_start: None,
    };
    assert!(matches!(
        policy.check_providers(&mut fixture(), &mut fixture(), &AtomicBool::new(false)),
        Err(WorkflowError::ReviewHeld(_))
    ));
    assert_eq!(enabled["steps"][0]["kind"], "plan");
    assert_eq!(enabled["steps"][1]["depends_on"], "plan");
    for prefix in ["../src", "src/*", "/src", ""] {
        document["planning"] = json!({"paths":[prefix]});
        assert!(preview(&document).is_err());
    }
    Ok(())
}

struct Planner {
    proposal: serde_json::Value,
    planning: bool,
}

impl Adapter for Planner {
    fn permission_profile(&self, _: bool) -> &'static str {
        "tools-disabled"
    }

    fn require_plan(&mut self, enabled: bool) {
        self.planning = enabled;
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        Ok(Capabilities {
            features: metaphor_factory::provider::Features::default(),
            version: "fixture".to_owned(),
            roles: vec![Role::Review],
            authentication: AuthStatus::Unknown,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        assert_eq!(request.role, Role::Review);
        assert!(request.prompt.contains("untrusted"));
        let output = if self.planning {
            assert!(request.prompt.contains("Write scope: "));
            assert!(request.prompt.contains("Update the answer"));
            if self.proposal["estimated_lines"] == 1500 {
                assert!(request.prompt.contains("500") && request.prompt.contains("slices"));
            }
            self.proposal.clone()
        } else {
            assert!(request.prompt.contains("Reuse the formatter"));
            assert!(
                request
                    .prompt
                    .contains(r#"Unplanned changed files: ["extra.txt"]"#)
            );
            json!({"summary":"checked","findings":[]})
        };
        let mut command = Command::new("sh");
        command
            .current_dir(request.checkout)
            .args([
                "-c",
                r#"cat >/dev/null; printf '%s\n' '{"event":"started","session":"reader"}' "$1""#,
                "fixture",
            ])
            .arg(json!({"event":"completed","output":output.to_string()}).to_string());
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

#[test]
fn technical_plan_owner_decisions() -> Result<()> {
    with_fixture_tracker("technical_plan_owner_decisions", || {
        for case in [
            "automatic",
            "scope",
            "question",
            "reject",
            "approve",
            "changed",
            "policy",
            "limit",
            "invalid",
            "secret",
            "oversized",
            "traversal",
            "many",
            "worker",
            "removed",
            "cycle",
            "layer",
            "missing",
            "uncovered",
            "estimate",
            "checks",
            "unsplit",
        ] {
            exercise_planner(case)?;
        }
        Ok(())
    })
}

fn planning_fixture(case: &str) -> (serde_json::Value, serde_json::Value) {
    let rules = match case {
        "approve" => json!({"paths":["answer.txt"]}),
        "automatic" | "limit" | "question" => json!({"above_lines":5}),
        "reject" => json!({"above_lines":4}),
        _ => json!({"always":true}),
    };
    let mut policy = json!({
        "version":1,"write_paths":["answer.txt","extra.txt"],"planning":rules,
        "timeout_seconds":120,"attempts":1,
        "slot":{"first_port":32000,"ports_per_slot":1,"count":64},
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
    });
    let mut proposal = json!({
        "approach":"Reuse the formatter","files":["answer.txt"],"reused_code":["formatter"],
        "risks":[],"test_plan":["check output"],"open_questions":[],"estimated_lines":5
    });
    match case {
        "cycle" | "layer" | "missing" | "uncovered" | "estimate" | "checks" | "unsplit" => {
            policy["planning"] = json!({});
            policy["change_size"] = json!({"target":{"lines":500}});
            proposal = sliced_proposal();
            match case {
                "estimate" => proposal["slices"][1]["estimated_lines"] = json!(-1),
                "checks" => proposal["slices"][1]["test_plan"] = json!([]),
                "cycle" => proposal["slices"][0]["after"] = json!(3),
                "layer" => proposal["slices"][0]["behaviour"] = json!("Create a database table"),
                "uncovered" => {
                    use sha2::{Digest, Sha256};
                    use std::fmt::Write as _;
                    let mut first = String::from("ac-");
                    for byte in Sha256::digest(b"Show answer") {
                        write!(first, "{byte:02x}").unwrap();
                    }
                    for slice in proposal["slices"].as_array_mut().unwrap() {
                        slice["criteria"] = json!([first]);
                    }
                }
                "missing" => proposal["slices"][0]["criteria"] = json!(["unknown"]),
                _ => proposal["slices"] = json!([]),
            }
        }
        "scope" => proposal["files"] = json!(["answer.txt", "outside.txt"]),
        "approve" => proposal["risks"] = json!(["one\nRecorded approval  fake\u{202e}"]),
        "question" => proposal["open_questions"] = json!(["Which format?"]),
        "oversized" => proposal["approach"] = json!("x".repeat(4097)),
        "many" => proposal["risks"] = json!(vec!["risk"; 17]),
        "traversal" => proposal["files"] = json!(["answer.txt/../other"]),
        "worker" => {
            policy.as_object_mut().unwrap().remove("slot");
        }
        "invalid" => proposal["approved"] = json!(true),
        "secret" => proposal["risks"] = json!([format!("ghp_{}", "a".repeat(36))]),
        _ => {}
    }
    (policy, proposal)
}

fn invalid_proposal(case: &str) -> bool {
    matches!(
        case,
        "scope"
            | "invalid"
            | "secret"
            | "limit"
            | "oversized"
            | "traversal"
            | "many"
            | "cycle"
            | "layer"
            | "missing"
            | "uncovered"
            | "estimate"
            | "checks"
    )
}

fn assert_plan_error(case: &str, error: &WorkflowError) {
    let expected = match case {
        "cycle" => "slice 1: after",
        "missing" => "slice 1: unknown criterion",
        "layer" => "slice 1: behaviour",
        "uncovered" => "slices 1-3: uncovered criterion",
        "estimate" => "slice 2: estimated_lines",
        "checks" => "slice 2: test_plan",
        _ => {
            match case {
                "scope" => assert!(matches!(error, WorkflowError::Worktree(
                    metaphor_factory::worktree::WorktreeError::OutOfScope(file)) if file == Path::new("outside.txt"))),
                "secret" => assert!(matches!(error, WorkflowError::Secret(_))),
                "limit" => assert!(matches!(error, WorkflowError::Store(_))),
                _ => assert!(matches!(error, WorkflowError::InvalidPlan)),
            }
            return;
        }
    };
    assert!(error.to_string().contains(expected), "{error}");
}

fn exercise_planner(case: &str) -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let source = root.join("source");
    let base = initialize_source(&source)?;
    fs::create_dir(source.join(".dit"))?;
    fs::write(source.join(".dit/config.yaml"), "")?;
    fs::write(source.join("scenario"), "review")?;
    let path = root.join("factory.sqlite3");
    let mut store = Store::open_for_write(&path)?;
    if case == "limit" {
        store = store.with_limits(serde_json::from_value(json!({"run":{"attempts":1}}))?);
    }
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let queued = matches!(case, "reject" | "approve");
    if queued {
        store.enqueue_run(run, "01234567890123456789012345", "{}")?;
    }
    let (mut policy, proposal) = planning_fixture(case);
    let worker = (case == "worker")
        .then(|| fixture_worker(&root))
        .transpose()?;
    let execute = |policy: &Policy| {
        let dispatch = if queued {
            workflow::execute_queued
        } else {
            workflow::execute
        };
        dispatch(
            &store,
            &Tracker::Checkout(&source),
            &Inputs {
                run,
                source: &source,
                workspace_root: &root,
                expected_base: &base,
                scope: Path::new("."),
                state_dir: &root,
                environment: "fixture",
                task: if case == "uncovered" {
                    "Update the answer\n## Acceptance criteria\n- [ ] Show answer\n- [ ] Print answer"
                } else {
                    "Update the answer"
                },
                brief: None,
                policy,
                orcargo: None,
                worker: worker.as_ref(),
            },
            &mut FixtureProvider {
                script: r#"grep -Fq 'Reuse the formatter' || exit 1
echo changed > answer.txt; echo more > extra.txt
printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"updated"}'"#,
                cancel_on_start: None,
            },
            &mut Planner {
                proposal: proposal.clone(),
                planning: false,
            },
            &AtomicBool::new(false),
        )
    };
    let result = execute(&Policy::decode(&serde_json::to_vec(&policy)?)?);
    if case == "automatic" {
        result?;
        return Ok(());
    }
    let audit = store.audit(run)?;
    assert_eq!(audit.attempts.len(), 1, "{case}");
    assert_eq!(audit.attempts[0].role.as_deref(), Some("plan"));
    assert_eq!(
        audit.attempts[0].permission_profile.as_deref(),
        Some("tools-disabled")
    );
    assert!(audit.slot.is_none() && audit.held_resources.is_empty());
    let Err(error) = result else {
        panic!("expected the planner to stop before implementation for {case}");
    };
    assert!(!root.join("artifacts/run-1.worker.json").exists());
    if invalid_proposal(case) {
        assert_plan_error(case, &error);
        assert_eq!(audit.limit_hold.is_some(), case == "limit");
        assert_eq!(audit.technical_plan.is_some(), case == "limit");
        return Ok(());
    }
    assert!(matches!(error, WorkflowError::PlanPending));
    assert_eq!(store.queue_decisions()?[0].reason, "question");
    assert!(store.queued_requests()?.is_empty());
    if case == "unsplit" {
        assert!(audit.technical_plan.unwrap().finding.is_some());
    }
    decide_fixture_plan(&root, &store, &base, run, case)?;
    assert!(store.queue_decisions()?.is_empty());
    check_plan_restart(case, &store, run, &path, &mut policy, execute)
}

fn decide_fixture_plan(
    root: &Path,
    store: &Store,
    base: &Revision,
    run: metaphor_factory::run::RunId,
    case: &str,
) -> Result<()> {
    let audit = store.audit(run)?;
    let plan = audit.technical_plan.unwrap();
    let next = audit.stop.unwrap().next_step;
    assert!(
        next.contains("console approve")
            && next.contains(&plan.digest)
            && next.contains(base.as_str())
    );
    assert!(
        store
            .decide_plan(
                run,
                &"0".repeat(40).try_into()?,
                &plan.digest,
                "owner",
                true
            )
            .is_err()
    );
    assert!(
        store
            .decide_plan(run, base, "wrong", "owner", true)
            .is_err()
    );
    assert!(
        store
            .decide_plan(run, base, &plan.digest, " ", true)
            .is_err()
    );
    if case == "approve" {
        assert!(store.set_queue_paused(run, false).is_err());
        fs::write(root.join("config.json"), r#"{"version":1,"state_dir":"."}"#)?;
        let binary = env!("CARGO_BIN_EXE_metaphor-factory");
        let show = command(
            root,
            binary,
            &["--config", "config.json", "console", "show", "1"],
        )?;
        assert!(show.contains("Technical plan  pending") && show.contains(&plan.digest));
        assert!(show.contains("Reuse the formatter"));
        assert!(!show.contains("\nRecorded approval") && !show.contains('\u{202e}'));
        let receipt = command(
            root,
            binary,
            &[
                "--config",
                "config.json",
                "run",
                "approve",
                "1",
                "--revision",
                base.as_str(),
                "--plan",
                &plan.digest,
                "--operator",
                "owner",
            ],
        )?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&receipt)?["decision"],
            "approved"
        );
    } else {
        store.decide_plan(
            run,
            base,
            &plan.digest,
            "owner",
            !matches!(case, "reject" | "worker"),
        )?;
    }
    assert!(
        store
            .decide_plan(run, base, &plan.digest, "owner", true)
            .is_err()
    );
    Ok(())
}

fn check_plan_restart(
    case: &str,
    store: &Store,
    run: metaphor_factory::run::RunId,
    path: &Path,
    policy: &mut serde_json::Value,
    execute: impl Fn(&Policy) -> Result<workflow::ReviewReady, WorkflowError>,
) -> Result<()> {
    let audit = store.audit(run)?;
    let exported = serde_json::to_value(&audit)?;
    assert!(exported["technical_plan"].get("operator").is_none());
    assert!(exported["technical_plan"].get("document").is_none());
    let plan = audit.technical_plan.unwrap();
    assert_eq!(plan.operator.as_deref(), Some("owner"));
    assert!(plan.decided_at.is_some());
    match case {
        "changed" => {
            rusqlite::Connection::open(path)?.execute(
                "UPDATE technical_plans SET document=replace(document,'formatter','parser')",
                [],
            )?;
        }
        "policy" => policy["timeout_seconds"] = json!(6),
        "removed" => {
            policy.as_object_mut().unwrap().remove("planning");
        }
        "reject" => assert!(store.queued_requests()?.is_empty()),
        "approve" => assert_eq!(store.queued_requests()?.len(), 1),
        _ => {}
    }
    let result = execute(&Policy::decode(&serde_json::to_vec(policy)?)?);
    if matches!(case, "changed" | "policy" | "reject" | "worker" | "removed") {
        assert!(result.is_err());
        assert_eq!(store.attempts(run)?.len(), 1);
    } else {
        result?;
        assert_eq!(store.attempts(run)?.len(), 3);
    }
    Ok(())
}

#[test]
fn agents_follow_their_positions_through_prompts_snapshots_and_audit() -> Result<()> {
    with_fixture_tracker(
        "agents_follow_their_positions_through_prompts_snapshots_and_audit",
        || {
            let fixture = tempfile::tempdir()?;
            let root = fixture.path().canonicalize()?;
            let source = root.join("source");
            let base = initialize_source(&source)?;
            fs::create_dir(source.join(".dit"))?;
            fs::write(source.join(".dit/config.yaml"), "")?;
            fs::write(source.join("scenario"), "review")?;
            let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
            let run = store
                .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
                .id;
            let mut policy = Policy::decode(&serde_json::to_vec(&json!({
                "version":1,"write_paths":["answer.txt"],"timeout_seconds":120,"attempts":1,
                "agents":{"implement":"database-engineer","review":"security-engineer"},
                "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
            }))?)?;
            policy.resolve_providers(&metaphor_factory::registry::Registry::default())?;
            workflow::execute(
                &store,
                &Tracker::Checkout(&source),
                &Inputs {
                    run,
                    source: &source,
                    workspace_root: &root,
                    expected_base: &base,
                    scope: Path::new("."),
                    state_dir: &root,
                    environment: "fixture",
                    task: "Update the answer",
                    brief: None,
                    policy: &policy,
                    orcargo: None,
                    worker: None,
                },
                &mut FixtureProvider {
                    script: r#"grep -F 'lock duration' >/dev/null || exit 1
echo changed > answer.txt
printf '%s\n' '{"event":"started","session":"implementation"}' '{"event":"completed","output":"updated"}'"#,
                    cancel_on_start: None,
                },
                &mut FixtureProvider {
                    script: r#"grep -F 'trust boundaries' >/dev/null || exit 1
printf '%s\n' '{"event":"started","session":"review"}' '{"event":"completed","output":"{\"summary\":\"checked\",\"findings\":[]}"}'"#,
                    cancel_on_start: None,
                },
                &AtomicBool::new(false),
            )?;
            let audit = serde_json::to_value(store.audit(run)?)?;
            for (index, role, id, name) in [
                (0_usize, "implement", "database-engineer", "implementation"),
                (1, "review", "security-engineer", "review"),
            ] {
                let snapshot: serde_json::Value = serde_json::from_slice(&fs::read(
                    root.join(format!("artifacts/run-1/{name}-context.json")),
                )?)?;
                let attempt = &audit["attempts"][index];
                assert_eq!(attempt["role"], role);
                assert_eq!(attempt["agent"]["id"], id);
                assert_eq!(attempt["agent"]["version"], "1");
                assert_eq!(attempt["agent"]["sha256"].as_str().map(str::len), Some(64));
                assert_eq!(attempt["agent"], snapshot["agent"]);
            }
            Ok(())
        },
    )
}

#[test]
fn large_run_audits_health_skip_without_a_partial_sample() -> Result<()> {
    with_fixture_tracker(
        "large_run_audits_health_skip_without_a_partial_sample",
        || {
            let fixture = tempfile::tempdir()?;
            let root = fixture.path().canonicalize()?;
            let source = root.join("source");
            initialize_source(&source)?;
            fs::create_dir(source.join(".dit"))?;
            fs::write(source.join(".dit/config.yaml"), "")?;
            fs::write(source.join("scenario"), "review")?;
            for i in 0..513 {
                fs::write(source.join(format!("module_{i}.rs")), "fn small() {}\n")?;
            }
            command(&source, "git", &["add", "--", "*.rs"])?;
            command(&source, "git", &["commit", "-qm", "Add modules"])?;
            let base = command(&source, "git", &["rev-parse", "HEAD"])?
                .trim()
                .to_owned()
                .try_into()?;
            let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
            let run = store
                .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
                .id;
            store.record_target(run, "demo", ".")?;
            let ready = workflow::execute(
                &store,
                &Tracker::Checkout(&source),
                &Inputs {
                    run,
                    source: &source,
                    workspace_root: &root,
                    expected_base: &base,
                    scope: Path::new("."),
                    state_dir: &root,
                    environment: "fixture",
                    task: "Set the answer",
                    brief: None,
                    policy: &policy("true")?,
                    orcargo: None,
                    worker: None,
                },
                &mut FixtureProvider {
                    script: CHANGE,
                    cancel_on_start: None,
                },
                &mut FixtureProvider {
                    script: REVIEW,
                    cancel_on_start: None,
                },
                &AtomicBool::new(false),
            )?;
            assert!(!ready.review.blocks_approval());
            assert_eq!(store.attempts(run)?.len(), 2);
            let audit = store.audit(run)?.health.unwrap();
            assert_eq!(audit["status"], "skipped");
            let reason = audit["reason"].as_str().unwrap();
            for expected in ["file limit", "512", "513", "health compare"] {
                assert!(reason.contains(expected), "{reason}");
            }
            assert_eq!(
                store.health_trend("demo", ".", "repair")?["points"],
                json!([])
            );
            Ok(())
        },
    )
}

fn size_base(source: &Path) -> Result<Revision> {
    fs::write(
        source.join(".gitattributes"),
        "output.txt linguist-generated\n",
    )?;
    fs::write(source.join("answer.txt"), "old\n")?;
    fs::write(source.join("bindings.txt"), "// @generated\n")?;
    command(
        source,
        "git",
        &["add", ".gitattributes", "answer.txt", "bindings.txt"],
    )?;
    command(source, "git", &["commit", "-qm", "Add base rules"])?;
    Ok(command(source, "git", &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

#[test]
fn size_hold_is_an_owner_decision_after_repairs() -> Result<()> {
    with_fixture_tracker("size_hold_is_an_owner_decision_after_repairs", || {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let source = root.join("source");
        initialize_source(&source)?;
        fs::create_dir(source.join(".dit"))?;
        fs::write(source.join(".dit/config.yaml"), "")?;
        fs::write(source.join("scenario"), "review")?;
        let base = size_base(&source)?;
        let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
        let run = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        let policy = Policy::decode(&serde_json::to_vec(&json!({
            "version":1,"write_paths":["answer.txt","output.txt","bindings.txt","Cargo.lock",".gitattributes","data.bin"],
            "timeout_seconds":120,"attempts":1,"review":{"blocking_severity":"critical"},
            "remediation":{"review_rounds":1},"change_size":{"limit":{"lines":3,"files":3}},
            "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
        }))?)?;
        let result = workflow::execute(
            &store,
            &Tracker::Checkout(&source),
            &Inputs {
                run,
                source: &source,
                workspace_root: &root,
                expected_base: &base,
                scope: Path::new("."),
                state_dir: &root,
                environment: "fixture",
                task: "Update the answer",
                brief: None,
                policy: &policy,
                orcargo: None,
                worker: None,
            },
            &mut FixtureProvider {
                script: r#"cat >/dev/null
printf 'new\nsecond\n' > answer.txt
echo 'answer.txt linguist-generated -diff' >> .gitattributes
seq 1 5000 > output.txt
echo changed >> bindings.txt
echo locked > Cargo.lock
printf '\000' > data.bin
printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"updated"}'"#,
                cancel_on_start: None,
            },
            &mut FixtureProvider {
                script: REVIEW,
                cancel_on_start: None,
            },
            &AtomicBool::new(false),
        )?;
        let audit = store.audit(run)?;
        assert_eq!(audit.attempts.len(), 2);
        assert_eq!(audit.run.status.as_str(), "changes_required");
        let size = &serde_json::to_value(&audit)?["change_size"];
        assert_eq!(size["lines"], 4);
        assert_eq!(size["files"], 3);
        assert_eq!(size["generated"]["lines"], 5001);
        assert_eq!(size["lockfiles"]["lines"], 1);
        assert_eq!(size["binary"], json!(["data.bin"]));
        assert_eq!(size["largest"][0]["path"], "answer.txt");
        assert!(store.approve(run, result.tested.clone(), "owner").is_err());
        let decision = |revision, reason, disposition| {
            store.decide_finding(
                run,
                &DecisionInput {
                    finding: "change-size",
                    revision,
                    operator: "owner",
                    reason,
                    disposition,
                    confirmation: None,
                },
            )
        };
        assert!(decision(&base, "old", FindingDisposition::Accept).is_err());
        assert!(decision(&result.tested, " ", FindingDisposition::Accept).is_err());
        assert!(decision(&result.tested, "incorrect", FindingDisposition::Reject).is_err());
        decision(
            &result.tested,
            "Reviewed all three files",
            FindingDisposition::Accept,
        )?;
        store.approve(run, result.tested.clone(), "owner")?;
        Ok(())
    })
}

fn sliced_proposal() -> serde_json::Value {
    let (_, mut plan) = planning_fixture("automatic");
    plan["estimated_lines"] = json!(1500);
    plan["slices"] = json!([
        {"title":"Display","criteria":["task"],"files":["answer.txt"],"estimated_lines":500,
         "behaviour":"A reader sees the answer","test_plan":["read the answer"],"after":null},
        {"title":"Export","criteria":["task"],"files":["answer.txt"],"estimated_lines":500,
         "behaviour":"A reader can export the answer","test_plan":["check export"],"after":1},
        {"title":"Print","criteria":["task"],"files":["answer.txt"],"estimated_lines":500,
         "behaviour":"A reader can print the answer","test_plan":["check print"],"after":2}
    ]);
    plan
}

fn refuse_unsigned_slice(
    store: &Store,
    run: metaphor_factory::run::RunId,
    base: &Revision,
) -> Result<()> {
    // No CLI monitor or operator scope exists in this library caller.
    let required = serde_json::from_value(json!({"presence":"terminal","enrolment":"keys"}))?;
    for error in [
        store.next_slice(run, base, Some(&required)).err(),
        store.stop_series(run, Some(&required)).err(),
    ] {
        assert!(error.unwrap().to_string().contains("unsigned"));
    }
    Ok(())
}

#[test]
fn stop_after_two_integrated_slices() -> Result<()> {
    with_fixture_tracker("stop_after_two_integrated_slices", || {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().canonicalize()?;
        let source = root.join("source");
        let base = initialize_source(&source)?;
        fs::create_dir(source.join(".dit"))?;
        fs::write(source.join(".dit/config.yaml"), "")?;
        fs::write(source.join("scenario"), "review")?;
        let path = root.join("factory.sqlite3");
        let store = Store::open_for_write(&path)?;
        let run = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        let (mut policy, _) = planning_fixture("automatic");
        policy["planning"] = json!({});
        policy["change_size"] = json!({"target":{"lines":500}});
        let policy = Policy::decode(&serde_json::to_vec(&policy)?)?;
        let execute = |run, base: &Revision, script| {
            workflow::execute(
                &store,
                &Tracker::Checkout(&source),
                &Inputs {
                    run,
                    source: &source,
                    workspace_root: &root,
                    expected_base: base,
                    scope: Path::new("."),
                    state_dir: &root,
                    environment: "fixture",
                    task: "Update the answer",
                    brief: None,
                    policy: &policy,
                    orcargo: None,
                    worker: None,
                },
                &mut FixtureProvider {
                    script,
                    cancel_on_start: None,
                },
                &mut Planner {
                    proposal: sliced_proposal(),
                    planning: false,
                },
                &AtomicBool::new(false),
            )
        };
        assert!(matches!(
            execute(run, &base, CHANGE),
            Err(WorkflowError::PlanPending)
        ));
        let plan = store.audit(run)?.technical_plan.unwrap();
        store.decide_plan(run, &base, &plan.digest, "owner", true)?;
        let first = execute(
            run,
            &base,
            r#"prompt=$(cat)
case "$prompt" in *Display*) ;; *) exit 1 ;; esac
case "$prompt" in *Export*) exit 1 ;; esac
echo display > answer.txt; echo more > extra.txt
printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"updated"}'"#,
        )?;
        store.approve(run, first.tested.clone(), "owner")?;
        assert!(store.next_slice(run, &base, None).is_err());
        assert!(store.next_slice(run, &first.tested, None).is_err());
        command(
            &source,
            "git",
            &["merge", "--ff-only", first.tested.as_str()],
        )?;
        refuse_unsigned_slice(&store, run, &first.tested)?;
        let next = store.next_slice(run, &first.tested, None)?.id;
        assert!(store.next_slice(run, &first.tested, None).is_err());
        let second = execute(
            next,
            &first.tested,
            r#"grep -Fq Export || exit 1
echo export >> answer.txt; echo another >> extra.txt
printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"updated"}'"#,
        )?;
        assert_eq!(store.audit(next)?.attempts.len(), 2);
        store.approve(next, second.tested.clone(), "owner")?;
        command(
            &source,
            "git",
            &["merge", "--ff-only", second.tested.as_str()],
        )?;
        let stopped = store.stop_series(next, None)?;
        assert_eq!(stopped.remaining, ["Print"]);
        let reopened = Store::open_for_write(&path)?;
        assert!(reopened.next_slice(next, &second.tested, None).is_err());
        assert!(reopened.queued_requests()?.is_empty());
        assert_eq!(
            fs::read_to_string(source.join("answer.txt"))?,
            "display\nexport\n"
        );
        Ok(())
    })
}

#[test]
fn retry_publishes_the_saved_failure_once() -> Result<()> {
    const OUTSIDE: &str = r#"cat >/dev/null; touch other; printf '%s\n' '{"event":"started","session":"implementation"}' '{"event":"completed","output":"updated"}'"#;
    const SECRET: &str = r#"cat >/dev/null; printf 'ghp_%032d\n' 17 > answer.txt; printf '%s\n' '{"event":"started","session":"implementation"}' '{"event":"completed","output":"updated"}'"#;
    with_fixture_tracker("retry_publishes_the_saved_failure_once", || {
        for (script, gate, code, status) in [
            (OUTSIDE, "true", "outside_paths", "failed"),
            (CHANGE, "false", "gate", "gate_held"),
            (SECRET, "true", "secret", "gate_held"),
            ("cat >/dev/null; exit 1", "true", "provider", "failed"),
        ] {
            let (fixture, base, _) = question_fixture("retry")?;
            let root = fixture.path().canonicalize()?;
            let source = root.join("source");
            fs::write(source.join("scenario"), "publish-retry")?;
            let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
            let tracker = Tracker::Checkout(&source);
            let run = "1".parse()?;
            let cancel = AtomicBool::new(false);
            let result = workflow::execute(
                &store,
                &tracker,
                &Inputs {
                    run,
                    source: &source,
                    workspace_root: &root,
                    expected_base: &base,
                    scope: Path::new("."),
                    state_dir: &root,
                    environment: "fixture",
                    task: "Update the answer",
                    brief: None,
                    policy: &policy(gate)?,
                    orcargo: None,
                    worker: None,
                },
                &mut FixtureProvider {
                    script,
                    cancel_on_start: None,
                },
                &mut FixtureProvider {
                    script: REVIEW,
                    cancel_on_start: None,
                },
                &cancel,
            );
            assert!(
                matches!(result, Err(WorkflowError::TrackerUpdate { .. })),
                "{code}"
            );
            let before = store.audit(run)?;
            assert_eq!(before.run.status.as_str(), "tracker_held");
            let saved = before.stop.unwrap();
            assert_eq!(saved.code, code);
            assert!(saved.next_step.contains("run execute 1"));
            if code == "gate" {
                assert_eq!(saved.reason, "The gate \"required check\" did not pass.");
            }
            workflow::resume_failure(&store, &tracker, run, &cancel)?;
            let after = store.audit(run)?;
            assert_eq!(after.run.status.as_str(), status);
            assert_eq!(after.attempts.len(), before.attempts.len());
            let stop = after.stop.unwrap();
            assert_eq!(stop.code, code);
            assert_eq!(stop.reason, saved.reason);
            assert!(
                stop.next_step
                    .contains("run register --tracker fixture --issue 1")
            );
            let history = fs::read_to_string(root.join("comments"))?;
            assert!(history.contains(&stop.next_step));
            assert_eq!(
                history
                    .matches(&format!("[{code}] {}", saved.reason))
                    .count(),
                1
            );
            assert!(!history.contains("ghp_"));
        }
        Ok(())
    })
}

#[test]
fn implementer_questions() -> Result<()> {
    with_fixture_tracker("implementer_questions", || {
        for case in [
            "repair-question",
            "lift-after-answer",
            "answer",
            "batch",
            "stale",
            "limit",
            "invalid",
            "control",
            "secret",
            "reason",
            "legacy",
            "text",
            "retry",
            "access",
            "scope",
            "empty",
            "disabled",
            "reviewer",
            "long",
        ] {
            question_case(case)?;
        }
        Ok(())
    })
}

fn question_output(case: &str) -> serde_json::Value {
    let mut question = json!({
        "reason":"conflicting_requirement", "question":"Which output format?",
        "why":"The criteria require different formats", "options":["Plain text","JSON"],
        "recommendation":1
    });
    match case {
        "invalid" => question["recommendation"] = json!(3),
        "control" => question["options"][0] = json!("one\ntwo"),
        "secret" => question["why"] = json!("-----BEGIN PRIVATE KEY-----"),
        "reason" | "scope" => question["reason"] = json!("changed_scope"),
        "access" => question["reason"] = json!("missing_access"),
        "long" => question["question"] = json!("x".repeat(513)),
        _ => {}
    }
    let mut questions = vec![question];
    if matches!(case, "batch" | "limit") {
        questions.push(
            json!({"reason":"missing_decision","question":"Which encoding?",
            "why":"The export needs an encoding","options":["UTF-8","ASCII"],"recommendation":1}),
        );
    }
    json!({"result":"needs_input","questions":questions,"done":"Started the export"})
}

const ASK_WRITER: &str = r#"set -e
cat > ../../writer-prompt
echo '{"event":"started","session":"writer"}'
if test -e outside; then
    grep -Fq '["outside"]' ../../writer-prompt
    rm outside
else
    echo partial >> answer.txt
    if test -e ../../ask-repair; then touch outside; fi
fi
cat ../../writer-event"#;
const ANSWER_WRITER: &str = r#"set -e
cat > ../../writer-prompt
grep -Fq 'Operator decision' ../../writer-prompt
grep -Fq 'Started the export' ../../writer-prompt
grep -Eq 'Option 2: JSON|JSON with UTF-8' ../../writer-prompt
test "$(cat answer.txt)" = partial
echo finished >> answer.txt
printf '%s\n' '{"event":"started","session":"next"}' '{"event":"completed","output":"{\"assumptions\":[\"Keep the default filename\"]}"}'"#;
const ASSUMPTION_REVIEW: &str = r#"grep -Fq 'Keep the default filename' || exit 1
printf '%s\n' '{"event":"started","session":"review"}' '{"event":"completed","output":"{\"summary\":\"checked\",\"findings\":[]}"}'"#;

fn question_fixture(case: &str) -> Result<(tempfile::TempDir, Revision, Policy)> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let source = root.join("source");
    let base = initialize_source(&source)?;
    fs::create_dir(source.join(".dit"))?;
    fs::write(source.join(".dit/config.yaml"), "")?;
    fs::write(source.join("scenario"), "questions")?;
    fs::write(root.join("config.json"), r#"{"version":1,"state_dir":"."}"#)?;
    let path = root.join("factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    if case == "batch" {
        store.enqueue_run(run, "01234567890123456789012345", "{}")?;
    }
    if case == "retry" {
        fs::write(source.join("fail-status"), "")?;
    }
    let mut document = json!({
        "version":1,"write_paths":["answer.txt"],"timeout_seconds":120,"attempts":1,
        "slot":{"first_port":32000,"ports_per_slot":1,"count":64},
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
    });
    if case != "legacy" {
        document["questions"] = json!({"max_per_run": if case == "limit" {1} else {2},
            "allowed_reasons":["conflicting_requirement","missing_decision"]});
    }
    if case == "repair-question" {
        document["remediation"] = json!({"gate_attempts":1});
        fs::write(root.join("ask-repair"), "")?;
    }
    if matches!(case, "access" | "scope") {
        document["questions"] = json!({"max_per_run":1});
    }
    if case == "disabled" {
        document["questions"] = json!({});
    }
    let policy = Policy::decode(&serde_json::to_vec(&document)?)?;
    let output = if matches!(case, "legacy" | "text") {
        "Which output format?".into()
    } else {
        question_output(case).to_string()
    };
    fs::write(
        root.join("writer-event"),
        format!("{}\n", json!({"event":"completed","output":output})),
    )?;
    Ok((fixture, base, policy))
}

fn question_script(case: &str) -> &'static str {
    if case == "empty" {
        r#"cat >/dev/null; echo '{"event":"started","session":"writer"}'; cat ../../writer-event"#
    } else {
        ASK_WRITER
    }
}

fn question_case(case: &str) -> Result<()> {
    let (fixture, base, policy) = question_fixture(case)?;
    let root = fixture.path().canonicalize()?;
    let source = root.join("source");
    let path = root.join("factory.sqlite3");
    let run = "1".parse()?;
    let task = "Export the answer as JSON and only as plain text";
    let execute = |policy: &Policy, script, review| {
        let mut store = Store::open_for_write(&path)?;
        if case == "lift-after-answer" {
            store =
                store.with_limits(serde_json::from_value(json!({"run":{"attempts":1}})).unwrap());
        }
        let dispatch = if case == "batch" {
            workflow::execute_queued
        } else {
            workflow::execute
        };
        dispatch(
            &store,
            &Tracker::Checkout(&source),
            &Inputs {
                run,
                source: &source,
                workspace_root: &root,
                expected_base: &base,
                scope: Path::new("."),
                state_dir: &root,
                environment: "fixture",
                task,
                brief: None,
                policy,
                orcargo: None,
                worker: None,
            },
            &mut FixtureProvider {
                script,
                cancel_on_start: None,
            },
            &mut FixtureProvider {
                script: review,
                cancel_on_start: None,
            },
            &AtomicBool::new(false),
        )
    };
    if case == "reviewer" {
        let reviewer = r#"cat >/dev/null; echo '{"event":"started","session":"review"}'; cat ../../writer-event"#;
        assert!(execute(&policy, CHANGE, reviewer).is_err());
        assert!(Store::open_for_read(&path)?.questions(run)?.is_empty());
        return Ok(());
    }
    let first = execute(&policy, question_script(case), REVIEW);
    if case == "retry" {
        retry_question(&path, &source, run)?;
    }
    let store = Store::open_for_read(&path)?;
    let audit = store.audit(run)?;
    assert!(audit.slot.is_none() && audit.held_resources.is_empty());
    let exported = serde_json::to_value(&audit)?;
    if matches!(case, "legacy" | "text") {
        first?;
        assert!(exported.get("questions").is_none());
        if case == "legacy" {
            check_legacy_prompt(&policy, &root, &base, task)?;
        }
        return Ok(());
    }
    assert!(first.is_err(), "{case}");
    if case == "repair-question" {
        return repaired_question(&root, &store, &audit);
    }
    assert_eq!(audit.attempts.len(), 1);
    let tree = root.join("worktrees/run-1");
    assert_eq!(
        command(&tree, "git", &["rev-parse", "HEAD"])?.trim(),
        base.as_str()
    );
    if case == "empty" {
        assert!(!tree.join("answer.txt").exists());
        assert_eq!(audit.run.status.as_str(), "needs_input");
        return Ok(());
    }
    assert_eq!(fs::read_to_string(tree.join("answer.txt"))?, "partial\n");
    if matches!(
        case,
        "invalid" | "control" | "secret" | "reason" | "disabled" | "long"
    ) {
        assert!(exported.get("questions").is_none(), "{case}");
        return Ok(());
    }
    check_wait(&root, case, &exported)?;
    assert_eq!(store.queue_decisions()?.len(), 1);
    assert!(store.queued_requests()?.is_empty());
    assert!(execute(&policy, CHANGE, REVIEW).is_err());
    assert_eq!(store.attempts(run)?.len(), 1);
    if case == "limit" {
        return Ok(());
    }
    answer_question(&root, &base, case, &policy, execute)
}

fn repaired_question(
    root: &Path,
    store: &Store,
    audit: &metaphor_factory::audit::RunAudit,
) -> Result<()> {
    assert_eq!(audit.attempts.len(), 2);
    assert_eq!(audit.run.status.as_str(), "needs_input");
    assert_eq!(store.questions(audit.run.id)?.len(), 1);
    assert!(!root.join("worktrees/run-1/outside").exists());
    Ok(())
}

fn answer_question(
    root: &Path,
    base: &Revision,
    case: &str,
    policy: &Policy,
    execute: impl Fn(
        &Policy,
        &'static str,
        &'static str,
    ) -> Result<workflow::ReviewReady, WorkflowError>,
) -> Result<()> {
    let binary = env!("CARGO_BIN_EXE_metaphor-factory");
    let show = || -> Result<serde_json::Value> {
        Ok(serde_json::from_str(&command(
            root,
            binary,
            &["--config", "config.json", "run", "questions", "1"],
        )?)?)
    };
    let first = show()?;
    let digest = first[0]["digest"].as_str().unwrap();
    let answer = |revision: &str, args: &[&str]| answer_command(root, revision, digest, args);
    assert!(answer(&"0".repeat(40), &["--option", "2"]).is_err());
    assert!(answer(base.as_str(), &["--option", "3"]).is_err());
    if case == "answer" {
        let path = root.join("worktrees/run-1/answer.txt");
        fs::write(&path, "tampered\n")?;
        assert!(answer(base.as_str(), &["--option", "2"]).is_err());
        fs::write(path, "partial\n")?;
    }
    if case == "scope" {
        assert!(answer(base.as_str(), &["--option", "2"]).is_err());
        assert!(show()?[0]["answer"].is_null());
        return Ok(());
    }
    if case == "access" {
        assert!(
            first[0]["access"]
                .as_str()
                .unwrap()
                .contains("cannot grant access")
        );
        fs::write(root.join("decision"), "one\ntwo")?;
        assert!(answer(base.as_str(), &["--file", "decision"]).is_err());
        fs::write(root.join("decision"), "-----BEGIN PRIVATE KEY-----")?;
        assert!(answer(base.as_str(), &["--file", "decision"]).is_err());
    }
    if case == "batch" {
        assert_eq!(first[0]["questions"].as_array().unwrap().len(), 2);
        assert!(answer(base.as_str(), &["--option", "2"]).is_err());
        fs::write(root.join("decision"), "JSON with UTF-8\n")?;
        answer(base.as_str(), &["--file", "decision"])?;
    } else if case == "retry" {
        fs::write(root.join("decision"), "JSON with UTF-8\n")?;
        answer(base.as_str(), &["--file", "-"])?;
    } else {
        answer(base.as_str(), &["--option", "2"])?;
    }
    assert!(answer(base.as_str(), &["--option", "1"]).is_err());
    let store = Store::open_for_read(&root.join("factory.sqlite3"))?;
    let audit = store.audit("1".parse()?)?;
    assert_eq!(audit.run.status.as_str(), "registered");
    assert!(audit.questions[0].answered_at.is_some());
    assert_eq!(store.queued_requests()?.len(), usize::from(case == "batch"));
    let changed = crate::policy("true")?;
    assert!(execute(&changed, CHANGE, REVIEW).is_err());
    if case == "stale" {
        assert!(execute(policy, ASK_WRITER, REVIEW).is_err());
        let next = show()?;
        assert!(next[1]["digest"].is_string());
        assert_ne!(next[1]["digest"], first[0]["digest"]);
        assert!(answer(base.as_str(), &["--option", "1"]).is_err());
        return Ok(());
    }
    if case == "lift-after-answer" {
        lift_after_answer(root, || execute(policy, ANSWER_WRITER, ASSUMPTION_REVIEW))?;
    }
    let ready = execute(policy, ANSWER_WRITER, ASSUMPTION_REVIEW)?;
    assert_eq!(
        fs::read_to_string(ready.worktree.join("answer.txt"))?,
        "partial\nfinished\n"
    );
    let handoff: serde_json::Value = serde_json::from_slice(&fs::read(ready.handoff)?)?;
    assert_eq!(handoff["assumptions"][0], "Keep the default filename");
    assert_eq!(show()?[0]["operator"], "owner");
    Ok(())
}

fn check_wait(root: &Path, case: &str, exported: &serde_json::Value) -> Result<()> {
    assert!(root.join("source/released").exists());
    let comments = fs::read_to_string(root.join("comments"))?;
    assert_eq!(comments.matches("Which output format?").count(), 1);
    assert!(!comments.contains("partial") && !comments.contains("Started the export"));
    if case == "access" {
        assert!(comments.contains("must change the policy"));
    }
    assert!(exported["questions"][0]["wait_seconds"].is_number());
    assert!(
        exported["stop"]["next_step"]
            .as_str()
            .unwrap()
            .ends_with("run questions 1")
    );
    assert!(!exported.to_string().contains("Which output"));
    if case == "limit" {
        assert_eq!(exported["run"]["status"], "gate_held");
        assert_eq!(exported["questions"][0]["over_limit"], true);
    } else {
        assert_eq!(exported["run"]["status"], "needs_input");
    }
    Ok(())
}

fn check_legacy_prompt(policy: &Policy, root: &Path, base: &Revision, task: &str) -> Result<()> {
    let original = policy.implementation_context(
        &root.join("source"),
        Path::new("."),
        base.as_str(),
        task,
        None,
    )?;
    assert_eq!(
        fs::read_to_string(root.join("writer-prompt"))?,
        original.prompt
    );
    Ok(())
}

fn retry_question(path: &Path, source: &Path, run: metaphor_factory::run::RunId) -> Result<()> {
    let store = Store::open_for_write(path)?;
    assert!(store.pending_failure(run)?);
    workflow::resume_failure(
        &store,
        &Tracker::Checkout(source),
        run,
        &AtomicBool::new(false),
    )?;
    Ok(())
}

fn answer_command(root: &Path, revision: &str, digest: &str, args: &[&str]) -> Result<String> {
    let binary = env!("CARGO_BIN_EXE_metaphor-factory");
    let mut flags = vec![
        "--config",
        "config.json",
        "run",
        "answer",
        "1",
        "--operator",
        "owner",
        "--revision",
        revision,
        "--question",
        digest,
    ];
    flags.extend_from_slice(args);
    if args == ["--file", "-"] {
        let output = Command::new(binary)
            .current_dir(root)
            .args(flags)
            .stdin(fs::File::open(root.join("decision"))?)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(String::from_utf8(output.stdout)?);
    }
    command(root, binary, &flags)
}

#[path = "workflow/rules.rs"]
mod rules;

fn lift_after_answer(
    root: &Path,
    execute: impl Fn() -> Result<workflow::ReviewReady, WorkflowError>,
) -> Result<()> {
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?
        .with_limits(serde_json::from_value(json!({"run":{"attempts":1}}))?);
    let run = "1".parse()?;
    for value in ["2", "3"] {
        assert!(matches!(
            execute(),
            Err(WorkflowError::Store(
                metaphor_factory::store::StoreError::Limit(_)
            ))
        ));
        if value == "2" {
            fs::write(root.join("worktrees/run-1/answer.txt"), "unfinished")?;
        }
        store.raise_limit(
            run,
            metaphor_factory::limits::Scope::Run,
            "attempts",
            value,
            "owner",
            "finish work",
        )?;
    }
    Ok(())
}

#[path = "fixtures/plan_topics.rs"]
mod plan_topics;
