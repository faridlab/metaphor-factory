use super::scripted::{Script, exercise, initialize};
use super::*;
use crate::{git, run::TaskRef};
use anyhow::Result;
use serde_json::{Value, json};

fn document() -> Value {
    json!({
        "version":1, "workflow":"bugfix.v1", "timeout_seconds":120, "attempts":1,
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
    let mut provider = Script {
        scripts,
        prompts: std::cell::RefCell::default(),
    };
    let mut reviewer = Script {
        scripts: &["review"],
        prompts: std::cell::RefCell::default(),
    };
    let result = exercise(&store, &input, &mut provider, &mut reviewer)?;
    for prompt in provider.prompts.borrow().iter() {
        assert!(prompt.contains(r#"Write scope: ["tests","answer"]"#));
    }
    if scripts.contains(&"interrupt") || scripts.contains(&"reuse") {
        let gates: u32 = store.connection.query_row(
            "SELECT count(*) FROM attempt_events WHERE name IN ('gate_finished','baseline_finished')",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(gates, if scripts.contains(&"reuse") { 2 } else { 3 });
    }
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
    if scripts.len() == 3 && scripts[1].ends_with("touch outside") {
        assert!(provider.prompts.borrow()[2].contains(r#"["outside"]"#));
    } else if scripts.len() == 3 && scripts[0].starts_with("run ") {
        let repair = &provider.prompts.borrow()[2];
        assert!(repair.contains("Failed mandatory gate"));
        assert!(repair.contains(prompts::LOCKED_TESTS));
        assert!(repair.contains("leave the code unchanged"));
        assert!(!repair.contains("You may correct a test"));
    } else if matches!(scripts, ["outside"]) {
        assert_eq!(provider.prompts.borrow().len(), 1);
    } else if repairs > 0 {
        assert!(provider.prompts.borrow()[1].contains("passed on the base"));
    }
    Ok(())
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
fn scope_repair_repeats_the_strict_fix_report() -> Result<()> {
    scenario(
        &[
            TEST,
            "echo 42 >answer; touch outside",
            "echo 42 >answer; rm outside",
        ],
        1,
        "ok",
    )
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
    scenario(&["outside"], 2, "outside the approved paths")?;
    scenario(&["too long"], 0, "not proven")
}

#[test]
fn gate_repair_cannot_correct_the_regression_test() -> Result<()> {
    scenario(
        &[
            r#"run mkdir tests
echo 'echo wrong answer; exit 1' >tests/check.sh
echo '#[test] fn answer() { assert!(value() == 42); }' >tests/new.rs
report {"status":"ready","root_cause":"off by one","reproduction":["read answer"]}"#,
            FIX,
            "echo 42 >answer; echo '#[test] fn answer() { assert_eq!(value(), 42); }' >tests/new.rs",
        ],
        1,
        "protected test path",
    )
}
