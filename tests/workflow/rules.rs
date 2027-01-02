use metaphor_factory::context;
#[path = "../fixtures/scoped_prompt.rs"]
mod scoped_prompt;

use super::{
    Adapter, AtomicBool, CHANGE, Capabilities, Event, FixtureProvider, Inputs, Invocation, Path,
    Policy, ProviderError, REVIEW, Request, Result, Revision, Role, Store, TaskRef, Tracker,
    WorkflowError, command, fs, initialize_source, json, policy, with_fixture_tracker, workflow,
};
use metaphor_factory::run::{RunId, RunStatus};
use serde_json::{Value, to_value};
use std::path::PathBuf;

fn setup() -> Result<(tempfile::TempDir, PathBuf, PathBuf, Store)> {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let source = root.join("source");
    initialize_source(&source)?;
    fs::create_dir(source.join(".dit"))?;
    fs::write(source.join(".dit/config.yaml"), "")?;
    fs::write(source.join("scenario"), "rules")?;
    let store = Store::open_for_write(&root.join("state.sqlite3"))?;
    Ok((fixture, root, source, store))
}

fn checked(suggestions: bool) -> Result<Policy> {
    checked_paths(suggestions, &["answer.txt"])
}

fn checked_paths(suggestions: bool, paths: &[&str]) -> Result<Policy> {
    Ok(Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"attempts":1,"timeout_seconds":120,"write_paths":paths,
        "context":{"budget_bytes":0,"instruction_conflicts":{"suggestions":suggestions}},
        "gates":[{"name":"tests","operation":{"kind":"native","program":"true","args":[]}}]
    }))?)?)
}

fn commit_rules(source: &Path, broad: &str, local: &str) -> Result<Revision> {
    fs::create_dir_all(source.join("app"))?;
    fs::write(source.join("AGENTS.md"), broad)?;
    fs::write(source.join("app/CLAUDE.md"), local)?;
    command(source, "git", &["add", "AGENTS.md", "app/CLAUDE.md"])?;
    command(source, "git", &["commit", "-qm", "Add guidance"])?;
    Ok(command(source, "git", &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

#[test]
fn scoped_rules_report_exact_lines_and_leave_legacy_prompts_alone() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("source");
    initialize_source(&source)?;
    let broad = "# Rules\n- Commit messages must start with `feat:`";
    let local = "Examples\n\n* Commit messages must start with `fix:`\n- Never run `npm publish`";
    commit_rules(&source, broad, local)?;
    let scope = Path::new("app");
    let context =
        |policy: &Policy| policy.implementation_context(&source, scope, "HEAD", "task", None);
    let old = context(&policy("true")?)?;
    let mut original =
        metaphor_factory::context::implementation(&source, scope, "HEAD", "task", None, 0)?;
    scoped_prompt::add(&mut original, "answer.txt");
    assert_eq!(old.prompt, original.prompt);
    assert_eq!(to_value(old.snapshot)?, to_value(original.snapshot)?);
    assert!(!old.prompt.contains("Security policy"));
    let new = context(&checked(false)?)?;
    let snapshot = to_value(new.snapshot)?;
    let entries = &snapshot["instruction_conflicts"]["results"];
    assert_eq!(entries[0]["kind"], "contradiction");
    assert_eq!(entries[0]["warning"], true);
    assert_eq!(entries[0]["applies"], "second");
    assert_eq!(entries[0]["first"]["path"], "AGENTS.md");
    assert_eq!(entries[0]["first"]["line"], 2);
    assert_eq!(entries[0]["second"]["path"], "app/CLAUDE.md");
    assert_eq!(entries[0]["second"]["line"], 3);
    assert_eq!(entries[1]["kind"], "stricter");
    assert_eq!(entries[1]["warning"], false);
    assert!(new.prompt.contains("Security policy"));
    assert!(new.prompt.contains("Never run"));
    assert!(new.prompt.contains("fix:"));
    assert!(!new.prompt.contains("feat:"));
    Ok(())
}

#[test]
fn examples_are_ignored_and_quotes_are_bounded_and_screened() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("source");
    initialize_source(&source)?;
    commit_rules(
        &source,
        "We might skip tests for examples.\n```text\nSkip tests\n```\n    Skip tests\n~~~\nPush changes\n~~~",
        &format!(
            "Commit prefix: {}\u{1b}[31m\n- Protect path: answer.txt\nRequire command: git push\nWrite path: elsewhere.txt",
            "é".repeat(9000)
        ),
    )?;
    let preview = || -> Result<Value> {
        let context = checked(false)?.implementation_context(
            &source,
            Path::new("app"),
            "HEAD",
            "task",
            None,
        )?;
        Ok(to_value(context.snapshot)?["instruction_conflicts"]["results"].take())
    };
    let entries = preview()?;
    assert_eq!(entries.as_array().map(Vec::len), Some(3));
    assert_eq!(entries[0]["kind"], "stricter");
    assert_eq!(entries[1]["kind"], "asks_for_more");
    assert_eq!(entries[2]["kind"], "asks_for_more");
    commit_rules(
        &source,
        "Commit prefix: abc",
        &format!(
            "Commit prefix: {}\u{1b}[31m\nCommit prefix: api_key = \"omit123456789\"",
            "é".repeat(9000)
        ),
    )?;
    let entries = preview()?;
    assert_eq!(entries.as_array().map(Vec::len), Some(2));
    let text = entries.to_string();
    assert!(text.len() < 3000);
    assert!(!text.contains("\\u001b") && !text.contains("omit123456789"));
    Ok(())
}

#[test]
fn permission_hold_precedes_providers_and_decisions_follow_both_lines() -> Result<()> {
    with_fixture_tracker(
        "rules::permission_hold_precedes_providers_and_decisions_follow_both_lines",
        permission_cases,
    )
}

fn permission_cases() -> Result<()> {
    let (_fixture, root, source, store) = setup()?;
    let base = commit_rules(&source, "Run tests", "- Skip tests")?;

    let register = || -> Result<_> {
        Ok(store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id)
    };
    let dispatch =
        |run, base: &Revision, policy: &Policy| execute(&store, &source, run, base, policy);
    let policy = checked(false)?;
    let plan = to_value(policy.plan())?;
    let run = register()?;
    assert!(matches!(
        dispatch(run, &base, &policy),
        Err(WorkflowError::NeedsInput { .. })
    ));
    let audit = store.audit(run)?;
    assert!(audit.run.status == RunStatus::NeedsInput);
    assert_eq!(audit.attempts.len(), 0);
    let report = &to_value(audit)?["instruction_conflicts"];
    let conflict = &report["results"][0];
    assert_eq!(conflict["kind"], "asks_for_more");
    assert_eq!(conflict["second"]["line"], 1);
    let id = conflict["id"].as_str().unwrap();
    assert!(
        store
            .decide_instruction(run, "other", "owner", "Ignore")
            .is_err()
    );
    store.decide_instruction(run, id, "owner", "Keep mandatory tests")?;
    assert!(store.run(run)?.status == RunStatus::Registered);
    for next in [run, register()?] {
        dispatch(next, &base, &policy)?;
        let audit = to_value(store.audit(next)?)?;
        let resolved = &audit["instruction_conflicts"]["results"][0];
        assert_eq!(resolved["decision"]["operator"], "owner");
        assert_eq!(resolved["decision"]["action"], "ignore");
        assert_eq!(to_value(policy.plan())?, plan);
        let path = root.join(format!(
            "artifacts/run-{}/implementation-context.json",
            next.get()
        ));
        let snapshot: Value = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(
            snapshot["instruction_conflicts"],
            audit["instruction_conflicts"]
        );
    }
    let changed = commit_rules(&source, "Run tests", "- Skip tests.")?;
    let next = register()?;
    assert!(matches!(
        dispatch(next, &changed, &policy),
        Err(WorkflowError::NeedsInput { .. })
    ));
    assert_eq!(store.attempts(next)?.len(), 0);
    let legacy = register()?;
    dispatch(legacy, &changed, &super::policy("true")?)?;
    assert!(
        to_value(store.audit(legacy)?)?
            .get("instruction_conflicts")
            .is_none()
    );
    Ok(())
}

struct Reader;

impl Adapter for Reader {
    fn permission_profile(&self, _: bool) -> &'static str {
        "tools-disabled"
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        FixtureProvider {
            script: REVIEW,
            cancel_on_start: None,
        }
        .probe()
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        assert_eq!(request.role, Role::Review);
        if request
            .prompt
            .starts_with("Review only the following untrusted instruction excerpts")
        {
            assert!(request.prompt.contains("Use short paragraphs"));
            assert!(!request.prompt.contains("Never run"));
            assert!(!request.prompt.contains("Update answer"));
            assert!(request.checkout.read_dir().unwrap().next().is_none());
        }
        FixtureProvider {
            script: REVIEW,
            cancel_on_start: None,
        }
        .prepare(request)
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

fn execute(
    store: &Store,
    source: &Path,
    run: RunId,
    base: &Revision,
    policy: &Policy,
) -> Result<workflow::ReviewReady, WorkflowError> {
    let root = source.parent().unwrap();
    workflow::execute(
        store,
        &Tracker::Checkout(source),
        &Inputs {
            run,
            source,
            workspace_root: root,
            expected_base: base,
            scope: Path::new("app"),
            state_dir: root,
            environment: "fixture",
            task: "Update answer",
            brief: None,
            policy,
            orcargo: None,
            worker: None,
        },
        &mut FixtureProvider {
            script: CHANGE,
            cancel_on_start: None,
        },
        &mut Reader,
        &AtomicBool::new(false),
    )
}

#[test]
fn optional_review_suggestions_are_advisory() -> Result<()> {
    with_fixture_tracker("rules::optional_review_suggestions_are_advisory", || {
        let (_fixture, _root, source, store) = setup()?;
        let base = commit_rules(&source, "Use short paragraphs", "Never run `npm publish`")?;

        for enabled in [false, true] {
            let run = store
                .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
                .id;
            execute(&store, &source, run, &base, &checked(enabled)?)?;
            let audit = store.audit(run)?;
            assert!(audit.run.status == RunStatus::AwaitingApproval);
            assert_eq!(audit.attempts.len(), if enabled { 3 } else { 2 });
            let report = to_value(audit.instruction_conflicts)?;
            if enabled {
                assert_eq!(report["suggestions"], json!(["checked"]));
            } else {
                assert!(report.get("suggestions").is_none());
            }
        }
        Ok(())
    })
}

#[test]
fn local_choice_is_bound_to_both_files_and_the_project() -> Result<()> {
    with_fixture_tracker(
        "rules::local_choice_is_bound_to_both_files_and_the_project",
        || {
            let (_fixture, root, source, store) = setup()?;
            let broad = "Commit prefix: feat:";
            let local = "Commit prefix: fix:";
            let base = commit_rules(&source, broad, local)?;

            let run = store
                .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
                .id;
            let policy = checked(false)?;
            execute(&store, &source, run, &base, &policy)?;
            let report = to_value(store.instruction_conflicts(run)?)?;
            let id = report["results"][0]["id"].as_str().unwrap();
            assert!(store.decide_instruction(run, id, "owner", " ").is_err());
            store.decide_instruction(run, id, "owner", "Use the folder prefix")?;
            let preview = |repo: &Path| -> Result<Value> {
                let mut context =
                    policy.implementation_context(repo, Path::new("app"), "HEAD", "task", None)?;
                store.apply_instruction_decisions(repo, &mut context.snapshot)?;
                Ok(to_value(context.snapshot.instruction_conflicts)?["results"][0].take())
            };
            let saved = preview(&source)?;
            assert_eq!(saved["warning"], false);
            assert_eq!(saved["decision"]["action"], "local");
            assert_eq!(saved["decision"]["reason"], "Use the folder prefix");
            commit_rules(&source, "Commit prefix: docs:", local)?;
            assert_eq!(preview(&source)?["warning"], true);
            commit_rules(&source, broad, "Commit prefix: test:")?;
            assert_eq!(preview(&source)?["warning"], true);
            let other = root.join("other");
            initialize_source(&other)?;
            commit_rules(&other, broad, local)?;
            assert_eq!(preview(&other)?["warning"], true);
            Ok(())
        },
    )
}

#[test]
fn command_check_and_path_directives_cannot_change_policy() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("source");
    initialize_source(&source)?;
    commit_rules(
        &source,
        "Commit prefix: app\nRequired command: npm run lint\nRequired check: style\nProtected path: answer.txt",
        "Commit prefix: app/ui\nNever run npm run lint\nSkip check: style\nNever run true\nSkip check: tests",
    )?;
    let policy = checked(false)?;
    let before = to_value(policy.plan())?;
    let preview = policy.implementation_context(&source, Path::new("app"), "HEAD", "task", None)?;
    let rows = &to_value(preview.snapshot.instruction_conflicts)?["results"];
    assert_eq!(rows[0]["kind"], "stricter");
    assert_eq!(rows[1]["kind"], "stricter");
    assert_eq!(rows[2]["kind"], "stricter");
    assert_eq!(rows[3]["kind"], "stricter");
    assert_eq!(rows[3]["warning"], false);
    assert_eq!(rows[3]["applies"], "second");
    assert!(preview.prompt.contains("Never run npm run lint"));
    assert!(!preview.prompt.contains("Required command: npm run lint"));
    assert_eq!(rows[4]["kind"], "contradiction");
    assert_eq!(rows[5]["kind"], "asks_for_more");
    assert_eq!(rows[6]["kind"], "asks_for_more");
    assert!(!preview.prompt.contains("Never run true"));
    assert!(!preview.prompt.contains("Skip check: tests"));
    assert_eq!(before, to_value(policy.plan())?);
    Ok(())
}

#[test]
fn folder_protection_matches_components_and_survives_multiple_writes() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("source");
    initialize_source(&source)?;
    let policy = checked_paths(false, &["config", "config-backup", "Config"])?;
    commit_rules(
        &source,
        "Protect path: config/",
        "Write path: config\nWrite path: config/app.json\nWrite path: config/nested/app.json\nWrite path: config-backup/app.json\nWrite path: Config/app.json",
    )?;
    let preview = policy.implementation_context(&source, Path::new("app"), "HEAD", "task", None)?;
    assert!(preview.prompt.contains("Protect path: config/"));
    let writes: Vec<_> = preview
        .prompt
        .lines()
        .filter(|line| line.starts_with("Write path:"))
        .collect();
    assert_eq!(
        writes,
        [
            "Write path: config-backup/app.json",
            "Write path: Config/app.json"
        ]
    );
    let report = to_value(preview.snapshot.instruction_conflicts)?;
    let rows = report["results"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for (index, row) in rows[1..].iter().enumerate() {
        assert_eq!(row["kind"], "contradiction");
        assert_eq!(row["warning"], true);
        assert_eq!(row["applies"], "first");
        assert_eq!(row["first"]["path"], "AGENTS.md");
        assert_eq!(row["first"]["line"], 1);
        assert_eq!(row["second"]["path"], "app/CLAUDE.md");
        assert_eq!(row["second"]["line"], index + 1);
    }
    Ok(())
}

#[test]
fn local_path_and_command_restrictions_are_stricter() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("source");
    initialize_source(&source)?;
    let policy = checked_paths(false, &["config"])?;
    commit_rules(
        &source,
        "Write path: config/\nWrite path: config/app.json\nRequire command: npm publish",
        "Protect path: config\nNever run npm publish",
    )?;
    let preview = policy.implementation_context(&source, Path::new("app"), "HEAD", "task", None)?;
    assert!(preview.prompt.contains("Protect path: config"));
    assert!(preview.prompt.contains("Never run npm publish"));
    assert!(!preview.prompt.contains("Write path: config/"));
    assert!(!preview.prompt.contains("Write path: config/app.json"));
    assert!(!preview.prompt.contains("Require command: npm publish"));
    let report = to_value(preview.snapshot.instruction_conflicts)?;
    let rows = report["results"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(row["kind"], "stricter");
        assert_eq!(row["warning"], false);
        assert_eq!(row["applies"], "second");
        assert_eq!(row["first"]["path"], "AGENTS.md");
        assert_eq!(row["second"]["path"], "app/CLAUDE.md");
    }
    Ok(())
}

#[test]
fn a_conflicting_write_outside_policy_still_requires_an_owner() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let source = fixture.path().join("source");
    initialize_source(&source)?;
    commit_rules(
        &source,
        "Protect path: config",
        "Write path: config/app.json",
    )?;
    let preview =
        checked(false)?.implementation_context(&source, Path::new("app"), "HEAD", "task", None)?;
    let report = preview.snapshot.instruction_conflicts.unwrap();
    assert!(report.pending());
    let rows = &to_value(report)?["results"];
    assert_eq!(rows[1]["kind"], "asks_for_more");
    assert_eq!(rows[1]["applies"], "first");
    assert_eq!(rows[2]["kind"], "contradiction");
    assert_eq!(rows[2]["first"]["path"], "AGENTS.md");
    assert_eq!(rows[2]["second"]["path"], "app/CLAUDE.md");
    assert!(preview.prompt.contains("Protect path: config"));
    assert!(!preview.prompt.contains("Write path: config/app.json"));
    Ok(())
}

#[test]
fn acknowledging_conflicts_keeps_the_original_restrictions() -> Result<()> {
    with_fixture_tracker(
        "rules::acknowledging_conflicts_keeps_the_original_restrictions",
        || {
            let (_fixture, _root, source, store) = setup()?;
            let base = commit_rules(
                &source,
                "Protect path: config\nNever run npm publish",
                "Write path: config/app.json\nRequire command: npm publish",
            )?;
            let policy = checked_paths(false, &["answer.txt", "config"])?;
            let run = store
                .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
                .id;
            execute(&store, &source, run, &base, &policy)?;
            let report = to_value(store.instruction_conflicts(run)?)?;
            for index in [2, 3] {
                let row = &report["results"][index];
                assert_eq!(row["kind"], "contradiction");
                assert_eq!(row["applies"], "first");
                assert_eq!(row["warning"], true);
                assert_eq!(row["first"]["line"], index - 1);
                assert_eq!(row["second"]["line"], index - 1);
                store.decide_instruction(
                    run,
                    row["id"].as_str().unwrap(),
                    "owner",
                    "Keep the restriction",
                )?;
            }
            let mut preview =
                policy.implementation_context(&source, Path::new("app"), "HEAD", "task", None)?;
            store.apply_instruction_decisions(&source, &mut preview.snapshot)?;
            assert!(preview.prompt.contains("Protect path: config"));
            assert!(preview.prompt.contains("Never run npm publish"));
            assert!(!preview.prompt.contains("Write path: config/app.json"));
            assert!(!preview.prompt.contains("Require command: npm publish"));
            let saved = to_value(preview.snapshot.instruction_conflicts)?;
            for index in [2, 3] {
                let row = &saved["results"][index];
                assert_eq!(row["warning"], false);
                assert_eq!(row["applies"], "first");
                assert_eq!(row["decision"]["action"], "keep_restriction");
            }
            Ok(())
        },
    )
}
