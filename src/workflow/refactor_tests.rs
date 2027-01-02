use super::scripted::{Script, exercise, initialize};
use super::*;
use crate::{
    finding_decisions::{DecisionInput, Disposition as Decision},
    git,
    run::TaskRef,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

const DESCRIBE: &str = "run echo 'test \"$(sh answer 0)\" = 0' > tests/zero.sh";
const GOOD: &str = "run echo 'printf \"%s\\n\" \"$1\"' > answer";
const BAD: &str = "run echo 'echo 1' > answer";
const SIGNATURE: &str = "run echo 'pub fn value(n: u64) -> u64 { n }' > lib.rs";
const EDIT: &str = "run echo true > tests/one.sh";

fn document() -> Value {
    json!({
        "version":1,"workflow":"refactor.v1","attempts":1,"timeout_seconds":120,
        "write_paths":["answer","lib.rs","tests"],
        "refactor":{"tests_first":true,"test_paths":["tests"],"gates":["examples"]},
        "gates":[{"name":"examples","reuse_on_resume":true,"operation":{
            "kind":"native","program":"sh","args":["-c","for f in tests/*.sh; do sh \"$f\" || exit 1; done"]
        }}]
    })
}

#[test]
fn comparison_requires_settings_scoped_paths_and_known_gates() -> Result<()> {
    Policy::decode(&serde_json::to_vec(&document())?)?;
    for settings in [
        Value::Null,
        json!({"test_paths":["tests"],"gates":[]}),
        json!({"test_paths":["tests"],"gates":["missing"]}),
        json!({"test_paths":["../tests"],"gates":["examples"]}),
        json!({"test_paths":["tests"],"gates":["examples"],"interface_gates":["unknown"]}),
    ] {
        let mut policy = document();
        policy["refactor"] = settings;
        assert!(Policy::decode(&serde_json::to_vec(&policy)?).is_err());
    }
    let mut policy = document();
    policy.as_object_mut().unwrap().remove("workflow");
    assert!(Policy::decode(&serde_json::to_vec(&policy)?).is_err());
    Ok(())
}

struct Case {
    root: tempfile::TempDir,
    store: Store,
    result: Result<ReviewReady, WorkflowError>,
    audit: Value,
    prompts: Vec<String>,
    reviews: Vec<String>,
}

fn scenario(policy: Value, scripts: &[&str]) -> Result<Case> {
    with_workflows(policy, scripts, &[])
}

fn with_workflows(
    mut policy: Value,
    scripts: &[&str],
    imports: &[definition::Import],
) -> Result<Case> {
    let root = tempfile::tempdir()?;
    let state = root.path();
    let source = state.join("source");
    initialize(&source)?;
    fs::create_dir(source.join("tests"))?;
    fs::write(source.join("answer"), "echo \"$1\"\n")?;
    fs::write(source.join("tests/one.sh"), "test \"$(sh answer 1)\" = 1\n")?;
    fs::write(source.join("Makefile"), "check:\n\tsh tests/one.sh\n")?;
    fs::write(source.join("lib.rs"), "pub fn value(n: u32) -> u32 { n }\n")?;
    git::output(&source, &["add", "."])?;
    git::output(&source, &["commit", "-qm", "examples"])?;
    let base = git::text(&source, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    if policy["gates"][0]["operation"]["program"] == "cargo" {
        let cargo = state.join("cargo");
        fs::write(
            &cargo,
            r#"#!/bin/sh
echo 'running 1 test'
if grep -q printf answer; then
  echo "test $2 ... $3"
  if test "$3" = ignored; then
    echo 'test result: ok. 0 passed; 0 failed; 1 ignored;'
    exit 0
  fi
else
  echo 'test original ... ok'
fi
echo 'test result: ok. 1 passed; 0 failed; 0 ignored;'
"#,
        )?;
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o700))?;
        policy["gates"][0]["operation"]["program"] = json!(cargo);
    }
    let policy = Policy::decode_with_workflows(&serde_json::to_vec(&policy)?, imports)?;
    let store = Store::open_for_write(&state.join("state.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let input = Inputs {
        run,
        source: &source,
        workspace_root: state,
        expected_base: &base,
        scope: Path::new("."),
        state_dir: state,
        environment: "fixture",
        task: "Simplify the implementation",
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
    let audit = serde_json::to_value(store.audit(run)?)?;
    Ok(Case {
        root,
        store,
        result,
        audit,
        prompts: provider.prompts.into_inner(),
        reviews: reviewer.prompts.into_inner(),
    })
}

#[test]
fn refactor_proves_the_same_examples_and_resumes_after_description() -> Result<()> {
    for scripts in [&[DESCRIBE, GOOD][..], &[DESCRIBE, "interrupt", GOOD]] {
        let case = scenario(document(), scripts)?;
        let ready = case.result?;
        for prompt in &case.prompts {
            assert!(prompt.contains(r#"Write scope: ["answer","lib.rs","tests"]"#));
        }
        assert!(case.prompts[0].contains("today's behaviour"));
        assert!(!case.prompts[0].contains("Refactor production code only"));
        assert!(
            case.prompts
                .last()
                .unwrap()
                .contains("Refactor production code only")
        );
        assert!(case.reviews[0].contains("new features"));
        let proof = &case.audit["refactor"];
        let pair = &proof["gates"]["examples"];
        assert_eq!(pair["base"]["outcome"], "passed");
        assert_eq!(pair["final"]["outcome"], "passed");
        assert_eq!(pair["final"]["revision"], ready.tested.as_str());
        assert_ne!(proof["base"], pair["base"]["revision"]);
        assert_eq!(
            pair["base"]["revision"],
            git::text(&ready.worktree, &["rev-parse", "HEAD^"])?.trim()
        );
        assert_eq!(
            proof["base"],
            git::text(&ready.worktree, &["rev-parse", "HEAD^^"])?.trim()
        );
        assert_eq!(ready.review.findings.len(), 0);
        let gates: u32 = case.store.connection.query_row(
            "SELECT count(*) FROM attempt_events WHERE name IN ('gate_finished','baseline_finished')",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(gates, 2);
        for side in ["base", "final"] {
            let path = case
                .root
                .path()
                .join(pair[side]["artifact"].as_str().unwrap());
            let original = fs::read(&path)?;
            fs::write(&path, "{}")?;
            assert!(
                case.store
                    .approve(ready.run, ready.tested.clone(), "operator")
                    .is_err()
            );
            fs::write(path, original)?;
        }
        let receipt = ready.handoff.with_file_name("refactor.json");
        let bytes = fs::read(&receipt)?;
        assert_eq!(&serde_json::from_slice::<Value>(&bytes)?, proof);
        fs::write(&receipt, "{}")?;
        assert!(matches!(
            case.store
                .approve(ready.run, ready.tested.clone(), "operator"),
            Err(ApprovalError::Evidence)
        ));
        fs::write(receipt, bytes)?;
        case.store.approve(ready.run, ready.tested, "operator")?;
    }
    Ok(())
}

#[test]
fn characterization_catches_the_zero_case_and_must_pass_on_base() -> Result<()> {
    let case = scenario(document(), &[DESCRIBE, BAD])?;
    assert!(matches!(case.result, Err(WorkflowError::GateHeld(_))));
    let pair = &case.audit["refactor"]["gates"]["examples"];
    assert_eq!(pair["base"]["outcome"], "passed");
    assert_eq!(pair["final"]["outcome"], "failed");
    assert_eq!(case.reviews, Vec::<String>::new());
    let case = scenario(document(), &["run echo false > tests/zero.sh"])?;
    assert!(matches!(case.result, Err(WorkflowError::GateHeld(_))));
    Ok(())
}

#[test]
fn refuses_edits_to_existing_or_added_tests() -> Result<()> {
    for scripts in [
        &[EDIT][..],
        &[DESCRIBE, EDIT],
        &[DESCRIBE, "run echo true > tests/zero.sh"],
    ] {
        let case = scenario(document(), scripts)?;
        assert!(matches!(case.result, Err(WorkflowError::GateHeld(_))));
        assert_eq!(case.reviews, Vec::<String>::new());
    }
    Ok(())
}

#[test]
fn passing_signature_change_needs_explicit_acceptance() -> Result<()> {
    let mut policy = document();
    policy["refactor"]["tests_first"] = json!(false);
    let case = scenario(policy, &[SIGNATURE])?;
    let ready = case.result?;
    let row = ready.review.structured().next().unwrap();
    assert!(row.details.summary.contains("value"));
    assert!(case.reviews[0].contains(&row.details.summary));
    let decision = DecisionInput {
        finding: &row.id,
        revision: &ready.tested,
        operator: "operator",
        reason: "Reviewed the client migration",
        disposition: Decision::Reject,
        confirmation: Some(&row.details.summary),
    };
    assert!(matches!(
        case.store.decide_finding(ready.run, &decision),
        Err(ApprovalError::InterfaceDecision)
    ));
    assert!(matches!(
        case.store
            .approve(ready.run, ready.tested.clone(), "operator"),
        Err(ApprovalError::Unresolved(1))
    ));
    case.store.decide_finding(
        ready.run,
        &DecisionInput {
            disposition: Decision::Accept,
            ..decision
        },
    )?;
    case.store.approve(ready.run, ready.tested, "operator")?;
    Ok(())
}

#[test]
fn cargo_reports_disappearing_and_newly_ignored_names() -> Result<()> {
    for (name, status) in [("replacement", "ok"), ("original", "ignored")] {
        let mut policy = document();
        policy["refactor"]["tests_first"] = json!(false);
        policy["gates"][0]["operation"] =
            json!({"kind":"native","program":"cargo","args":["test",name,status]});
        let case = scenario(policy, &[GOOD])?;
        let ready = case.result?;
        assert!(
            ready
                .review
                .structured()
                .any(|row| row.details.summary.contains("original"))
        );
        assert!(case.reviews[0].contains("original"));
    }
    Ok(())
}

#[test]
fn interface_command_reports_removed_lines() -> Result<()> {
    let mut policy = document();
    policy["refactor"]["interface_gates"] = json!(["exports"]);
    policy["gates"].as_array_mut().unwrap().push(
        json!({"name":"exports","operation":{"kind":"native","program":"cat","args":["answer"]}}),
    );
    let case = scenario(policy, &[DESCRIBE, GOOD])?;
    let ready = case.result?;
    assert!(
        ready
            .review
            .structured()
            .any(|r| r.details.summary.contains("exports"))
    );
    Ok(())
}

#[test]
fn ordinary_policy_keeps_its_prompts_review_and_audit() -> Result<()> {
    let mut policy = document();
    for key in ["workflow", "refactor"] {
        policy.as_object_mut().unwrap().remove(key);
    }
    let case = scenario(policy, &[SIGNATURE])?;
    let ready = case.result?;
    assert!(!case.prompts[0].contains("preserve behaviour"));
    assert!(!case.reviews[0].contains("new features"));
    assert!(
        case.reviews[0]
            .contains("Does the code solve the general case or only the known examples?")
    );
    assert!(case.audit.get("refactor").is_none());
    assert_eq!(ready.review.findings.len(), 0);
    case.store.approve(ready.run, ready.tested, "operator")?;
    Ok(())
}

#[test]
fn check_detector_protects_files_outside_the_explicit_test_paths() -> Result<()> {
    let mut policy = document();
    policy["write_paths"] = json!(["tests", "answer", "Makefile"]);
    policy["refactor"]["tests_first"] = json!(false);
    policy["refactor"]["test_paths"] = json!(["other"]);
    for script in [EDIT, "run echo changed > Makefile"] {
        let case = scenario(policy.clone(), &[script])?;
        assert!(matches!(case.result, Err(WorkflowError::GateHeld(_))));
        assert_eq!(case.reviews, Vec::<String>::new());
    }
    Ok(())
}

#[test]
fn refactoring_cannot_correct_a_characterization_test() -> Result<()> {
    let case = scenario(
        document(),
        &[
            "run echo '#[test] fn answer() { assert!(value() == 42); }' >tests/new.rs",
            "run echo '#[test] fn answer() { assert_eq!(value(), 42); }' >tests/new.rs",
        ],
    )?;
    assert!(
        matches!(case.result, Err(WorkflowError::GateHeld(reason)) if reason.contains("Existing tests"))
    );
    assert_eq!(case.reviews, Vec::<String>::new());
    Ok(())
}

#[test]
fn refactor_gate_repair_keeps_tests_locked() -> Result<()> {
    // The built-in workflow allows no repairs. Give a separate lint gate one retry.
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("workflow.json");
    let mut workflow: Value =
        serde_json::from_str(include_str!("../../workflows/refactor.v1.json"))?;
    workflow["id"] = json!("simplify.v1");
    workflow["limits"]["gate_attempts"] = json!(1);
    let bytes = serde_json::to_vec(&workflow)?;
    fs::write(&file, &bytes)?;
    let import =
        serde_json::from_value(json!({"path":file,"version":"1","sha256":digest(&bytes)}))?;
    let mut policy = document();
    policy["workflow"] = json!("simplify.v1");
    policy["remediation"] = json!({"gate_attempts":1});
    policy["gates"].as_array_mut().unwrap().push(json!({
        "name":"lint",
        "operation":{"kind":"native","program":"grep","args":["fixed","answer"]}
    }));
    let case = with_workflows(
        policy,
        &[DESCRIBE, GOOD, "run echo '# fixed' >>answer"],
        &[import],
    )?;
    case.result?;
    let repair = &case.prompts[2];
    assert!(repair.contains("Failed mandatory gate"));
    assert!(repair.contains(prompts::LOCKED_TESTS));
    assert!(repair.contains("leave the code unchanged"));
    assert!(!repair.contains("You may correct a test"));
    Ok(())
}
