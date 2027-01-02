use super::scripted::initialize;
use super::*;
use crate::{git, registry::Registry, run::TaskRef};
use anyhow::Result;
use serde_json::{Value, json};

fn document() -> Value {
    let mut doc = json!({"version":1,"attempts":1,"timeout_seconds":120,
        "write_paths":["answer"],"parallel":{"max":2},
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}],
        "routing":{"task_size":"small"}});
    for name in ["economy", "balanced", "quality"] {
        doc["routing"][name] = json!({
            "agents":{"implement":"backend-engineer","review":"code-reviewer"},
            "providers":{"current":{
                "implement":{"provider":"codex","model":name,"effort":"low","accepted_tool_version":"fixture"},
                "review":{"provider":"claude","model":"reader","accepted_tool_version":"fixture"}}},
            "remediation":{"review_rounds":1}
        });
    }
    doc["routing"]["quality"]["reviewers"] = json!(["logic", "security"]);
    doc
}

fn read(doc: &Value, root: &Path, saved: Option<&Value>) -> Result<Policy> {
    let registry = Registry::default();
    let mut policy = Policy::decode_scoped(
        &serde_json::to_vec(doc)?,
        &[],
        &registry,
        root,
        "HEAD",
        saved,
    )?;
    policy.resolve_with_agents(&registry, &[])?;
    Ok(policy)
}

#[test]
fn routing_is_repeatable_and_binds_the_profile() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    initialize(&root)?;
    for (size, paths, expected) in [
        ("small", json!(["answer"]), "economy"),
        ("medium", json!(["answer"]), "balanced"),
        ("large", json!(["answer"]), "quality"),
        ("small", json!(["src/AUTH/session.rs"]), "balanced"),
        ("small", json!(["credentials.json"]), "balanced"),
        ("small", json!(["billing/change.rs"]), "balanced"),
        ("small", json!(["a", "b", "c", "d"]), "balanced"),
        ("small", json!(["a/b/c/d/e/file"]), "economy"),
        (
            "small",
            json!(["a/file", "b/file", "c/file", "d/file", "e/file"]),
            "quality",
        ),
        ("small", json!(["a/file", "b/file"]), "balanced"),
    ] {
        let mut doc = document();
        doc["routing"]["task_size"] = json!(size);
        doc["routing"]["sensitive_paths"] = json!(["billing"]);
        doc["write_paths"] = paths;
        let policy = read(&doc, &root, None)?;
        let plan = serde_json::to_value(policy.plan())?;
        assert_eq!(plan, serde_json::to_value(read(&doc, &root, None)?.plan())?);
        assert_eq!(plan["route"]["selected"], expected);
        assert_eq!(plan["route"]["rejected"].as_object().unwrap().len(), 2);
        assert!(plan["route"]["reasons"][0].is_string());
        assert_eq!(policy.model(Role::Implement).unwrap().model, expected);
        assert_eq!(
            policy.model(Role::Implement).unwrap().effort.as_deref(),
            Some("low")
        );
        assert_eq!(plan["agents"]["review"]["id"], "code-reviewer");
        assert_eq!(plan["remediation"]["review_rounds"], 1);
        assert_eq!(
            plan["route"]["review_passes"],
            if expected == "quality" { 2 } else { 1 }
        );
    }
    let mut doc = document();
    doc["workflow"] = json!("refactor.v1");
    doc["refactor"] = json!({"test_paths":["tests"],"gates":["check"]});
    let plan = serde_json::to_value(read(&doc, &root, None)?.plan())?;
    assert_eq!(plan["route"]["selected"], "balanced");
    assert!(plan.get("remediation").is_none());
    Ok(())
}

#[test]
fn pinned_scope_counts_nested_files_once_and_holds_new_sensitive_edits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    initialize(&root)?;
    let mut doc = document();
    doc["write_paths"] = json!(["src", "src/lib.rs"]);
    fs::create_dir_all(root.join("src/auth"))?;
    fs::write(root.join("src/lib.rs"), "")?;
    fs::write(root.join("src/auth/check.rs"), "")?;
    git::output(&root, &["add", "src"])?;
    git::output(&root, &["commit", "-qm", "scope"])?;
    let policy = read(&doc, &root, None)?;
    let plan = serde_json::to_value(policy.plan())?;
    assert_eq!(plan["route"]["facts"]["files"], 2);
    assert_eq!(plan["route"]["facts"]["folders"], 2);
    assert_eq!(plan["route"]["selected"], "balanced");
    policy.check_route_paths(&["src/auth/check.rs".into()])?;
    assert!(matches!(
        policy.check_route_paths(&["src/auth/new.rs".into()]),
        Err(WorkflowError::GateHeld(_))
    ));
    doc["write_paths"] = json!(["other"]);
    let cheap = read(&doc, &root, None)?;
    fs::create_dir(root.join("other"))?;
    fs::write(root.join("other/auth.rs"), "")?;
    git::output(&root, &["add", "other"])?;
    assert!(matches!(
        cheap.check_staged_route(&root),
        Err(WorkflowError::GateHeld(_))
    ));
    assert!(matches!(
        cheap.check_route_paths(&["other/auth.rs".into()]),
        Err(WorkflowError::GateHeld(_))
    ));
    Ok(())
}

#[test]
fn overrides_and_unavailability_cannot_bypass_the_floor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    initialize(&root)?;
    let mut doc = document();
    doc["routing"]["economy"]["providers"]["current"]["implement"]["provider"] = json!("offline");
    assert!(read(&doc, &root, None).is_err());
    let preview = definition::preview_at(
        &serde_json::to_vec(&doc)?,
        None,
        &[],
        &Registry::default(),
        &[],
        (None, false),
        (&root, "HEAD"),
    )?;
    assert!(preview["route"]["selected"].is_null());
    assert_eq!(preview["route"]["rejected"].as_object().unwrap().len(), 3);
    doc["routing"]["allow_fallback"] = json!(true);
    let plan = serde_json::to_value(read(&doc, &root, None)?.plan())?;
    assert_eq!(plan["route"]["selected"], "balanced");
    assert!(
        plan["route"]["rejected"]["economy"]
            .as_str()
            .unwrap()
            .contains("offline")
    );
    // Registering a cheaper provider later must not undo a recorded fallback.
    let restored: Registry = serde_json::from_value(json!([
        {"id":"codex","adapter":"codex","roles":["implement"]},
        {"id":"claude","adapter":"claude","roles":["review"]},
        {"id":"offline","adapter":"codex","roles":["implement"]}
    ]))?;
    let resumed = Policy::decode_scoped(
        &serde_json::to_vec(&doc)?,
        &[],
        &restored,
        &root,
        "HEAD",
        Some(&plan["route"]),
    )?;
    assert_eq!(resumed.route(), Some(&plan["route"]));
    doc["routing"]["override"] =
        json!({"profile":"quality","operator":"owner","reason":"extra review"});
    let plan = serde_json::to_value(read(&doc, &root, None)?.plan())?;
    assert_eq!(plan["route"]["selected"], "quality");
    assert_eq!(plan["route"]["override"], doc["routing"]["override"]);
    doc["routing"]["quality"]["providers"]["current"]["implement"]["provider"] = json!("offline");
    assert!(read(&doc, &root, None).is_err());
    doc["routing"]["economy"]["providers"]["current"]["implement"]["provider"] = json!("codex");
    doc["routing"]["override"]["profile"] = json!("economy");
    doc["write_paths"] = json!(["src/auth"]);
    assert!(read(&doc, &root, None).is_err());
    doc["routing"]["override"]["profile"] = json!("balanced");
    doc["routing"]["unavailable_providers"] = json!(["codex"]);
    assert!(read(&doc, &root, None).is_err());
    doc["routing"]["unavailable_providers"] = json!([]);
    doc["routing"]["override"]["reason"] = json!("  ");
    assert!(read(&doc, &root, None).is_err());
    Ok(())
}

#[test]
fn checkpoint_pins_the_attributed_decision_and_monthly_metrics() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path();
    let source = state.join("repo");
    let base = initialize(&source)?;
    let store = Store::open_for_write(&state.join("state.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let mut doc = document();
    doc["routing"]["override"] =
        json!({"profile":"balanced","operator":"owner","reason":"extra review"});
    let policy = read(&doc, &source, None)?;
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
    resume::start(&store, &input, &claim, false, None)?;
    let saved = store.saved_route(run)?.unwrap();
    assert_eq!(saved["override"]["operator"], "owner");
    assert_eq!(serde_json::to_value(store.audit(run)?)?["route"], saved);
    assert_eq!(
        serde_json::to_value(read(&doc, &source, Some(&saved))?.plan())?["route"],
        saved
    );
    store.set_status(run, RunStatus::Interrupted)?;
    store.connection.execute(
        "UPDATE run_checkpoints SET runner=NULL WHERE run_id=?1",
        [run.get()],
    )?;
    resume::check(&store, &input, RunStatus::Interrupted, true)?;
    doc["routing"]["balanced"]["providers"]["current"]["implement"]["model"] = json!("changed");
    assert!(read(&doc, &source, Some(&saved)).is_err());
    store.connection.execute(
        "INSERT INTO attempts(run_id,status,started_at,finished_at,role)
        VALUES(?1,'completed','2025-02-01 00:00:00','2025-02-01 00:00:08','review')",
        [run.get()],
    )?;
    assert_eq!(
        store.profile_month("2025-02")?["profiles"]["balanced"]["runs"],
        0
    );
    store.connection.execute(
        "INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings,blocking_findings)
         SELECT run_id,id,'revision','test','policy','checkout',2,0 FROM attempts WHERE run_id=?1",
        [run.get()],
    )?;
    store.set_status(run, RunStatus::AwaitingApproval)?;
    store.connection.execute(
        "INSERT INTO approvals(run_id,attempt_id,revision,policy,operator)
        SELECT run_id,id,'revision','policy','owner' FROM attempts WHERE run_id=?1",
        [run.get()],
    )?;
    let result = store.profile_month("2025-02")?;
    let group = &result["profiles"]["balanced"];
    assert_eq!(group["runs"], 1);
    assert_eq!(group["accepted_without_change"], 1);
    assert_eq!(group["seconds"], 8);
    assert_eq!(group["findings"], 2);
    assert!(group["cost_usd"].is_null());
    assert_eq!(group["too_small"], true);
    store.connection.execute(
        "INSERT INTO attempt_usage(attempt_id,project,source,cost_usd,cost_source)
        SELECT id,'fixture','reported',0.25,'estimated' FROM attempts WHERE run_id=?1",
        [run.get()],
    )?;
    store.connection.execute(
        "INSERT INTO attempt_events(attempt_id,name)
        SELECT id,'round_2' FROM attempts WHERE run_id=?1",
        [run.get()],
    )?;
    let result = store.profile_month("2025-02")?;
    assert_eq!(result["profiles"]["balanced"]["cost_usd"], 0.25);
    assert_eq!(result["profiles"]["balanced"]["repair_rounds"], 1);
    assert_eq!(result["profiles"]["balanced"]["accepted_without_change"], 0);
    assert_eq!(
        store.profile_month("2025-03")?["profiles"]["balanced"]["runs"],
        0
    );
    Ok(())
}

#[test]
fn no_profiles_preserves_the_original_plan_prompt_and_model_arguments() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("repo");
    let base = initialize(&root)?;
    let mut doc = document();
    doc.as_object_mut().unwrap().remove("routing");
    let old = Policy::decode(&serde_json::to_vec(&doc)?)?;
    let policy = read(&doc, Path::new("unused"), None)?;
    let plan = serde_json::to_value(policy.plan())?;
    assert_eq!(plan, serde_json::to_value(old.plan())?);
    assert!(plan.get("route").is_none());
    let registry = Registry::default();
    for (role, entry) in [Role::Implement, Role::Review]
        .into_iter()
        .zip(registry.default_pair()?)
    {
        assert!(policy.model(role).is_none());
        let prompt = |p: &Policy| {
            p.preview_prompt(
                &root,
                Path::new("."),
                base.as_str(),
                role,
                "Correct the answer",
                None,
            )
        };
        let text = prompt(&policy)?;
        assert_eq!(prompt(&old)?, text);
        let adapter = entry.install(&crate::spaces::Account::default());
        let request = Request {
            role,
            checkout: &root,
            prompt: &text,
        };
        let baseline = adapter.prepare_probed(&request, None, false)?;
        let actual = adapter.prepare_probed(&request, policy.model(role), false)?;
        assert!(actual.command.get_args().eq(baseline.command.get_args()));
        assert_eq!(actual.stdin, baseline.stdin);
    }
    policy.check_route_paths(&["src/auth.rs".into()])?;
    let state = dir.path();
    let store = Store::open_for_write(&state.join("state.sqlite3"))?;
    let run = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    let input = Inputs {
        run,
        source: &root,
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
    let mut writer = scripted::Script {
        scripts: &["echo 42 >answer"],
        prompts: std::cell::RefCell::default(),
    };
    let mut reviewer = scripted::Script {
        scripts: &["review"],
        prompts: std::cell::RefCell::default(),
    };
    scripted::exercise(&store, &input, &mut writer, &mut reviewer)??;
    assert!(
        serde_json::to_value(store.audit(run)?)?
            .get("route")
            .is_none()
    );
    assert!(store.saved_route(run)?.is_none());
    Ok(())
}
