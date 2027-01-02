use super::{Fixture, Path, Value, fs, install, json, sha256_hex};
use anyhow::{Result, ensure};
use metaphor_factory::{agent::Import, registry::Registry, workflow::Policy};

fn policy(mode: &str) -> Value {
    json!({
        "version":1,"write_paths":["src"],"timeout_seconds":120,"attempts":1,
        "review":{"mode":mode},
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]
    })
}

fn resolve(doc: &Value, imports: &[Import]) -> Result<Policy> {
    let mut policy = Policy::decode(&serde_json::to_vec(doc)?)?;
    policy.resolve_with_agents(&Registry::default(), imports)?;
    Ok(policy)
}

fn plan(policy: &Policy) -> Result<Value> {
    Ok(serde_json::to_value(policy.plan())?)
}

fn local_agent(reads: bool, context: &str) -> Result<Value> {
    let mut agent: Value =
        serde_json::from_str(include_str!("../../agents/quality/code-reviewer.json"))?;
    agent["id"] = json!("local-reviewer");
    agent["group"] = json!("imported");
    agent["tool_permissions"]["review"] = json!(if reads { "filtered_read" } else { "disabled" });
    agent["context"] = json!(context);
    Ok(agent)
}

fn pin(path: &Path, bytes: &[u8], version: &str) -> Result<Value> {
    fs::write(path, bytes)?;
    Ok(json!({"path":path,"version":version,"sha256":sha256_hex(bytes)?}))
}

fn assert_modes(plan: &Value, expected: &[(&str, &str, &str)]) {
    let reviewers = plan["review_access"]["reviewers"]
        .as_array()
        .expect("reviewers in plan");
    assert_eq!(reviewers.len(), expected.len(), "{plan}");
    for (row, &(name, provider, access)) in reviewers.iter().zip(expected) {
        assert_eq!(row["reviewer"], name);
        assert_eq!(row["provider"], provider);
        assert_eq!(row["access"], access);
        assert!(
            row["detail"]
                .as_str()
                .is_some_and(|detail| detail.ends_with('.'))
        );
    }
}

fn warning(plan: &Value) -> &str {
    let warnings = plan["review_access"]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    for setting in [
        "review.mode",
        "has tool_permissions.review \"disabled\"",
        "patch_only",
    ] {
        assert!(warning.contains(setting), "{warning}");
    }
    warning
}

#[test]
fn plan_lists_the_effective_access_of_the_team_and_settling_reviewers() -> Result<()> {
    let mut doc = policy("context");
    doc["parallel"] = json!({"max":2,"reviewers":["correctness","edge-cases"]});
    doc["remediation"] = json!({"settle_calls":1});
    for (binding, access) in [(None, "reads_files"), (Some("code-reviewer"), "patch_only")] {
        if let Some(agent) = binding {
            doc["agents"] = json!({"review":agent});
        }
        let plan = plan(&resolve(&doc, &[])?)?;
        assert_modes(
            &plan,
            &[
                ("correctness", "claude", access),
                ("edge-cases", "claude", access),
                ("settling call", "claude", access),
            ],
        );
        if let Some(agent) = binding {
            let warning = warning(&plan);
            for part in [
                agent,
                "version 1",
                "new id",
                "filtered_read",
                "agents list of the operator configuration",
                "remove policy agents.review",
            ] {
                assert!(warning.contains(part), "{warning}");
            }
            for row in plan["review_access"]["reviewers"].as_array().unwrap() {
                assert_eq!(row["agent"], json!({"id":agent,"version":"1"}));
            }
        } else {
            assert_eq!(plan["review_access"]["warnings"], json!([]));
        }
    }
    Ok(())
}

#[test]
fn agent_advice_matches_the_import_format_and_a_pinned_builtin_copy_works() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("reviewer.json");
    let mut doc = policy("context");
    doc["agents"] = json!({"review":"local-reviewer"});
    let mut copy = local_agent(true, "policy")?;
    // Follow the built-in advice using the group from the copied file.
    copy["group"] = json!("quality");
    let entry = pin(&path, &serde_json::to_vec(&copy)?, "1")?;
    let imported = plan(&resolve(&doc, &[serde_json::from_value(entry)?])?)?;
    assert_modes(&imported, &[("main reviewer", "claude", "reads_files")]);
    assert_eq!(imported["review_access"]["warnings"], json!([]));

    doc["review"]["mode"] = json!("patch_only");
    let entry = pin(&path, &serde_json::to_vec(&copy)?, "1")?;
    assert!(resolve(&doc, &[serde_json::from_value(entry)?]).is_err());
    doc["review"]["mode"] = json!("context");

    for context in ["policy", "patch_only"] {
        let entry = pin(
            &path,
            &serde_json::to_vec(&local_agent(false, context)?)?,
            "1",
        )?;
        let imported = plan(&resolve(&doc, &[serde_json::from_value(entry)?])?)?;
        assert_modes(&imported, &[("main reviewer", "claude", "patch_only")]);
        let advice = warning(&imported);
        assert_eq!(
            advice.contains("guidance from the base commit"),
            context == "policy"
        );
        assert_eq!(
            advice.contains("omits repository guidance"),
            context == "patch_only"
        );
        for part in ["local-reviewer", "version 1", "filtered_read", "pin"] {
            assert!(advice.contains(part), "{advice}");
        }
        assert_eq!(
            advice.contains("set context to \"policy\""),
            context == "patch_only"
        );
        assert!(!advice.contains("text import"), "{advice}");
    }

    let mut entry = pin(
        &root.path().join("reviewer.md"),
        b"Check changed code.",
        "2",
    )?;
    entry["id"] = json!("local-reviewer");
    entry["capability"] = json!("review");
    let imported = plan(&resolve(&doc, &[serde_json::from_value(entry)?])?)?;
    assert_modes(&imported, &[("main reviewer", "claude", "patch_only")]);
    let advice = warning(&imported);
    for part in [
        "local-reviewer",
        "version 2",
        "text import",
        "JSON file",
        "remove policy agents.review",
    ] {
        assert!(advice.contains(part), "{advice}");
    }
    Ok(())
}

fn workflow_preview(doc: &Value, definition: &Value, root: &Path) -> Result<Value> {
    let path = root.join("workflow.json");
    fs::write(&path, serde_json::to_vec(definition)?)?;
    let workflow = metaphor_factory::workflow::definition::File::candidate(&path)?;
    Ok(metaphor_factory::workflow::definition::preview_at(
        &serde_json::to_vec(doc)?,
        Some(&workflow),
        &[],
        &Registry::default(),
        &[],
        (None, false),
        (&root.join("source"), "HEAD"),
    )?)
}

#[test]
fn workflow_step_and_policy_assignments_must_both_be_removed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut doc = policy("context");
    doc["gates"][0]["name"] = json!("two");
    doc["agents"] = json!({"review":"code-reviewer"});
    let mut workflow: Value = serde_json::from_str(include_str!("../fixtures/quick.v1.json"))?;
    workflow["steps"][3]["agent"] = json!("code-reviewer");
    let preview = workflow_preview(&doc, &workflow, root.path())?;
    assert!(warning(&preview).contains(
        "remove policy agents.review and the agent of review step inspect in workflow quick.v1"
    ));

    doc.as_object_mut().unwrap().remove("agents");
    let preview = workflow_preview(&doc, &workflow, root.path())?;
    let step_warning = warning(&preview);
    assert!(step_warning.contains("remove the agent of review step inspect in workflow quick.v1"));
    assert!(!step_warning.contains("policy agents.review"));

    workflow["steps"][3]
        .as_object_mut()
        .unwrap()
        .remove("agent");
    let preview = workflow_preview(&doc, &workflow, root.path())?;
    assert_modes(&preview, &[("main reviewer", "claude", "reads_files")]);
    assert_eq!(preview["review_access"]["warnings"], json!([]));
    Ok(())
}

#[test]
fn routed_warning_names_the_selected_tier_and_does_not_offer_to_drop_it() -> Result<()> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    let mut doc = policy("context");
    doc["write_paths"] = json!(["tests"]);
    doc["gates"][0]["name"] = json!("two");
    let profile = json!({
        "agents":{"implement":"backend-engineer","review":"code-reviewer"},
        "providers":{"current":{
            "implement":{"provider":"codex","model":"writer","accepted_tool_version":"1"},
            "review":{"provider":"claude","model":"reader","accepted_tool_version":"1"}
        }}
    });
    doc["routing"] = json!({"task_size":"large","economy":profile,
        "balanced":profile,"quality":profile});
    let mut workflow: Value = serde_json::from_str(include_str!("../fixtures/quick.v1.json"))?;
    workflow["steps"][3]["agent"] = json!("code-reviewer");
    let preview = workflow_preview(&doc, &workflow, root)?;
    let routed = warning(&preview);
    assert!(routed.contains(
        "routing.quality.agents.review and the agent of review step inspect in workflow quick.v1"
    ));
    assert!(routed.contains("choose one that reads files"));
    assert!(!routed.contains("To drop"));
    assert!(!routed.contains("routing.economy"));

    workflow["steps"][3]
        .as_object_mut()
        .unwrap()
        .remove("agent");
    let preview = workflow_preview(&doc, &workflow, root)?;
    let routed = warning(&preview);
    assert!(routed.contains("routing.quality.agents.review"));
    assert!(!routed.contains("review step"));

    Ok(())
}

#[test]
fn patch_only_substitutes_are_listed_and_scopes_without_review_are_omitted() -> Result<()> {
    let mut doc = policy("patch_only");
    let selection = |id: &str| json!({"provider":id,"model":"example","accepted_tool_version":"1"});
    doc["providers"] = json!({"current":{"implement":selection("codex"),"review":selection("claude")},
        "fallback":{"review":[selection("second"),selection("third")]}});
    let registry: Registry = serde_json::from_value(json!([
        {"id":"codex","adapter":"codex","roles":["implement"]},
        {"id":"claude","adapter":"claude","roles":["review"]},
        {"id":"second","adapter":"claude","roles":["review"]},
        {"id":"third","adapter":"claude","roles":["review"]}
    ]))?;
    let mut fallback = Policy::decode(&serde_json::to_vec(&doc)?)?;
    fallback.resolve_providers(&registry)?;
    let preview = plan(&fallback)?;
    assert_modes(
        &preview,
        &[
            ("main reviewer", "claude", "patch_only"),
            ("substitute reviewer", "second", "patch_only"),
            ("substitute reviewer", "third", "patch_only"),
        ],
    );
    assert_eq!(preview["review_access"]["warnings"], json!([]));

    let mut doc = policy("context");
    doc["agents"] = json!({"review":"code-reviewer"});
    assert!(
        plan(&Policy::decode(&serde_json::to_vec(&doc)?)?)?
            .get("review_access")
            .is_none()
    );
    let report = Policy::decode(
        br#"{"version":1,"attempts":1,"timeout_seconds":120,"write_paths":[],
        "gates":[],"workflow":"architecture.v1",
        "architecture":{"documents":["notes.md"],"template":"template.md"}}"#,
    )?;
    assert!(report.is_report());
    assert!(plan(&report)?.get("review_access").is_none());
    Ok(())
}

#[test]
fn a_codex_reviewer_has_patch_access_without_a_warning() -> Result<()> {
    let mut doc = policy("patch_only");
    doc["providers"] = json!({"current":{
        "implement":{"provider":"writer","model":"example","accepted_tool_version":"1"},
        "review":{"provider":"reader","model":"example","accepted_tool_version":"1"}
    }});
    let registry: Registry = serde_json::from_value(json!([
        {"id":"writer","adapter":"claude","roles":["implement"]},
        {"id":"reader","adapter":"codex","roles":["review"]}
    ]))?;
    let mut policy = Policy::decode(&serde_json::to_vec(&doc)?)?;
    policy.resolve_providers(&registry)?;
    let preview = plan(&policy)?;
    assert_modes(&preview, &[("main reviewer", "reader", "patch_only")]);
    assert_eq!(preview["review_access"]["warnings"], json!([]));
    Ok(())
}

fn capture_reviewer(root: &Path) -> Result<()> {
    let script = super::CLAUDE
        .replace("stream-json", "stream-json --restricted confines the file tools to the working directories --permission-mode dontAsk --disable-slash-commands --no-chrome --print --verbose --output-format")
        .replace("cat >/dev/null", r#"while [ "$#" -gt 1 ] && [ "$1" != "--tools" ]; do
    shift
done
test "$#" -gt 1 || exit 2
case "$2" in
    Read,Grep,Glob)
        test ! -e .git && test -f tests/one.rs && test -f tests/two.php || exit 2
        printf 'reads_files\n' >> "${0%/*}/review-mode";;
    "")
        test -f .git || exit 2
        printf 'patch_only\n' >> "${0%/*}/review-mode";;
    *) exit 2;;
esac
cat >/dev/null"#);
    install(root, "claude", &script)
}

fn warnings(stderr: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["event"] == "review_access_warning")
        .map(|line| line["warning"].clone())
        .collect()
}

fn target_args(f: &Fixture) -> [&str; 12] {
    [
        "--workspace",
        "sample",
        "--project",
        ".",
        "--environment",
        "local",
        "--base",
        &f.base,
        "--task",
        "task.md",
        "--policy",
        "policy.json",
    ]
}

fn configure_cli(root: &Path, mode: Option<&str>, agent: Option<&str>) -> Result<()> {
    let mut doc: Value = serde_json::from_slice(&fs::read(root.join("policy.json"))?)?;
    if let Some(mode) = mode {
        doc["review"] = json!({"mode":mode});
    }
    if mode == Some("context") && agent.is_none() {
        doc["parallel"] = json!({"max":2,"reviewers":["logic","tests"]});
    }
    let mut config = json!({"version":1,"state_dir":"state",
        "workspaces":{"sample":{"root":"source","source":"git","environments":{"local":{}}}}});
    if let Some(agent) = agent {
        let id = if agent == "code-reviewer" {
            agent
        } else {
            let path = root.join("reviewer.json");
            let entry = if agent == "text" {
                let mut entry = pin(&path, b"Check the tests.", "1")?;
                entry["id"] = json!("local-reviewer");
                entry["capability"] = json!("review");
                entry
            } else {
                let reads = agent == "filtered_read";
                let context = if reads { "policy" } else { "patch_only" };
                pin(
                    &path,
                    &serde_json::to_vec(&local_agent(reads, context)?)?,
                    "1",
                )?
            };
            config["agents"] = json!([entry]);
            "local-reviewer"
        };
        doc["agents"] = json!({"review":id});
    }
    fs::write(root.join("factory.json"), serde_json::to_vec(&config)?)?;
    fs::write(root.join("policy.json"), serde_json::to_vec(&doc)?)?;
    Ok(())
}

fn execute(f: &Fixture, warns: bool) -> Result<Vec<Value>> {
    let root = f.root.path();
    f.cli(
        &["run", "register", "--tracker", "fixture", "--issue", "1"],
        None,
    )?;
    let stderr = root.join("execute.stderr");
    if warns {
        let codex = super::CODEX.replace(
            "case \"$1\" in",
            "grep -q review_access_warning \"${0%/*}/execute.stderr\" || exit 2\ncase \"$1\" in",
        );
        install(root, "codex", &codex)?;
    }
    let out = f
        .runner()?
        .args(["run", "execute", "1"])
        .args(target_args(f))
        .stderr(fs::File::create(&stderr)?)
        .output()?;
    let stderr = fs::read(stderr)?;
    ensure!(out.status.success(), "{}", String::from_utf8_lossy(&stderr));
    let ready: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(ready["run"], 1);
    assert!(ready.get("review_access").is_none());
    assert!(ready["tested"].is_string());
    assert_eq!(ready["review"]["findings"], json!([]));
    Ok(warnings(&stderr))
}

fn exercise_cli(
    mode: Option<&str>,
    agent: Option<&str>,
    expected: &str,
    warns: bool,
) -> Result<()> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    capture_reviewer(root)?;
    configure_cli(root, mode, agent)?;
    let out = f
        .runner()?
        .args([
            "plan",
            "--policy",
            "policy.json",
            "--root",
            "source",
            "--base",
            &f.base,
        ])
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let preview: Value = serde_json::from_slice(&out.stdout)?;
    let parallel = mode == Some("context") && agent.is_none();
    if parallel {
        assert_modes(
            &preview,
            &[("logic", "claude", expected), ("tests", "claude", expected)],
        );
    } else {
        assert_modes(&preview, &[("main reviewer", "claude", expected)]);
    }
    let expected_warnings = warnings(&out.stderr);
    assert_eq!(expected_warnings.len(), usize::from(warns));
    assert_eq!(
        preview["review_access"]["warnings"],
        json!(expected_warnings)
    );
    assert!(!root.join("review-mode").exists());
    let emitted = execute(&f, warns)?;
    assert_eq!(emitted, expected_warnings);
    let observed = fs::read_to_string(root.join("review-mode"))?;
    assert_eq!(
        observed.lines().collect::<Vec<_>>(),
        vec![expected; 1 + usize::from(parallel)]
    );
    let artifacts = root.join("state/artifacts/run-1");
    assert_eq!(
        artifacts.join("review-files.json").is_file(),
        expected == "reads_files"
    );
    let recorded: Value = serde_json::from_slice(&fs::read(artifacts.join("plan.json"))?)?;
    assert_eq!(recorded["review_access"], preview["review_access"]);
    if mode.is_none() {
        let audit = f.cli(&["run", "audit", "1"], None)?;
        assert!(!audit.to_string().contains("review_access"));
    }
    Ok(())
}

fn remove_review_access(path: &Path) -> Result<()> {
    let mut plan: Value = serde_json::from_slice(&fs::read(path)?)?;
    assert!(
        plan.as_object_mut()
            .unwrap()
            .remove("review_access")
            .is_some()
    );
    fs::write(path, serde_json::to_vec(&plan)?)?;
    let saved: Value = serde_json::from_slice(&fs::read(path)?)?;
    assert!(saved.get("review_access").is_none());
    Ok(())
}

#[test]
fn queued_run_warns_once_and_an_older_plan_still_allows_approval() -> Result<()> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    configure_cli(root, Some("context"), Some("code-reviewer"))?;
    f.cli(
        &["run", "register", "--tracker", "fixture", "--issue", "1"],
        None,
    )?;
    let enqueue = f
        .runner()?
        .args(["queue", "enqueue", "1"])
        .args(target_args(&f))
        .output()?;
    ensure!(
        enqueue.status.success(),
        "{}",
        String::from_utf8_lossy(&enqueue.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&enqueue.stdout)?,
        json!({"run_id":1,"enqueued":true})
    );
    let out = f.runner()?.args(["queue", "work"]).output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(result["status"], "awaiting_approval");
    let path = root.join("state/artifacts/run-1/plan.json");
    let recorded: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let expected = vec![json!(warning(&recorded))];
    assert_eq!(warnings(&enqueue.stderr), expected);
    assert_eq!(warnings(&out.stderr), expected);
    remove_review_access(&path)?;
    let receipt = f.cli(
        &[
            "run",
            "approve",
            "1",
            "--revision",
            result["tested_revision"].as_str().unwrap(),
            "--operator",
            "Fixture",
        ],
        None,
    )?;
    assert_eq!(receipt["tested"], result["tested_revision"]);
    Ok(())
}

#[test]
fn import_and_queue_work_with_intake_each_warn_once() -> Result<()> {
    for dispatch in [false, true] {
        let f = Fixture::prepare()?;
        let root = f.root.path();
        configure_cli(root, Some("context"), Some("code-reviewer"))?;
        let mut args = vec!["queue", "draft", "--tracker", "fixture", "--issue", "1"];
        args.extend(target_args(&f));
        let catalog = f.cli(&args, None)?;
        fs::write(root.join("catalog.json"), serde_json::to_vec(&catalog)?)?;
        let mut cmd = f.runner()?;
        cmd.arg("queue");
        if dispatch {
            cmd.args(["work", "--intake", "catalog.json"]);
        } else {
            cmd.args(["import", "catalog.json"]);
        }
        let out = cmd.output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let lines: Vec<Value> = std::str::from_utf8(&out.stdout)?
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<_>>()?;
        assert_eq!(
            lines[0],
            json!({"source":"intake","run_id":1,"issue":1,"enqueued":true})
        );
        assert_eq!(lines.len(), 1 + usize::from(dispatch));
        if dispatch {
            assert_eq!(lines[1]["status"], "awaiting_approval");
        }
        let emitted = warnings(&out.stderr);
        assert_eq!(emitted.len(), 1);
        assert!(
            emitted[0]
                .as_str()
                .unwrap()
                .contains("policy agents.review")
        );
    }
    Ok(())
}

#[test]
fn a_run_can_resume_with_an_older_plan_artifact() -> Result<()> {
    let f = super::resume::fixture("two", true)?;
    f.enqueue(None)?;
    super::resume::interrupt(&f, "two")?;
    remove_review_access(&f.root.path().join("state/artifacts/run-1/plan.json"))?;
    let result = f.cli(&["run", "resume", "1", "--confirmed-stopped"], None)?;
    assert_eq!(result["run"], 1);
    assert_eq!(
        f.cli(&["run", "show", "1"], None)?["status"],
        "awaiting_approval"
    );
    Ok(())
}

#[test]
fn cli_plan_and_actual_review_agree() -> Result<()> {
    for (mode, agent, access, warns) in [
        (Some("context"), None, "reads_files", false),
        (Some("context"), Some("code-reviewer"), "patch_only", true),
        (Some("context"), Some("filtered_read"), "reads_files", false),
        (Some("context"), Some("patch_only"), "patch_only", true),
        (Some("context"), Some("text"), "patch_only", true),
        (
            Some("patch_only"),
            Some("code-reviewer"),
            "patch_only",
            false,
        ),
        (None, None, "patch_only", false),
    ] {
        exercise_cli(mode, agent, access, warns)?;
    }
    Ok(())
}
