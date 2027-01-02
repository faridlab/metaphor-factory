use super::*;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

struct Case {
    repo: tempfile::TempDir,
    state: tempfile::TempDir,
    store: Store,
    checkout: Worktree,
    changes: Changes,
    dependencies: String,
    policy: Policy,
    run: RunId,
    reviewer: OfflineReviewer,
}

impl Case {
    fn new(count: usize, named: bool) -> anyhow::Result<Self> {
        let (repo, _) = fixture()?;
        git::output(repo.path(), &["config", "user.name", "Fixture"])?;
        git::output(
            repo.path(),
            &["config", "user.email", "test@example.invalid"],
        )?;
        let state = tempfile::tempdir()?;
        let root = state.path();
        let store = Store::open_for_write(&root.join("state.sqlite3"))?;
        let (run, checkout, changes) = large_change(&store, repo.path(), root, 1, count)?;
        store.connection.execute(
            "INSERT INTO run_acceptance(run_id,source,criteria) VALUES (?1,?2,?3)",
            (run.get(), r#""Shared""#, r#"{"ac-one":"Return rows"}"#),
        )?;
        let mut rows = vec![
            json!([{"id":"ac-one","evidence":{"kind":"code","file":"src/settings.py","line":1}}]);
            16
        ];
        rows[0][0]["evidence"]["file"] = json!("src/invoice_batch.py");
        Ok(Self {
            repo,
            state,
            store,
            checkout,
            changes,
            dependencies: "new direct dependency example@1.0.0".into(),
            run,
            policy: criteria_policy(named)?,
            reviewer: OfflineReviewer {
                rows,
                ..Default::default()
            },
        })
    }

    fn root(&self) -> PathBuf {
        self.state.path().join("artifacts/run-1")
    }

    fn with_round<T>(
        &mut self,
        limits: Value,
        exercise: impl FnOnce(
            &Round<'_>,
            &mut OfflineReviewer,
            &Changes,
            GateRecord,
        ) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let root = self.state.path();
        let store = Store::open_for_write(&root.join("state.sqlite3"))?
            .with_limits(serde_json::from_value(limits)?);
        let _lease = store.lock_workflow(self.run)?;
        let input = Inputs {
            run: self.run,
            source: self.repo.path(),
            workspace_root: root,
            expected_base: &self.changes.base,
            scope: Path::new("."),
            state_dir: root,
            environment: "fixture",
            task: "Return rows",
            brief: None,
            policy: &self.policy,
            orcargo: None,
            worker: None,
        };
        let artifacts = Path::new("artifacts/run-1");
        let round = Round {
            proposal: None,
            slot: None,
            store: &store,
            input: &input,
            checkout: &self.checkout,
            cancel: &AtomicBool::new(false),
            verify_claim: &|| Ok(()),
            number: None,
            history: review_repair::History::default(),
            artifacts,
        };
        let dir = self.root();
        if dir.exists() {
            resume::prepare_artifacts(&dir, &resume::Progress::initial(&round, String::new())?)?;
        } else {
            fs::create_dir_all(&dir)?;
        }
        let gate: GateRecord =
            serde_json::from_value(json!({"name":"fixture","environment":"fixture",
            "revision":self.changes.tested,"outcome":"passed","exit_code":0}))?;
        exercise(&round, &mut self.reviewer, &self.changes, gate)
    }

    fn review(&mut self, limits: Value) -> anyhow::Result<Result<Findings, WorkflowError>> {
        let dependencies = self.dependencies.clone();
        self.with_round(limits, |round, reviewer, changes, gate| {
            let evidence = gate.evidence(round.artifacts.join("gate.json"));
            Ok(round
                .review(
                    (
                        changes,
                        &dependencies,
                        None,
                        crate::health::Job::start(round.checkout.path(), changes),
                    ),
                    reviewer,
                    &[gate],
                    vec![evidence],
                    &round.checkout.patch(&changes.tested)?,
                    (r#"{"changed_files":[],"gates_run":[]}"#, None),
                )
                .map(|(ready, _)| ready.review))
        })
    }

    fn history(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string(&self.store.audit(self.run)?)?)
    }
}

#[test]
fn resumed_groups_restore_reads_and_only_pay_for_missing_calls() -> anyhow::Result<()> {
    for (named, limit, calls) in [(false, 1, 4), (true, 1, 8), (false, 3, 4)] {
        let mut case = Case::new(6, named)?;
        assert!(matches!(
            case.review(json!({"run":{"sessions":1,"attempts":limit}}))?,
            Err(WorkflowError::Store(StoreError::Limit(_)))
        ));
        assert_eq!(case.store.attempts(case.run)?.len(), limit);
        // Admission follows preparation. Drop the prepared but unpaid prompt.
        case.reviewer.prompts.borrow_mut().truncate(limit);
        let review = case.review(json!({"run":{"attempts":calls}}))??;
        assert!(!review.blocks_approval());
        let saved: Value =
            serde_json::from_slice(&fs::read(case.root().join("review-files.json"))?)?;
        assert_eq!(
            saved["attempts"][0],
            json!({"attempt":1,"opened":["src/invoice_batch.py"]})
        );
        assert_eq!(case.store.attempts(case.run)?.len(), calls);
        assert_eq!(case.history()?.matches("review_pass_reused").count(), limit);
        if !named {
            verify_groups(&case.store, case.run, &case.reviewer, &case.root())?;
        }
        if limit == 3 {
            case.review(json!({}))??;
            assert_eq!(case.store.attempts(case.run)?.len(), calls * 2);
            assert!(!case.history()?.contains("review_pass_discarded"));
        }
    }
    Ok(())
}

#[test]
fn a_batch_keeps_the_last_name_when_the_first_fails() -> anyhow::Result<()> {
    for (count, total) in [(1, 3), (4, 7)] {
        let mut case = Case::new(count, true)?;
        case.reviewer.fail_on = 1;
        assert!(case.review(json!({}))?.is_err());
        assert!(case.root().join("review-pass-2.json").exists());
        case.review(json!({}))??;
        assert_eq!(case.reviewer.prompts.borrow().len(), total);
        assert_eq!(case.history()?.matches("review_pass_reused").count(), 1);
        let receipt: i64 =
            case.store
                .connection
                .query_row("SELECT attempt_id FROM reviews", [], |r| r.get(0))?;
        assert_eq!(receipt, case.store.attempts(case.run)?.last().unwrap().id);
    }
    Ok(())
}

#[test]
fn failed_synthesis_and_settling_need_a_fresh_final_receipt() -> anyhow::Result<()> {
    // A large assessment can force groups while leaving room for the judge's patch.
    for (files, fail_on, paid, reused, stored) in
        [(4, 3, 4, 2, 2), (2, 4, 5, 2, 2), (1, 3, 4, 1, 3)]
    {
        let mut case = Case::new(files, files == 1)?;
        if files == 2 {
            case.dependencies = "review this dependency ".repeat(3000);
        }
        if files != 4 {
            case.policy.document.remediation.settle_calls = 1;
            case.policy.document.review.blocking_severity = crate::review::Severity::Minor;
            case.reviewer.minor = true;
        }
        case.reviewer.fail_on = fail_on;
        assert!(matches!(
            case.review(json!({}))?,
            Err(WorkflowError::Store(StoreError::Execution(_)))
        ));
        case.review(json!({}))??;
        assert_eq!(case.reviewer.prompts.borrow().len(), paid);
        let audit = case.history()?;
        assert_eq!(audit.matches("review_pass_reused").count(), reused);
        assert_eq!(audit.matches("review_pass_stored").count(), stored);
    }
    Ok(())
}

fn alter(case: &Case, kind: &str, attempt: usize) -> anyhow::Result<()> {
    let path = case.root().join(format!("review-pass-{attempt}.json"));
    let db = &case.store.connection;
    let bytes = fs::read(&path)?;
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    let mut record: Value = serde_json::from_slice(&bytes)?;
    assert!(record.get("session").is_none());
    match kind {
        "missing" => fs::remove_file(path)?,
        "symlink" => {
            let other = case.state.path().join("other");
            fs::rename(&path, &other)?;
            symlink(other, path)?;
        }
        "no event" => {
            db.execute(
                "DELETE FROM attempt_events WHERE name='review_pass_stored' AND attempt_id=?1",
                [i64::try_from(attempt)?],
            )?;
        }
        "truncated" => fs::write(path, b"{")?,
        "bytes" => fs::write(path, [bytes.as_slice(), b" "].concat())?,
        _ => {
            match kind {
                "blob" => record["opened"][0]["git_blob"] = json!("wrong"),
                "model" => record["provider"]["model"] = json!("other"),
                "provider" => record["provider"]["account"] = json!("other"),
                "prompt" => record["prompt"] = json!("other"),
                "run" | "attempt" => record[kind] = json!(999),
                _ => unreachable!(),
            }
            let changed = serde_json::to_vec(&record)?;
            fs::write(path, &changed)?;
            db.execute(
                "UPDATE event_details SET summary=json_set(summary,'$.sha256',?1)
              WHERE event_id IN (SELECT id FROM attempt_events WHERE name='review_pass_stored' AND attempt_id=?2)",
                (digest(&changed),i64::try_from(attempt)?),
            )?;
        }
    }
    Ok(())
}

#[test]
fn incomplete_damaged_or_mismatched_passes_are_paid_again() -> anyhow::Result<()> {
    let mut case = Case::new(1, true)?;
    let mut paid = 1;
    let limit = |attempts: usize| json!({"run":{"sessions":1,"attempts":attempts}});
    assert!(case.review(limit(paid))?.is_err());
    for kind in [
        "missing",
        "symlink",
        "no event",
        "truncated",
        "bytes",
        "run",
        "attempt",
        "blob",
        "model",
        "provider",
        "prompt",
        "policy",
    ] {
        case.reviewer.prompts.borrow_mut().truncate(paid);
        if kind == "policy" {
            case.policy.digest = digest(b"different");
        } else {
            alter(&case, kind, paid)?;
        }
        paid += 1;
        assert!(matches!(
            case.review(limit(paid))?,
            Err(WorkflowError::Store(StoreError::Limit(_)))
        ));
        assert_eq!(case.store.attempts(case.run)?.len(), paid, "{kind}");
        let history = case.history()?;
        assert!(!history.contains("review_pass_reused"), "{kind}");
        if kind != "no event" {
            let reason = match kind {
                "model" | "provider" => "provider changed",
                "policy" => "policy changed",
                "prompt" => "prompt changed",
                _ => "record missing or damaged",
            };
            let events = case.store.audit(case.run)?.review_pass_events;
            let discarded = events
                .iter()
                .rev()
                .find(|e| e["name"] == "review_pass_discarded")
                .unwrap();
            assert_eq!(discarded["attempt"], paid - 1, "{kind}");
            assert_eq!(discarded["reason"], reason, "{kind}");
        }
    }
    case.review(json!({}))??;
    assert_eq!(case.store.attempts(case.run)?.len(), paid + 1);
    Ok(())
}

#[test]
fn refused_proof_is_not_retried_and_plain_reviews_have_no_pass_records() -> anyhow::Result<()> {
    for named in [true, false] {
        let mut case = Case::new(1, named)?;
        if named {
            case.reviewer.rows[0][0]["evidence"]["file"] = json!("src/settings.py");
            assert!(case.review(json!({}))?.is_err());
            assert!(case.history()?.contains("review refused"));
        }
        case.review(json!({}))??;
        assert_eq!(
            case.store.attempts(case.run)?.len(),
            if named { 4 } else { 1 }
        );
        if !named {
            assert!(!case.history()?.contains("review_pass"));
            assert!(
                !case
                    .store
                    .events_after(case.run, 0)?
                    .iter()
                    .any(|e| e.name.starts_with("review_pass"))
            );
            assert!(!case.root().join("review-pass-1.json").exists());
            assert!(!case.reviewer.prompts.borrow()[0].contains("Review this file group"));
        }
    }
    Ok(())
}

#[test]
fn pass_digest_ignores_only_the_timing_dependent_note() {
    let hash = super::super::review_saved::prompt_digest;
    let with = hash("focus\n", "prompthealthteam", &(6..12));
    assert_eq!(with, hash("focus\n", "promptteam", &(6..6)));
    assert_ne!(with, hash("focus\n", "prompt", &(6..6)));
    assert_ne!(with, hash("other\n", "promptteam", &(6..6)));
}

#[test]
fn a_late_health_note_does_not_repeat_the_first_group() -> anyhow::Result<()> {
    let mut case = Case::new(4, false)?;
    for early in [true, false] {
        let cap = if early { 1 } else { 3 };
        case.with_round(
            json!({"run":{"attempts":cap}}),
            |round, reviewer, changes, gate| {
                let (version, source, provider) = round.input.policy.handoff_providers();
                let handoff = Handoff::try_from(Draft {
                    version,
                    run_id: round.input.run.get(),
                    source,
                    reviewer: provider,
                    base: changes.base.clone(),
                    tested: changes.tested.clone(),
                    environment: "fixture".into(),
                    changed_files: changes.files.clone(),
                    evidence: vec![gate.evidence(round.artifacts.join("gate.json"))],
                    remaining_work: Vec::new(),
                    assumptions: Vec::new(),
                })?;
                let note = json!({"added":["long function"]});
                let plan = review_passes::Plan {
                    team: None,
                    handoff: &handoff,
                    health: early.then_some(&note),
                    gates: &[gate],
                    patch: &round.checkout.patch(&changes.tested)?,
                };
                let (mut context, offset) = round.prepare_review(changes, "check the change")?;
                let result = round.normal_passes(
                    reviewer,
                    &mut context,
                    offset,
                    &plan,
                    &mut check_changes::Assessment::default(),
                );
                if early {
                    assert!(matches!(
                        result,
                        Err(WorkflowError::Store(StoreError::Limit(_)))
                    ));
                    reviewer.prompts.borrow_mut().truncate(1);
                } else {
                    result?;
                }
                Ok(())
            },
        )?;
    }
    let prompts = case.reviewer.prompts.borrow();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[0].contains("Advisory health additions"));
    assert!(!prompts[1].contains("Advisory health additions"));
    assert!(case.history()?.contains("review_pass_reused"));
    Ok(())
}

#[test]
fn incomplete_storage_does_not_lose_a_valid_review() -> anyhow::Result<()> {
    let mut case = Case::new(1, true)?;
    // The first file cannot be created. The second event cannot be inserted.
    fs::create_dir_all(case.root().join("review-pass-1.json"))?;
    case.store.connection.execute_batch(
        "CREATE TRIGGER skip_pass BEFORE INSERT ON attempt_events
         WHEN NEW.name='review_pass_stored' BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    case.review(json!({}))??;
    assert_eq!(case.store.attempts(case.run)?.len(), 2);
    assert!(!case.history()?.contains("review_pass_events"));
    assert!(!case.root().join("review-pass-2.json").exists());
    Ok(())
}
