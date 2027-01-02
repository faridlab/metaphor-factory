use super::*;
use crate::workflow::{compare_fixture, scripted};
use std::os::unix::fs::PermissionsExt;

const FIRST: &str = r#"{"items":[{"id":"normal","description":"Print ready","file":"old","line":3,"importance":"high","proposal":"keep"},{"id":"legacy","description":"Print legacy","file":"old","line":5,"importance":"low","proposal":"drop"}]}"#;
const SECOND: &str = r#"{"items":[{"id":"empty","description":"Print empty for blank input","file":"old","line":4,"importance":"medium","proposal":"keep"}]}"#;

fn inventory() -> Result<Policy> {
    Ok(Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"workflow":"rewrite.v1","attempts":1,"timeout_seconds":5,
        "write_paths":[],"gates":[],"rewrite":{"files":["old","decision.md"]}
    }))?)?)
}

fn component() -> Result<Fixture> {
    let mut case = Fixture::new()?;
    for (file, body) in [
        (
            "old",
            "#!/bin/sh\nread -r name\ncase $name in normal) echo ready;;\n'') echo empty;;\nlegacy) echo legacy;; esac\n",
        ),
        (
            "new",
            "#!/bin/sh\nread -r name\ncase $name in normal) echo waiting;; esac\n",
        ),
    ] {
        let path = case.source.join(file);
        fs::write(&path, body)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    case.base = commit(&case.source)?;
    Ok(case)
}

#[test]
fn rewrite_reports_changed_output_missing_behaviour_and_undecided_drop() -> Result<()> {
    let case = component()?;
    let fixture = case.root.path().join("recording");
    for recorded in ["normal\n", "\n"] {
        fs::write(&fixture, recorded)?;
        let error = compare_fixture(
            &case.source,
            "./old",
            "./new",
            &fixture,
            &digest(recorded.as_bytes()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("stdout differs"));
    }
    case.exercise(&inventory()?, &[FIRST], &[SECOND])?;
    let store = &case.store;
    let id = case.id;
    let report = store.local_report(id)?;
    assert_eq!(report["items"][2]["origin"], "critic");
    assert_eq!(report["items"][2]["id"], "empty");
    let hash = report["hash"].as_str().ok_or(InvalidReport)?;
    let drops = ["legacy".to_owned()];
    assert!(store.approve_rewrite(id, hash, "owner", &[], &[]).is_err());
    assert!(
        store
            .approve_rewrite(id, "stale", "owner", &[], &drops)
            .is_err()
    );
    assert_eq!(store.rewrite_progress(id)?["open"], 3);
    store.approve_rewrite(id, hash, "owner", &[], &drops)?;
    assert_eq!(store.rewrite_progress(id)?["decided"], 1);
    assert_eq!(store.local_report(id)?["decision"]["operator"], "owner");
    let removal = store
        .register(TaskRef::new("fixture".into(), 2.try_into()?)?)?
        .id;
    assert!(
        store
            .approve_removal(id, removal, hash, &case.base, "owner", None)
            .is_err()
    );
    Ok(())
}

#[test]
fn invalid_citations_and_duplicate_ids_fail_closed() -> Result<()> {
    for bad in [
        SECOND.replace("old", "new"),
        SECOND.replace(":4", ":99"),
        SECOND.replace("empty", "normal"),
    ] {
        let case = component()?;
        assert!(case.exercise(&inventory()?, &[FIRST], &[&bad]).is_err());
        assert!(case.store.local_report(case.id).is_err());
    }
    Ok(())
}

#[test]
fn comparison_scans_pinned_operator_bytes_before_running_either_command() -> Result<()> {
    let case = component()?;
    let path = case.root.path().join("recording");
    let secret = "-----BEGIN PRIVATE KEY-----";
    fs::write(&path, secret)?;
    let error = compare_fixture(
        &case.source,
        "./old",
        "./old",
        &path,
        &digest(secret.as_bytes()),
    )
    .unwrap_err();
    assert!(error.to_string().contains("secret"));
    fs::write(&path, "normal\n")?;
    assert!(
        compare_fixture(
            &case.source,
            "./old",
            "./old",
            &path,
            &digest(secret.as_bytes())
        )
        .is_err()
    );
    compare_fixture(&case.source, "./old", "./old", &path, &digest(b"normal\n"))?;
    Ok(())
}

fn slice_policy(case: &Fixture, report: &Value) -> Result<Policy> {
    Ok(Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"attempts":1,"timeout_seconds":5,"write_paths":["old","new"],
        "rewrite_slice":{"report":case.id,"hash":report["hash"],"ids":["normal"],"old_gate":"fallback"},
        "gates":[{"name":"fallback","operation":{"kind":"native","program":"sh","args":["-c","test \"$(echo normal | ./old)\" = ready"]}},
                 {"name":"check","operation":{"kind":"native","program":"sh","args":["-c","test \"$(echo normal | ./new)\" = ready"]}}]
    }))?)?)
}

#[test]
fn slice_rechecks_losses_and_reopens_stale_proof() -> Result<()> {
    let case = component()?;
    // Both readers overlooked the blank-input case in this inventory.
    case.exercise(&inventory()?, &[FIRST], &[r#"{"items":[]}"#])?;
    let store = &case.store;
    let report = store.local_report(case.id)?;
    let hash = report["hash"].as_str().ok_or(InvalidReport)?;
    let policy = slice_policy(&case, &report)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 2.try_into()?)?)?
        .id;
    let input = slice_input(&case, run, &policy);
    assert!(store.check_rewrite(&input).is_err());
    store.approve_rewrite(case.id, hash, "owner", &[], &["legacy".into()])?;
    store.check_rewrite(&input)?;
    store.bind_rewrite(&input)?;
    let criteria = store.rewrite_criteria(run, None)?;
    let criterion = crate::acceptance::criterion_id("Print ready");
    assert_eq!(criteria[&criterion], "Print ready");
    store.connection.execute(
        "INSERT INTO run_acceptance(run_id,source,criteria) VALUES(?1,'{}',?2)",
        (run.get(), serde_json::to_string(&criteria)?),
    )?;
    let response = json!({"summary":"Found a loss","criteria":[{"id":criterion,"evidence":{"kind":"gate","gate":"check"}}],
        "findings":[{"severity":"major","category":"missing_behaviour","summary":"Blank input no longer prints empty (old line 4)",
            "failure_scenario":"Blank input prints ready","suggested_fix":"Restore the blank response"}]}).to_string();
    let scripts = [response.as_str()];
    let mut reviewer = script(&scripts);
    let mut author = script(&["port"]);
    let ready = scripted::exercise(store, &input, &mut author, &mut reviewer)??;
    store.set_status(run, RunStatus::ChangesRequired)?;
    let prompts = reviewer.prompts.borrow();
    assert!(prompts[0].contains("missing_behaviour"));
    assert!(prompts[0].contains("echo legacy"));
    assert!(
        ready
            .review
            .structured()
            .any(|row| row.details.category == "missing_behaviour"
                && row.details.summary.contains("Blank input"))
    );
    assert_eq!(store.local_report(case.id)?["items"], report["items"]);
    assert_eq!(store.rewrite_progress(case.id)?["proven"], 1);
    let receipt = ready.handoff.with_file_name("review-details.json");
    let original = fs::read(&receipt)?;
    fs::write(&receipt, "{}")?;
    assert_eq!(store.rewrite_progress(case.id)?["proven"], 0);
    fs::write(receipt, original)?;
    let gate = ready.handoff.with_file_name("gate-1.json");
    let saved = fs::read(&gate)?;
    fs::write(&gate, "{}")?;
    assert_eq!(store.rewrite_progress(case.id)?["open"], 1);
    fs::write(gate, saved)?;
    assert_eq!(store.rewrite_progress(case.id)?["proven"], 1);
    fs::write(ready.worktree.join("new"), "changed")?;
    assert_eq!(store.rewrite_progress(case.id)?["open"], 1);
    // A cleaned worktree counts only after the project contains its commit.
    let revision = crate::git::text(&ready.worktree, &["rev-parse", "HEAD"])?;
    fs::remove_dir_all(&ready.worktree)?;
    assert_eq!(store.rewrite_progress(case.id)?["open"], 1);
    crate::git::output(&case.source, &["merge", "--ff-only", revision.trim()])?;
    assert_eq!(store.rewrite_progress(case.id)?["proven"], 1);

    store.connection.execute(
        "INSERT INTO approvals(run_id,attempt_id,revision,policy,operator)
         SELECT run_id,attempt_id,revision,policy,'owner' FROM reviews WHERE run_id=?1",
        [run.get()],
    )?;
    let removal = store
        .register(TaskRef::new("fixture".into(), 3.try_into()?)?)?
        .id;
    let base = Revision::try_from(revision.trim().to_owned())?;
    assert!(crate::safety::current().is_none());
    let required = serde_json::from_value(json!({"presence":"terminal","enrolment":"keys"}))?;
    assert!(
        store
            .approve_removal(case.id, removal, hash, &base, "owner", Some(&required))
            .is_err()
    );
    store.approve_removal(case.id, removal, hash, &base, "owner", None)?;
    assert!(store.rewrite_criteria(removal, Some(&required)).is_err());
    store.rewrite_criteria(removal, None)?;
    Ok(())
}

#[test]
fn ordinary_policies_keep_the_original_templates_and_gate_arguments() -> Result<()> {
    let doc = json!({"version":1,"attempts":1,"timeout_seconds":5,"write_paths":["new"],"prompts":{},
        "gates":[{"name":"unit","operation":{"kind":"native","program":"sh","args":["test.sh"]}}]});
    let policy = Policy::decode(&serde_json::to_vec(&doc)?)?;
    assert!(!policy.requires_criteria());
    assert!(!policy.is_report());
    assert!(!policy.review_requests()?.contains("missing_behaviour"));
    assert_eq!(
        serde_json::to_value(&policy.document.gates)?[0]["operation"],
        doc["gates"][0]["operation"]
    );
    let plan = serde_json::to_value(policy.plan())?;
    assert!(!plan.to_string().contains("rewrite"));
    assert_eq!(
        policy.document.prompts.fingerprint(false),
        "c88291453b5a0d05105e2e17b38fbb2f5d0648446df6951bcb91d28164fbdae2"
    );
    Ok(())
}

fn slice_input<'a>(case: &'a Fixture, run: RunId, policy: &'a Policy) -> Inputs<'a> {
    Inputs {
        run,
        source: &case.source,
        workspace_root: case.root.path(),
        expected_base: &case.base,
        scope: Path::new("."),
        state_dir: case.root.path(),
        environment: "fixture",
        task: "Port the normal response",
        brief: None,
        policy,
        orcargo: None,
        worker: None,
    }
}

#[test]
fn fallback_must_survive_even_inside_writable_paths() -> Result<()> {
    for (action, message) in [
        ("run rm old", "old files must remain"),
        ("run echo 'exit 1' > old", "fallback"),
    ] {
        let case = component()?;
        case.exercise(&inventory()?, &[FIRST], &[SECOND])?;
        let store = &case.store;
        let report = store.local_report(case.id)?;
        let hash = report["hash"].as_str().ok_or(InvalidReport)?;
        store.approve_rewrite(case.id, hash, "owner", &[], &["legacy".into()])?;
        let policy = slice_policy(&case, &report)?;
        let run = store
            .register(TaskRef::new("fixture".into(), 2.try_into()?)?)?
            .id;
        let input = slice_input(&case, run, &policy);
        store.bind_rewrite(&input)?;
        let scripts = [action];
        let error = scripted::exercise(store, &input, &mut script(&scripts), &mut script(&[]))?
            .err()
            .ok_or(InvalidReport)?;
        assert!(error.to_string().contains(message), "{error}");
        assert_eq!(store.rewrite_progress(case.id)?["proven"], 0);
    }
    Ok(())
}

#[test]
fn change_requires_an_explicit_decision_and_proof_of_the_replacement() -> Result<()> {
    let case = component()?;
    let proposed = FIRST.replace(r#""keep""#, r#""change","replacement":"Print waiting""#);
    case.exercise(&inventory()?, &[&proposed], &[SECOND])?;
    let store = &case.store;
    let report = store.local_report(case.id)?;
    let hash = report["hash"].as_str().ok_or(InvalidReport)?;
    let drops = ["legacy".into()];
    assert!(
        store
            .approve_rewrite(case.id, hash, "owner", &[], &drops)
            .is_err()
    );
    store.approve_rewrite(case.id, hash, "owner", &["normal".into()], &drops)?;
    let policy = slice_policy(&case, &report)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 2.try_into()?)?)?
        .id;
    store.bind_rewrite(&slice_input(&case, run, &policy))?;
    assert_eq!(
        store.rewrite_criteria(run, None)?,
        crate::acceptance::extract("", &["Print waiting".into()])
    );
    assert_eq!(store.rewrite_progress(case.id)?["open"], 2);
    Ok(())
}

#[test]
fn removal_needs_explicit_approval_for_one_separate_run() -> Result<()> {
    let case = component()?;
    let proposed = FIRST.replace("keep", "drop");
    case.exercise(&inventory()?, &[&proposed], &[r#"{"items":[]}"#])?;
    let store = &case.store;
    let report = store.local_report(case.id)?;
    let hash = report["hash"].as_str().ok_or(InvalidReport)?;
    store.approve_rewrite(
        case.id,
        hash,
        "owner",
        &[],
        &["normal".into(), "legacy".into()],
    )?;
    let policy = Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"attempts":1,"timeout_seconds":5,"write_paths":["old"],
        "rewrite_slice":{"report":case.id,"hash":hash,"remove":true},
        "gates":[{"name":"removed","operation":{"kind":"native","program":"test","args":["!","-e","old"]}}]
    }))?)?;
    let run = store
        .register(TaskRef::new("fixture".into(), 2.try_into()?)?)?
        .id;
    let input = slice_input(&case, run, &policy);
    assert!(store.check_rewrite(&input).is_err());
    assert!(
        store
            .approve_removal(case.id, run, hash, &case.base, " ", None)
            .is_err()
    );
    store.approve_removal(case.id, run, hash, &case.base, "operator", None)?;
    let progress = store.rewrite_progress(case.id)?;
    assert_eq!(progress["removals"][0]["operator"], "operator");
    assert_eq!(progress["removals"][0]["run"], run.get());
    store.check_rewrite(&input)?;
    let other = store
        .register(TaskRef::new("fixture".into(), 3.try_into()?)?)?
        .id;
    assert!(
        store
            .check_rewrite(&slice_input(&case, other, &policy))
            .is_err()
    );
    let ready = scripted::exercise(
        store,
        &input,
        &mut script(&["run rm old"]),
        &mut script(&["review"]),
    )??;
    assert!(!ready.worktree.join("old").exists());
    Ok(())
}

#[test]
fn a_slice_never_skips_or_reuses_a_gate() -> Result<()> {
    let mut doc = json!({"version":1,"attempts":1,"timeout_seconds":5,"write_paths":["new"],
        "rewrite_slice":{"report":1,"hash":"0".repeat(64),"ids":["normal"],"old_gate":"fallback"},
        "gates":[{"name":"fallback","operation":{"kind":"native","program":"sh","args":["old"]}}],
        "selection":"affected"});
    assert!(Policy::decode(&serde_json::to_vec(&doc)?).is_err());
    doc["selection"] = json!("full");
    Policy::decode(&serde_json::to_vec(&doc)?)?;
    Ok(())
}
