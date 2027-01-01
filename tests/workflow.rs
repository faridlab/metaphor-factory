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

mod support;

struct FixtureProvider<'a> {
    script: &'static str,
    cancel_on_start: Option<&'a AtomicBool>,
}

impl Adapter for FixtureProvider<'_> {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        Ok(Capabilities {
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
        "version": 1, "write_paths": ["answer.txt"], "timeout_seconds": 3,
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
    )?;
    tracker.publish_approval(
        issue.try_into()?,
        &publication.issue,
        &publication.key,
        &approval,
        true,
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
        "version": 1, "write_paths": ["answer.txt"], "timeout_seconds": 20, "attempts": 1,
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
        "version":1, "write_paths":["answer.test.ts"], "timeout_seconds":10, "attempts":1,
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
    Tracker::Checkout(&issues).complete(1.try_into()?, &approval)?;
    let evidence = command(&issues, "dit", &["issue", "show", "#1"])?;
    assert!(evidence.contains(&format!(
        "Accepted findings by severity: critical={}.",
        ready.review.findings.len()
    )));
    assert!(!evidence.contains("Intentional synthetic change"));
    Ok(())
}
