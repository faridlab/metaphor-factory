use super::*;
use crate::{
    git,
    provider::{AuthStatus, Capabilities, Event, Invocation},
    run::TaskRef,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::process::Command;

fn document() -> Value {
    json!({
        "version":1, "workflow":"bugfix.v1", "timeout_seconds":5, "attempts":1,
        "write_paths":["tests","answer"],
        "bugfix":{"test_paths":["tests"],"gate":"regression",
            "runner":{"kind":"expected_text","failed":"wrong answer","passed":"right answer"}},
        "gates":[{"name":"regression","operation":{"kind":"native","program":"sh","args":["-c","sh tests/check.sh"]}}]
    })
}

#[test]
fn bugfix_requires_scoped_test_paths_and_a_named_gate() -> Result<()> {
    for paths in [json!([]), json!(["../tests"]), json!(["outside"])] {
        let mut policy = document();
        policy["bugfix"]["test_paths"] = paths;
        let error = Policy::decode(&serde_json::to_vec(&policy)?).err().unwrap();
        assert!(error.to_string().contains("test_paths"), "{error}");
    }
    let mut policy = document();
    policy["bugfix"]["gate"] = json!("absent");
    assert!(Policy::decode(&serde_json::to_vec(&policy)?).is_err());
    Ok(())
}

const TEST: &str =
    "if grep -qx 42 answer; then echo 'right answer'; else echo 'wrong answer'; exit 1; fi";
const FIX: &str = "echo 42 >answer";

struct Script<'a> {
    scripts: &'a [&'a str],
    prompts: std::cell::RefCell<Vec<String>>,
}

impl Adapter for Script<'_> {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        Ok(Capabilities {
            features: crate::provider::Features::default(),
            version: "fixture".into(),
            roles: vec![Role::Implement, Role::Review],
            authentication: AuthStatus::Unknown,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        let mut prompts = self.prompts.borrow_mut();
        let script = self.scripts[prompts.len()];
        prompts.push(request.prompt.to_owned());
        let (action, report) = match script {
            "review" => (String::new(), json!({"summary":"checked","findings":[]})),
            "cannot" => (
                "echo discarded >answer".into(),
                json!({"status":"cannot_reproduce","evidence":"missing sample input"}),
            ),
            "outside" => (
                "echo changed >answer".into(),
                json!({"status":"ready","root_cause":"off by one","reproduction":["read answer"]}),
            ),
            "too long" => (
                String::new(),
                json!({"status":"cannot_reproduce","evidence":"x".repeat(513)}),
            ),
            "interrupt" | "reuse" => ("echo unfinished >answer; exit 1".into(), json!({})),
            fix if fix.starts_with("echo 42") => (
                fix.to_owned(),
                json!({"fix":"restore final increment","prevention":"keep boundary check"}),
            ),
            test => (
                format!("mkdir -p tests; cat >tests/check.sh <<'END'\n{test}\nEND"),
                json!({"status":"ready","root_cause":"off by one","reproduction":["read answer"]}),
            ),
        };
        let mut command = Command::new("sh");
        let body = format!(
            "cat >/dev/null\n{action}\nprintf '%s\\n' '{{\"event\":\"started\",\"session\":\"fixture\"}}' \"$1\""
        );
        let reply = json!({"event":"completed","output":report.to_string()});
        command
            .current_dir(request.checkout)
            .args(["-c", &body, "fixture", &reply.to_string()]);
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

fn initialize(source: &Path) -> Result<Revision> {
    fs::create_dir(source)?;
    fs::write(source.join("answer"), "41\n")?;
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "test@example.invalid"],
        &["add", "answer"],
        &["commit", "-qm", "initial"],
    ] {
        git::output(source, args)?;
    }
    Ok(git::text(source, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

fn scenario(scripts: &[&str], repairs: u8, expected: &str) -> Result<()> {
    let root = tempfile::tempdir()?;
    let state = root.path();
    let source = state.join("source");
    let base = initialize(&source)?;
    let store = Store::open_for_write(&state.join("state.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let mut policy = document();
    policy["remediation"] = json!({"gate_attempts":repairs});
    policy["gates"][0]["reuse_on_resume"] = json!(scripts.contains(&"reuse"));
    let policy = Policy::decode(&serde_json::to_vec(&policy)?)?;
    let input = Inputs {
        run,
        source: &source,
        workspace_root: state,
        expected_base: &base,
        scope: Path::new("."),
        state_dir: state,
        environment: "fixture",
        task: "Correct the answer",
        brief: None,
        policy: &policy,
        orcargo: None,
        worker: None,
    };
    let claim = crate::dit::Claim {
        actor: "fixture".into(),
        issue_id: "fixture".into(),
    };
    store.bind_issue(run, &claim.issue_id)?;
    resume::start(&store, &input, &claim, false)?;
    let mut provider = Script {
        scripts,
        prompts: std::cell::RefCell::default(),
    };
    let mut reviewer = Script {
        scripts: &["review"],
        prompts: std::cell::RefCell::default(),
    };
    let mut execute = |progress, archive| -> Result<_, WorkflowError> {
        stages(
            &store,
            &input,
            StageStart {
                writer: RepositoryWriter::acquire(&source)?,
                progress,
                archive,
            },
            &mut provider,
            &mut reviewer,
            &AtomicBool::new(false),
            &|| Ok(()),
        )
    };
    let mut result = execute(None, false);
    if scripts.contains(&"interrupt") || scripts.contains(&"reuse") {
        assert!(result.is_err());
        let restart = interrupt(&store, &input)?;
        result = execute(restart.progress, restart.archive);
        let gates: u32 = store.connection.query_row(
            "SELECT count(*) FROM attempt_events WHERE name='gate_finished'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(gates, if scripts.contains(&"reuse") { 2 } else { 3 });
    }
    assert_eq!(provider.prompts.borrow().len(), scripts.len());
    assert_eq!(fs::read_to_string(source.join("answer"))?, "41\n");
    let audit = serde_json::to_value(store.audit(run)?)?;
    if expected == "ok" {
        check_proofs(&store, state, &base, &reviewer, &audit, result?)?;
    } else {
        assert!(reviewer.prompts.borrow().is_empty());
        let status = final_status(&result, &Ok(()));
        let error = result.err().unwrap().to_string();
        assert!(error.contains(expected), "{error}");
        if expected == "not reproduced" {
            assert_eq!(status.as_str(), "not_reproduced");
            assert!(audit["bugfix"].to_string().contains("missing sample input"));
            let checkout = state.join(format!("worktrees/run-{}", run.get()));
            assert_eq!(
                git::text(&checkout, &["rev-parse", "HEAD"])?.trim(),
                base.as_str()
            );
            assert_eq!(git::status(&checkout)?.len(), 0);
        }
    }
    if repairs > 0 {
        assert!(provider.prompts.borrow()[1].contains("passed on the base"));
    }
    Ok(())
}

fn interrupt(store: &Store, input: &Inputs<'_>) -> Result<resume::Restart> {
    // Model a stopped provider with a dirty checkout and no completion event.
    let run = input.run;
    store.connection.execute(
        "UPDATE run_checkpoints SET runner=NULL WHERE run_id=?1",
        [run.get()],
    )?;
    store.connection.execute(
        "UPDATE attempts SET status='interrupted' WHERE run_id=?1 AND status='failed'",
        [run.get()],
    )?;
    store.set_status(run, RunStatus::Interrupted)?;
    let restart = resume::check(store, input, store.run(run)?.status, true)?;
    assert!(restart.archive);
    store.clean_stopped(run, None)?;
    Ok(restart)
}

fn check_proofs(
    store: &Store,
    state: &Path,
    base: &Revision,
    reviewer: &Script<'_>,
    audit: &Value,
    ready: ReviewReady,
) -> Result<()> {
    let run = ready.run;
    let proof = &audit["bugfix"];
    assert_eq!(proof["base"], base.as_str());
    assert_eq!(proof["before"]["outcome"], "failed");
    assert_eq!(proof["after"]["outcome"], "passed");
    assert_eq!(proof["after"]["revision"], ready.tested.as_str());
    let receipt: Value =
        serde_json::from_slice(&fs::read(ready.handoff.with_file_name("bugfix.json"))?)?;
    assert_eq!(&receipt, proof);
    assert_eq!(proof["before"]["revision"], proof["test"]);
    let prompt = &reviewer.prompts.borrow()[0];
    for text in ["off by one", "wrong answer", "right answer", "root cause"] {
        assert!(prompt.contains(text), "{prompt}");
    }
    let after = state.join(proof["after"]["artifact"].as_str().unwrap());
    let original = fs::read(&after)?;
    fs::write(&after, "{}")?;
    assert!(matches!(
        store.approve(run, ready.tested.clone(), "operator"),
        Err(ApprovalError::Unproven)
    ));
    fs::write(after, original)?;
    let approval = store.approve(run, ready.tested.clone(), "operator")?;
    assert_eq!(
        approval.bugfix.as_deref(),
        Some(
            "Root cause: off by one. Fix: restore final increment. Prevention: keep boundary check."
        )
    );
    fs::write(
        state.join(proof["before"]["artifact"].as_str().unwrap()),
        "{}",
    )?;
    assert!(store.approve(run, ready.tested, "operator").is_err());
    Ok(())
}

#[test]
fn proves_the_same_test_before_and_after_the_fix() -> Result<()> {
    scenario(&[TEST, FIX], 0, "ok")
}

#[test]
fn passing_on_base_consumes_a_test_repair_before_any_fix() -> Result<()> {
    scenario(&["echo 'right answer'"], 0, "not proven")?;
    scenario(&["echo 'right answer'", TEST, FIX], 1, "ok")
}

#[test]
fn compilation_errors_and_empty_selections_never_reach_the_fix() -> Result<()> {
    scenario(&["if syntax error"], 0, "not proven")?;
    scenario(&["echo 'running 0 tests'"], 0, "not proven")?;
    scenario(
        &["echo 'wrong answer'; echo 'could not compile'; exit 1"],
        0,
        "not proven",
    )?;
    scenario(
        &["echo 'wrong answer'; echo 'test not found'; exit 1"],
        0,
        "not proven",
    )
}

#[test]
fn rejects_an_edited_regression_and_an_empty_green_run() -> Result<()> {
    scenario(
        &[
            "if grep -qx 42 answer; then echo 'running 0 tests'; else echo 'wrong answer'; exit 1; fi",
            FIX,
        ],
        0,
        "not proven",
    )?;
    scenario(
        &[
            "echo 'wrong answer'; exit 1",
            "echo 42 >answer; echo changed >tests/check.sh",
        ],
        0,
        "test",
    )
}

#[test]
fn cannot_reproduce_stops_with_evidence() -> Result<()> {
    scenario(&["cannot"], 0, "not reproduced")
}

#[test]
fn interrupted_fix_resumes_at_the_proven_test() -> Result<()> {
    scenario(&[TEST, "interrupt", FIX], 0, "ok")?;
    scenario(&[TEST, "reuse", FIX], 0, "ok")
}

#[test]
fn test_step_rejects_production_edits_and_oversized_reports() -> Result<()> {
    scenario(&["outside"], 0, "outside the approved paths")?;
    scenario(&["too long"], 0, "not proven")
}
