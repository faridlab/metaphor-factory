use super::scripted::{Script, initialize};
use super::*;
use crate::{
    provider::{Capabilities, Event, Invocation},
    run::TaskRef,
};
use anyhow::Result;
use serde_json::{Value, json};

fn gate(name: &str, body: &str) -> Value {
    json!({"name":name,"reuse_on_resume":true,
        "operation":{"kind":"native","program":"sh","args":["-ec",body,"test","MARKERS"]}})
}

fn document(gates: &[Value]) -> Value {
    json!({"version":1,"attempts":1,"timeout_seconds":120,"write_paths":["answer"],
        "parallel":{"max":3},"gates":gates})
}

struct Reviewer<'a> {
    state: &'a Path,
    prompts: std::cell::RefCell<Vec<String>>,
    barrier: bool,
    settling: bool,
}

impl Adapter for Reviewer<'_> {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        Script {
            scripts: &[],
            prompts: std::cell::RefCell::default(),
        }
        .probe()
    }

    fn review_decoder(&self) -> Option<Box<dyn Adapter + Send>> {
        Some(Box::new(Script {
            scripts: &[],
            prompts: std::cell::RefCell::default(),
        }))
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        let mut prompts = self.prompts.borrow_mut();
        prompts.push(request.prompt.to_owned());
        let number = prompts.len();
        let mut findings = Vec::new();
        let finding = |summary: &str| {
            json!({"category":"boundary","file":"answer","line":1,
            "severity":if number == 1 || self.settling {"minor"} else {"major"},"summary":summary,
            "failure_scenario":"Wrong result","suggested_fix":"Check the boundary"})
        };
        if request.prompt.contains("Review focus") {
            let mut shared = finding("Missing zero");
            if self.settling && number == 2 {
                shared["failure_scenario"] = json!("Password exposed");
            }
            findings.push(shared);
            if number == 1 {
                findings.push(finding("Missing negative"));
            }
        }
        let mut report = json!({"summary":format!("report {number}"),"findings":findings});
        if self.settling && number == 3 {
            let id = request
                .prompt
                .split_once(r#""id":""#)
                .unwrap()
                .1
                .split('"')
                .next()
                .unwrap();
            report["verdicts"] = json!([{"id":id,"verdict":"defect","sensitive":false,"reason":"uncertain","evidence":[]}]);
        }
        let reply = json!({"event":"completed","output":report.to_string()});
        let mut command = std::process::Command::new("sh");
        command.current_dir(self.state).args([
            "-ec",
            r#"
            cat >/dev/null
            touch "review-$1"
            if test "$2" = true; then
                until test -f review-1 && test -f review-2; do sleep 0.02; done
            elif test "$1" = 2; then
                test -f finished-1
            fi
            touch "finished-$1"
            printf '%s\n' '{"event":"started","session":"fixture"}' "$3"
        "#,
            "fixture",
            &number.to_string(),
            &self.barrier.to_string(),
            &reply.to_string(),
        ]);
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

struct Case {
    root: tempfile::TempDir,
    result: Result<ReviewReady, WorkflowError>,
    audit: Value,
    prompts: Vec<String>,
}

fn scenario(mut policy: Value, resume: bool, limits: Value) -> Result<Case> {
    let root = tempfile::tempdir()?;
    let state = root.path();
    let source = state.join("source");
    let base = initialize(&source)?;
    let barrier = policy["parallel"]["reviewers"].is_array() && limits == json!({});
    let store = Store::open_for_write(&state.join("state.sqlite3"))?
        .with_limits(serde_json::from_value(limits)?);
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    for gate in policy["gates"].as_array_mut().unwrap() {
        gate["operation"]["args"][3] = json!(state);
    }
    let mut reviewer = Reviewer {
        state,
        prompts: std::cell::RefCell::default(),
        barrier,
        settling: policy["remediation"]["settle_calls"] == 1,
    };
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
        scripts: &["run echo 42 >answer"],
        prompts: std::cell::RefCell::default(),
    };
    let claim = crate::dit::Claim {
        actor: "fixture".into(),
        issue_id: "fixture".into(),
    };
    store.bind_issue(run, &claim.issue_id)?;
    resume::start(&store, &input, &claim, false, None)?;
    let _control = safety::for_store(&store)?;
    let _run = safety::for_run(run);
    let cancel = AtomicBool::new(false);
    let _lease = store.lock_workflow(run)?;
    let _watch = crate::supervisor::watch_run(&store, run, &cancel)?;
    let mut execute = |progress, archive| -> Result<_, WorkflowError> {
        stages(
            &store,
            &input,
            StageStart {
                writer: RepositoryWriter::acquire(&source)?,
                progress,
                archive,
                substitute: false,
            },
            &mut provider,
            &mut reviewer,
            &cancel,
            &|| {
                if state.join("stop").exists() && !state.join("resume").exists() {
                    cancel.store(true, Ordering::Relaxed);
                }
                if state.join("request").exists() {
                    store
                        .request_cancel(run, "fixture")
                        .expect("active run accepts cancellation");
                }
                if state.join("lost").exists() {
                    return Err(DitError::StaleClaim);
                }
                Ok(())
            },
        )
    };
    let mut result = execute(None, false);
    if resume {
        assert!(matches!(result, Err(WorkflowError::Cancelled)));
        store
            .connection
            .execute("UPDATE run_checkpoints SET runner=NULL", [])?;
        store.set_status(run, RunStatus::Interrupted)?;
        let restart = resume::check(&store, &input, RunStatus::Interrupted, true)?;
        store.clean_stopped(run, None)?;
        fs::write(state.join("resume"), "")?;
        cancel.store(false, Ordering::Relaxed);
        result = execute(restart.progress, restart.archive);
    }
    assert_eq!(provider.prompts.borrow().len(), 1);
    let audit = serde_json::to_value(store.audit(run)?)?;
    let prompts = reviewer.prompts.into_inner();
    Ok(Case {
        root,
        result,
        audit,
        prompts,
    })
}

#[test]
fn independent_gates_meet_in_distinct_clean_trees_and_publish_in_order() -> Result<()> {
    for order in [["a", "b", "c"], ["c", "b", "a"]] {
        let mut gates = Vec::new();
        for name in ["a", "b", "c"] {
            let previous = order
                .iter()
                .take_while(|&&n| n != name)
                .last()
                .unwrap_or(&name);
            gates.push(gate(
                name,
                &format!(
                    r#"
                grep -qx 42 answer
                pwd > "$1/{name}"
                until test -s "$1/a" && test -s "$1/b" && test -s "$1/c"; do sleep 0.02; done
                if test {previous} != {name}; then
                    until test -f "$1/{previous}.done"; do sleep 0.02; done
                fi
                touch "$1/{name}.done"
            "#
                ),
            ));
        }
        let case = scenario(document(&gates), false, json!({}))?;
        let ready = case.result?;
        let mut paths = BTreeSet::new();
        for name in ["a", "b", "c"] {
            let path = fs::read_to_string(case.root.path().join(name))?;
            assert!(!Path::new(path.trim()).exists());
            paths.insert(path);
        }
        assert_eq!(paths.len(), 3);
        let handoff: Value = serde_json::from_slice(&fs::read(ready.handoff)?)?;
        let gates: Vec<_> = handoff["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["gate"].as_str().unwrap())
            .collect();
        assert_eq!(gates, ["a", "b", "c"]);
    }
    Ok(())
}

#[test]
fn shared_port_excludes_even_when_both_checks_are_ready() -> Result<()> {
    let mut policy = document(&[
        gate(
            "first",
            r#"mkdir "$1/lock"; touch "$1/ready"; until test -f "$1/go"; do sleep 0.02; done; rmdir "$1/lock"; touch "$1/done""#,
        ),
        gate(
            "other",
            r#"until test -f "$1/ready"; do sleep 0.02; done; touch "$1/go""#,
        ),
        gate("second", r#"test -f "$1/done"; mkdir "$1/lock""#),
    ]);
    for index in [0, 2] {
        policy["gates"][index]["resources"] = json!(["port:8080"]);
    }
    scenario(policy, false, json!({}))?.result?;
    Ok(())
}

#[test]
fn failure_and_owner_stops_reap_siblings_and_record_cancellation() -> Result<()> {
    for finish in [
        "exit 7",
        r#"touch "$1/request"; exec sleep 60"#,
        r#"touch "$1/lost"; exec sleep 60"#,
    ] {
        let policy = document(&[
            gate("left", r#"echo $$ > "$1/left"; exec sleep 60"#),
            gate(
                "cause",
                &format!(
                    r#"until test -s "$1/left" && test -s "$1/right"; do sleep 0.02; done; {finish}"#
                ),
            ),
            gate("right", r#"echo $$ > "$1/right"; exec sleep 60"#),
        ]);
        let case = scenario(policy, false, json!({}))?;
        assert_eq!(case.prompts.len(), 0);
        let Err(error) = case.result else {
            anyhow::bail!("expected gate interruption")
        };
        if finish == "exit 7" {
            assert!(matches!(error,WorkflowError::GateHeld(name) if name=="cause"));
        } else if finish.contains("request") {
            assert!(matches!(error, WorkflowError::Cancelled));
        } else {
            assert!(matches!(error, WorkflowError::Dit(DitError::StaleClaim)));
        }
        for (index, name) in [(0, "left"), (2, "right")] {
            let pid = fs::read_to_string(case.root.path().join(name))?
                .trim()
                .parse()?;
            assert_eq!(
                nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), None),
                Err(nix::errno::Errno::ESRCH)
            );
            let receipt: Value = serde_json::from_slice(&fs::read(
                case.root
                    .path()
                    .join(format!("artifacts/run-1/gate-{index}.json")),
            )?)?;
            assert_eq!(receipt["failure_reason"], "cancelled");
            assert_eq!(receipt["outcome"], "unavailable");
        }
    }
    Ok(())
}

#[test]
fn resume_keeps_completed_batch_and_reruns_cancelled_checks() -> Result<()> {
    let mut policy = document(&[
        gate("saved", r#"mkdir "$1/once""#),
        gate("also-saved", r#"mkdir "$1/other""#),
        gate(
            "cancel",
            r#"if ! test -f "$1/resume"; then until test -s "$1/count"; do sleep 0.02; done; touch "$1/stop"; exec sleep 60; fi"#,
        ),
        gate(
            "retry",
            r#"echo run >> "$1/count"; if ! test -f "$1/resume"; then exec sleep 60; fi"#,
        ),
    ]);
    policy["parallel"]["max"] = json!(2);
    let case = scenario(policy, true, json!({}))?;
    case.result?;
    assert_eq!(
        fs::read_to_string(case.root.path().join("count"))?,
        "run\nrun\n"
    );
    Ok(())
}

#[test]
fn independent_reviews_keep_each_source_and_the_strongest_severity() -> Result<()> {
    let mut policy = document(&[gate("check", "true")]);
    policy["parallel"]["reviewers"] = json!(["logic", "edges"]);
    let case = scenario(policy.clone(), false, json!({}))?;
    let review = serde_json::to_value(case.result?.review)?;
    assert_eq!(
        review["findings"][0]["reviewers"],
        json!(["logic", "edges"])
    );
    assert_eq!(review["findings"][0]["severity"], "major");
    assert_eq!(review["findings"][1]["reviewers"], json!(["logic"]));
    assert_eq!(review["findings"].as_array().unwrap().len(), 2);
    assert_eq!(
        case.audit["review"]["unique_findings"],
        json!({"logic":1,"edges":0})
    );
    assert_eq!(case.prompts.len(), 2);
    let serial = scenario(policy.clone(), false, json!({"run":{"sessions":1}}))?;
    assert_eq!(serde_json::to_value(serial.result?.review)?, review);
    let held = scenario(policy, false, json!({"run":{"attempts":2}}))?;
    assert!(matches!(
        held.result,
        Err(WorkflowError::Store(StoreError::Limit(_)))
    ));
    assert!(!held.root.path().join("review-2").exists());
    Ok(())
}

#[test]
fn absent_and_single_preserve_the_original_review_and_audit() -> Result<()> {
    let mut previous = None;
    for max in [None, Some(1)] {
        let mut policy = document(&[
            gate("first", r#"touch "$1/first""#),
            gate("second", r#"test -f "$1/first""#),
        ]);
        if let Some(n) = max {
            policy["parallel"]["max"] = json!(n);
        } else {
            policy.as_object_mut().unwrap().remove("parallel");
        }
        let case = scenario(policy, false, json!({}))?;
        let ready = case.result?;
        assert_eq!(case.prompts.len(), 1);
        let handoff: Value = serde_json::from_slice(&fs::read(ready.handoff)?)?;
        let prompt = case.prompts[0]
            .replace(handoff["base"].as_str().unwrap(), "BASE")
            .replace(ready.tested.as_str(), "TESTED");
        let events: Vec<_> = case.audit["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| json!([a["role"], a["status"], a["event_count"]]))
            .collect();
        let current = (prompt, events);
        if let Some(first) = previous {
            assert_eq!(current, first);
        }
        previous = Some(current);
        assert!(!case.prompts[0].contains("Review focus"));
        assert!(case.audit["review"].get("unique_findings").is_none());
        assert_eq!(case.audit["attempts"].as_array().unwrap().len(), 2);
    }
    Ok(())
}

#[test]
fn bounded_parallelism_and_implicit_cargo_permits() -> Result<()> {
    let mut policy = document(&[gate("build", "true"), gate("test", "true")]);
    for gate in policy["gates"].as_array_mut().unwrap() {
        gate["operation"] = json!({"kind":"native","program":"cargo","args":["test"]});
    }
    let decoded = Policy::decode(&serde_json::to_vec(&policy)?)?;
    for gate in &decoded.document.gates {
        assert_eq!(gate.resources(), ["rust-build"]);
    }
    for invalid in [
        json!({"max":0}),
        json!({"max":5}),
        json!({"max":2,"reviewers":["same","same"]}),
    ] {
        policy["parallel"] = invalid;
        assert!(Policy::decode(&serde_json::to_vec(&policy)?).is_err());
    }
    Ok(())
}

#[test]
fn concurrent_review_admission_includes_other_reservations() -> Result<()> {
    for cap in [json!({"tokens":19}), json!({"cost_usd":0.75})] {
        let mut policy = document(&[gate("check", "true")]);
        policy["parallel"] = json!({"max":2,"reviewers":["edges","logic"],
            "reservation":{"tokens":10,"cost_usd":0.5}});
        let case = scenario(policy, false, json!({"run":cap}))?;
        assert!(matches!(
            case.result,
            Err(WorkflowError::Store(StoreError::Limit(_)))
        ));
        assert!(!case.root.path().join("review-2").exists());
        assert!(
            case.audit["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["status"] != "running")
        );
    }
    Ok(())
}

#[test]
fn settling_keeps_review_sources_and_respects_a_sensitive_variant() -> Result<()> {
    let mut policy = document(&[gate("check", "true")]);
    policy["parallel"]["reviewers"] = json!(["logic", "edges"]);
    policy["remediation"] = json!({"settle_calls":1});
    let case = scenario(policy, false, json!({}))?;
    case.result?;
    assert_eq!(case.prompts.len(), 3);
    assert!(case.prompts[2].contains("Missing negative"));
    assert!(!case.prompts[2].contains("Missing zero"));
    assert_eq!(
        case.audit["review"]["unique_findings"],
        json!({"logic":1,"edges":0})
    );
    assert_eq!(
        case.audit["finding_outcomes"]["sensitive"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    Ok(())
}
