use super::super::{
    Inputs, Policy, ReviewReady, Store, WorkflowError,
    scripted::{Script, exercise, initialize},
};
use crate::{git, run::TaskRef};
use anyhow::Result;
use serde_json::{Value, json};
use std::{fs, path::Path};

fn policy() -> Value {
    let gates: Vec<_> = ["answer", "user", "other"]
        .into_iter()
        .map(|name| {
            json!({"name":name,"inputs":[name],
            "operation":{"kind":"native","program":"sh","args":["-ec","true"]}})
        })
        .collect();
    json!({"version":1,"attempts":1,"timeout_seconds":120,"write_paths":["answer"],
        "parallel":{"max":3},"gates":gates,"selection":"affected",
        "graph":{"program":"/bin/sh","args":["-ec",
            r#"cat >/dev/null; echo '{"complete":true,"entries":[{"file":"answer","users":["user"]}]}'"#]}})
}

struct Fixture {
    root: tempfile::TempDir,
    store: Store,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        initialize(&source)?;
        for file in ["user", "other"] {
            fs::write(source.join(file), "module")?;
        }
        git::output(&source, &["add", "user", "other"])?;
        git::output(&source, &["commit", "-qm", "modules"])?;
        let store = Store::open_for_write(&root.path().join("state.sqlite3"))?;
        Ok(Self { root, store })
    }

    fn run(
        &self,
        issue: u32,
        doc: &Value,
        full: bool,
    ) -> Result<Result<ReviewReady, WorkflowError>> {
        self.run_scripts(issue, doc, full, &["run echo 42 >answer"])
    }

    fn run_scripts(
        &self,
        issue: u32,
        doc: &Value,
        full: bool,
        scripts: &[&str],
    ) -> Result<Result<ReviewReady, WorkflowError>> {
        let state = self.root.path();
        let source = state.join("source");
        let base = git::text(&source, &["rev-parse", "HEAD"])?
            .trim()
            .to_owned()
            .try_into()?;
        let run = self
            .store
            .register(TaskRef::new("fixture".into(), issue.try_into()?)?)?
            .id;
        let mut policy = Policy::decode(&serde_json::to_vec(doc)?)?;
        if full {
            policy.force_full();
        }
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
        let result = exercise(&self.store, &input, &mut provider, &mut reviewer)?;
        if !policy.document.selecting() {
            for prompt in provider
                .prompts
                .borrow()
                .iter()
                .chain(reviewer.prompts.borrow().iter())
            {
                assert!(!prompt.contains("\"skipped\":"));
                assert!(!prompt.contains("reused_from"));
                assert!(!prompt.contains("morse"));
                assert!(!prompt.contains("chaos"));
            }
        }
        Ok(result)
    }

    fn receipt(&self, run: u32, file: &str) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.root
                .path()
                .join(format!("artifacts/run-{run}/{file}.json")),
        )?)?)
    }
}

#[test]
fn changed_module_and_direct_user_run_in_parallel() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut doc = policy();
    doc["gates"][2]["operation"]["args"][1] = json!("exit 1");
    let ready = fixture.run(1, &doc, false)??;
    let handoff: Value = serde_json::from_slice(&fs::read(ready.handoff)?)?;
    assert_eq!(handoff["evidence"][0]["outcome"], "passed");
    assert_eq!(handoff["evidence"][1]["outcome"], "passed");
    assert_eq!(handoff["evidence"][2]["outcome"], "skipped");
    let receipt = fixture.receipt(1, "gate-2")?;
    assert_eq!(receipt["skipped"]["files"], json!(["answer", "user"]));
    assert!(receipt["skipped"]["reason"].is_string());
    let mut receipts = Vec::new();
    for index in 0..3 {
        receipts.push(serde_json::from_value(
            fixture.receipt(1, &format!("gate-{index}"))?,
        )?);
    }
    let draft = serde_json::from_value(handoff)?;
    let passed = crate::approval::verified_gates(&draft, &receipts)?;
    assert!(passed.contains("answer"));
    assert!(!passed.contains("other"));
    let approval = fixture.store.approve(ready.run, ready.tested, "operator")?;
    assert_eq!(approval.skipped_gates, ["other"]);
    let audit = fixture.store.audit(ready.run)?;
    assert_eq!(audit.gate_decisions[2].outcome, "skipped");
    Ok(())
}

#[test]
fn failed_missing_or_incomplete_graph_and_unclaimed_files_run_everything() -> Result<()> {
    for mode in [
        "exit 2",
        "echo invalid",
        "cat >/dev/null; head -c 1048577 /dev/zero",
        r#"echo '{"complete":true,"entries":[{"file":"answer","users":[]}],"extra":1}'"#,
        r#"echo '{"complete":false,"entries":[{"file":"answer","users":[]}]}'"#,
        r#"echo '{"complete":true,"entries":[]}'"#,
        "missing",
        "unclaimed",
        "map",
        "always",
    ] {
        let mut doc = policy();
        match mode {
            "missing" => doc["graph"] = Value::Null,
            "unclaimed" => doc["gates"][0]["inputs"] = json!(["elsewhere"]),
            "map" => doc["gate_dependencies"] = json!({"other":["answer"]}),
            "always" => {
                doc["gates"][2].as_object_mut().unwrap().remove("inputs");
            }
            _ => doc["graph"]["args"][1] = json!(mode),
        }
        let fixture = Fixture::new()?;
        fixture.run(1, &doc, false)??;
        assert_eq!(fixture.receipt(1, "gate-2")?["outcome"], "passed");
    }
    Ok(())
}

#[test]
fn existing_failure_stops_before_repair() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut doc = policy();
    doc["remediation"] = json!({"gate_attempts":1});
    doc["gates"][0]["operation"]["args"][1] = json!("exit 1");
    assert!(
        matches!(fixture.run(1,&doc,false)?,Err(WorkflowError::GateHeld(s)) if s.contains("existing failure") && s.contains("pass/fail"))
    );
    let base = fixture.receipt(1, "round-1/base-0")?;
    assert_eq!(base["outcome"], "failed");
    assert_ne!(
        base["revision"],
        fixture.receipt(1, "round-1/gate-0")?["revision"]
    );
    Ok(())
}

#[test]
fn alternating_test_holds_both_receipts_and_only_previews_the_issue() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut doc = policy();
    doc["repeat_failed"] = json!(true);
    let count = fixture.root.path().join("count");
    doc["gates"][0]["operation"]["args"] = json!([
        "-ec",
        r#"echo run >> "$1"; test $(( $(wc -l < "$1") % 2 )) = 0"#,
        "fixture",
        count
    ]);
    assert!(
        matches!(fixture.run(1,&doc,false)?,Err(WorkflowError::GateHeld(s)) if s.contains("unreliable"))
    );
    assert_eq!(fs::read_to_string(count)?, "run\nrun\n");
    assert_eq!(fixture.receipt(1, "gate-0")?["outcome"], "failed");
    assert_eq!(fixture.receipt(1, "repeat-0")?["outcome"], "passed");
    let run = crate::run::RunId::new(1)?;
    fixture
        .store
        .set_status(run, crate::run::RunStatus::GateHeld)?;
    assert_eq!(fixture.store.queue_decisions()?[0].reason, "gate_failure");
    assert!(
        fixture
            .store
            .propose_unreliable(crate::run::RunId::new(1)?, false)?
            .contains("answer")
    );
    Ok(())
}

#[test]
fn reuse_requires_matching_tool_output_and_full_always_executes() -> Result<()> {
    let fixture = Fixture::new()?;
    let version = fixture.root.path().join("version");
    let mut doc = policy();
    doc["gates"][0]["reuse"] = json!([{"program":"/bin/cat","args":[version]}]);
    for run in 1..=5 {
        fs::write(&version, if run < 3 { "first" } else { "second" })?;
        if run == 5 {
            doc["selection"] = json!("full");
        }
        fixture.run(run, &doc, run == 4)??;
        let receipt = fixture.receipt(run, "gate-0")?;
        assert_eq!(receipt.get("reused_from").is_some(), run == 2);
        if run >= 4 {
            assert_eq!(fixture.receipt(run, "gate-2")?["outcome"], "passed");
        }
    }
    Ok(())
}

#[test]
fn provider_cannot_change_a_check_definition() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut doc = policy();
    doc["gates"][2]["operation"]["args"] = json!(["-ec", "true", "--config", "answer"]);
    assert!(
        matches!(fixture.run(1,&doc,false)?,Err(WorkflowError::GateHeld(s)) if s.contains("protected"))
    );
    Ok(())
}

#[test]
fn old_policy_keeps_its_gate_arguments_receipt_and_audit() -> Result<()> {
    let fixture = Fixture::new()?;
    let doc = json!({"version":1,"attempts":1,"timeout_seconds":120,"write_paths":["answer"],
        "gates":[{"name":"check","operation":{"kind":"native","program":"sh","args":["-ec","true"]}}]});
    fixture.run(1, &doc, false)??;
    let receipt = fixture.receipt(1, "gate-0")?;
    assert_eq!(receipt["command"], json!(["sh", "-ec", "true"]));
    for key in ["skipped", "reused_from", "morse", "extension"] {
        assert!(receipt.get(key).is_none());
    }
    let audit = serde_json::to_value(fixture.store.audit(crate::run::RunId::new(1)?)?)?;
    let plan: Value = serde_json::from_slice(&fs::read(
        fixture.root.path().join("artifacts/run-1/plan.json"),
    )?)?;
    assert!(plan.get("selection").is_none());
    assert!(audit.get("gate_decisions").is_none());
    assert!(audit.get("morse").is_none());
    assert!(plan.get("chaos").is_none());
    Ok(())
}

#[test]
fn configured_inputs_are_literal_and_build_changes_are_global() -> Result<()> {
    for file in [
        "Cargo.lock",
        "crate/build.rs",
        "rust-toolchain.toml",
        "tsconfig.json",
        "tests/pytest.ini",
        "ui/vitest.config.ts",
        "Makefile",
    ] {
        assert!(super::global(Path::new(file)), "{file}");
    }
    assert!(!super::global(Path::new("src/clock.rs")));
    for path in ["../module", "./file", "/src", "src/*", ""] {
        let mut doc = policy();
        doc["gates"][0]["inputs"] = json!([path]);
        assert!(Policy::decode(&serde_json::to_vec(&doc)?).is_err());
    }
    Ok(())
}

#[test]
fn matching_test_names_hold_even_when_output_differs() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut doc = policy();
    doc["remediation"] = json!({"gate_attempts":1});
    doc["gates"][0]["operation"]["args"][1] =
        json!("cat answer; echo 'test module::sample ... FAILED'; exit 1");
    assert!(
        matches!(fixture.run(1,&doc,false)?,Err(WorkflowError::GateHeld(s)) if s.contains("matching failed tests"))
    );
    Ok(())
}

#[test]
fn distinct_failures_allow_one_repair_and_reselect_the_new_revision() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut doc = policy();
    doc["remediation"] = json!({"gate_attempts":1});
    doc["gates"][0]["operation"]["args"][1] = json!(
        r#"if grep -qx 43 answer; then exit 0; fi
        echo "test case_$(cat answer) ... FAILED"; exit 1"#
    );
    fixture.run_scripts(
        1,
        &doc,
        false,
        &["run echo 42 >answer", "run echo 43 >answer"],
    )??;
    assert_eq!(fixture.receipt(1, "round-1/base-0")?["outcome"], "failed");
    assert_eq!(fixture.receipt(1, "round-2/gate-0")?["outcome"], "passed");
    assert_eq!(fixture.receipt(1, "round-2/gate-2")?["outcome"], "skipped");
    Ok(())
}

#[test]
fn chaos_paths_force_a_fresh_gate_or_hold() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut doc = policy();
    doc["chaos"] = json!([{"paths":["ans*"],"gate":"other"}]);
    fixture.run(1, &doc, false)??;
    assert_eq!(fixture.receipt(1, "gate-2")?["outcome"], "passed");
    doc["chaos"][0]["gate"] = json!("absent");
    assert!(
        matches!(fixture.run(2,&doc,false)?, Err(WorkflowError::GateHeld(name)) if name.contains("absent"))
    );
    doc["chaos"][0]["paths"] = json!(["storage/**"]);
    fixture.run(3, &doc, false)??;
    Ok(())
}
