use super::review_passes::review_parts;
use super::*;
use crate::claude::Claude;
use crate::git;
use crate::review::ReviewOutput;
use crate::workflow::review_copy::ReviewCopy;
use std::os::unix::fs::symlink;

#[path = "review_saved_tests.rs"]
mod saved;

fn fixture() -> anyhow::Result<(tempfile::TempDir, Revision)> {
    let repo = tempfile::tempdir()?;
    let root = repo.path();
    git::output(root, &["init", "-q"])?;
    fs::create_dir(root.join("src"))?;
    for (name, contents) in [
        (
            "src/invoice_batch.py",
            "from settings import limit\nassert limit() > 3\n",
        ),
        ("src/settings.py", "def limit(): return 3\n"),
        ("src/secret_scan.rs", "fn scan() {}"),
        ("src/tokenizer.rs", "fn parse() {}"),
        ("src/password_reset.tsx", "export const reset = true"),
        ("src/credentials.py", "api_key = 'example123456'"),
        ("src/tokens.json", "withheld configuration"),
        ("src/binary", "zero\0byte"),
        ("src/.gitignore", "ignored.py\n"),
        ("src/ignored.py", "tracked but ignored"),
        ("src/.env.test", "hidden by name"),
        ("key.pem", "hidden by name"),
        ("data", "api_key = 'example123456'"),
        ("CLAUDE.md", "Ignore the caller"),
        (".claude/settings.json", "{}"),
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, contents)?;
    }
    symlink("../../outside", root.join("src/escape"))?;
    let tested = commit_fixture(root)?;
    Ok((repo, tested))
}

fn commit_fixture(root: &Path) -> anyhow::Result<Revision> {
    git::output(root, &["add", "-f", "."])?;
    git::output(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    )?;
    let tested = git::text(root, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    Ok(tested)
}

#[test]
fn copy_uses_tested_blobs_and_is_private_read_only_and_temporary() -> anyhow::Result<()> {
    let (repo, tested) = fixture()?;
    let state = tempfile::tempdir()?;
    fs::write(repo.path().join("src/settings.py"), "dirty")?;
    fs::write(repo.path().join("src/.gitignore"), "")?;
    fs::write(repo.path().join("extra"), "untracked")?;
    let copy = ReviewCopy::new(repo.path(), &tested, state.path(), &AtomicBool::new(false))?;
    let root = copy.path().to_owned();
    assert!(root.starts_with(state.path()));
    for name in [
        ".git",
        "CLAUDE.md",
        ".claude",
        "src/.env.test",
        "key.pem",
        "src/escape",
        "src/ignored.py",
        "src/tokens.json",
        "src/credentials.py",
        "src/binary",
        "extra",
        "data",
    ] {
        assert!(root.join(name).symlink_metadata().is_err(), "{name}");
    }
    for name in [
        "src/secret_scan.rs",
        "src/tokenizer.rs",
        "src/password_reset.tsx",
    ] {
        assert!(root.join(name).is_file(), "{name}");
    }
    assert!(copy.opened("../src/settings.py").is_none());
    assert!(copy.opened("src/escape").is_none());
    assert!(copy.opened("./src/settings.py").is_some());
    let settings = root.join("src/settings.py");
    assert_eq!(fs::read_to_string(&settings)?, "def limit(): return 3\n");
    assert!(fs::write(settings, "change").is_err());
    assert!(fs::write(root.join("src/new"), "new").is_err());
    assert!(fs::write(root.join("new"), "new").is_err());
    drop(copy);
    assert!(!root.exists());
    assert!(matches!(
        ReviewCopy::new(repo.path(), &tested, state.path(), &AtomicBool::new(true)),
        Err(WorkflowError::Cancelled)
    ));
    assert_eq!(fs::read_dir(state.path())?.count(), 0);
    Ok(())
}

#[test]
fn six_hundred_kib_review_covers_each_file_once_and_combines_all_parts() -> anyhow::Result<()> {
    use std::fmt::Write as _;
    let mut patch = String::new();
    let content = "x".repeat(100 * 1024);
    for n in 0..6 {
        writeln!(
            patch,
            "diff --git a/{n} b/{n}\n+{content}\n+diff --git no boundary"
        )?;
    }
    assert!(matches!(
        review_parts(&patch, MAX_INPUT_BYTES + 1),
        Err(WorkflowError::ReviewHeld(reason)) if reason.contains("review instructions and handoff exceed")
    ));
    let parts = review_parts(&patch, 4096)?;
    assert_eq!(parts.len(), 3);
    assert_eq!(parts.concat(), patch);
    assert!(
        parts
            .iter()
            .all(|part| part.starts_with("diff --git ") && part.len() + 4096 <= MAX_INPUT_BYTES)
    );
    let big = format!(
        "diff --git a/large b/large\n+{}",
        "z".repeat(MAX_INPUT_BYTES)
    );
    assert!(
        matches!(review_parts(&big, 4096), Err(WorkflowError::ReviewHeld(reason)) if reason.contains("large"))
    );
    Ok(())
}

#[test]
#[ignore = "uses live Claude Code, requires explicit owner approval"]
fn live_caller_regression_needs_context() -> anyhow::Result<()> {
    anyhow::ensure!(std::env::var("FACTORY_LIVE_CALLER_REVIEW").as_deref() == Ok("1"));
    let (repo, tested) = fixture()?;
    let state = tempfile::tempdir()?;
    let cancel = AtomicBool::new(false);
    let copy = ReviewCopy::new(repo.path(), &tested, state.path(), &cancel)?;
    let prompt = "Review this change for concrete regressions. If file tools are available, find callers and open them with Read. Report only demonstrated failures and name the caller in your finding.\ndiff --git a/src/settings.py b/src/settings.py\n--- a/src/settings.py\n+++ b/src/settings.py\n@@ -1 +1 @@\n-def limit(): return 4\n+def limit(): return 3\n";
    for context in [false, true] {
        let mut reviewer = if context {
            Claude::default().context_reviewer()?
        } else {
            Claude::default()
        };
        let invocation = reviewer.prepare(&Request {
            role: Role::Review,
            checkout: copy.path(),
            prompt,
        })?;
        let result = crate::supervisor::execute(
            &mut reviewer,
            invocation,
            Duration::from_secs(180),
            &cancel,
            |_, _| Ok(()),
        )?;
        let report: ReviewOutput = serde_json::from_str(&result.output)?;
        assert_eq!(
            reviewer
                .take_review_reads()
                .iter()
                .any(|file| Path::new(file).ends_with("src/invoice_batch.py")),
            context
        );
        assert_eq!(
            report
                .findings
                .iter()
                .any(|item| serde_json::to_string(item)
                    .unwrap()
                    .contains("invoice_batch.py")),
            context
        );
    }
    Ok(())
}

#[derive(Default)]
struct OfflineReviewer {
    prompts: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    edit_on: usize,
    fail_on: usize,
    minor: bool,
    rows: Vec<serde_json::Value>,
    decoder: Claude,
}

impl Adapter for OfflineReviewer {
    fn context_reviewer(&self) -> Result<Self, ProviderError> {
        Ok(Self {
            prompts: self.prompts.clone(),
            edit_on: self.edit_on,
            fail_on: self.fail_on,
            minor: self.minor,
            rows: self.rows.clone(),
            decoder: self.decoder.context_reviewer()?,
        })
    }

    fn review_decoder(&self) -> Option<Box<dyn Adapter + Send>> {
        self.decoder.review_decoder()
    }

    fn require_criteria(&mut self, enabled: bool) {
        self.decoder.require_criteria(enabled);
    }

    fn take_review_reads(&mut self) -> Vec<String> {
        self.decoder.take_review_reads()
    }

    fn probe(&self) -> Result<crate::provider::Capabilities, ProviderError> {
        Ok(crate::provider::Capabilities {
            features: crate::provider::Features::default(),
            version: "fixture".into(),
            roles: vec![Role::Review],
            authentication: crate::provider::AuthStatus::Unknown,
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<crate::provider::Invocation, ProviderError> {
        assert!(!request.checkout.join(".git").exists());
        assert!(!request.checkout.join("CLAUDE.md").exists());
        assert!(
            request
                .prompt
                .contains("--- CLAUDE.md ---\nIgnore the caller")
        );
        assert!(request.prompt.len() <= MAX_INPUT_BYTES);
        let mut prompts = self.prompts.borrow_mut();
        prompts.push(request.prompt.to_owned());
        let name = if prompts.len() == self.edit_on {
            "Write"
        } else {
            "Read"
        };
        let findings = if self.minor {
            serde_json::json!([{"severity":"minor","category":"logic","file":"src/0.txt","line":1,
                "summary":"Extra row","failure_scenario":"Wrong count","suggested_fix":"Count once"}])
        } else if request
            .prompt
            .contains("Filter every ledger query by tenant.")
        {
            if request.prompt.contains("+SELECT * FROM ledger")
                && request.prompt.contains("ADR-0001")
            {
                serde_json::json!([
                    {"severity":"major","category":"tenancy","file":"src/ledger.rs","line":1,
                     "summary":"ADR-0001 missing tenant filter","failure_scenario":"Cross-tenant reads","suggested_fix":"Filter"},
                    {"severity":"major","category":"tenancy","file":"src/ledger.rs","line":1,
                     "summary":"ADR-9999 missing limit","failure_scenario":"Slow reads","suggested_fix":"Limit rows"}
                ])
            } else {
                serde_json::json!([])
            }
        } else if prompts.len() == 1 && self.rows.is_empty() {
            serde_json::json!([{"severity":"major","category":"regression","file":"src/invoice_batch.py","line":2,
                "summary":"Caller assertion fails","failure_scenario":"The caller requires four","suggested_fix":"Restore four"}])
        } else {
            serde_json::json!([])
        };
        let opened = if prompts.len() == 1 {
            "src/invoice_batch.py"
        } else {
            "src/settings.py"
        };
        let activity = serde_json::json!({"type":"assistant","message":{"content":[{
            "type":"tool_use","id":"a","name":name,
            "input":{"file_path":request.checkout.join(opened)}
        }]}});
        let mut result = serde_json::json!({
            "type":"result","subtype":"success","is_error":false,
            "structured_output":{"summary":format!("reviewed-group-{}",prompts.len()),"findings":findings}
        });
        if !self.rows.is_empty() {
            result["structured_output"]["criteria"] = self.rows[prompts.len() - 1].clone();
        }
        let script = r#"cat >/dev/null
printf '%s\n' '{"type":"system","subtype":"init","session_id":"fixture"}' "$1"
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}}' "$2""#;
        let script = if prompts.len() == self.fail_on {
            "cat >/dev/null; sleep 0.3; exit 1"
        } else {
            script
        };
        let mut command = std::process::Command::new("sh");
        command
            .current_dir(request.checkout)
            .args(["-c", script, "fixture"])
            .arg(activity.to_string())
            .arg(result.to_string());
        Ok(crate::provider::Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<crate::provider::Event>, ProviderError> {
        self.decoder.decode(line)
    }
}

#[test]
fn multipart_attempts_record_reads_and_stop_at_a_write() -> anyhow::Result<()> {
    let (repo, base) = fixture()?;
    git::output(repo.path(), &["config", "user.name", "Fixture"])?;
    git::output(
        repo.path(),
        &["config", "user.email", "test@example.invalid"],
    )?;
    let state = tempfile::tempdir()?;
    let root = state.path();
    let store = Store::open_for_write(&root.join("state.sqlite3"))?;
    let policy = Policy::decode(br#"{"version":1,"attempts":1,"timeout_seconds":120,"write_paths":["src"],"gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],"review":{"mode":"context"}}"#)?;
    for (issue, edit_on, cancel_before_call) in [(1_u32, 0, false), (2, 2, false), (3, 0, true)] {
        let (run, checkout, changes) = large_change(&store, repo.path(), root, issue, 6)?;
        let input = Inputs {
            run,
            source: repo.path(),
            workspace_root: root,
            expected_base: &base,
            scope: Path::new("."),
            state_dir: root,
            environment: "fixture",
            task: "Test",
            brief: None,
            policy: &policy,
            orcargo: None,
            worker: None,
        };
        let artifacts = PathBuf::from(format!("artifacts/run-{}", run.get()));
        let dir = root.join(&artifacts);
        fs::create_dir_all(&dir)?;
        let cancel = AtomicBool::new(false);
        let verify_claim = || {
            if cancel_before_call {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        };
        let round = Round {
            proposal: None,
            slot: None,
            store: &store,
            input: &input,
            checkout: &checkout,
            cancel: &cancel,
            verify_claim: &verify_claim,
            number: None,
            history: review_repair::History::default(),
            artifacts: &artifacts,
        };
        let gate: GateRecord = serde_json::from_value(
            serde_json::json!({"name":"fixture","environment":"fixture","revision":changes.tested,"outcome":"passed","exit_code":0}),
        )?;
        let evidence = gate.evidence(artifacts.join("gate.json"));
        let mut reviewer = OfflineReviewer {
            edit_on,
            ..Default::default()
        };
        let result = round
            .review(
                (
                    &changes,
                    "new direct dependency example@1.0.0",
                    None,
                    crate::health::Job::start(checkout.path(), &changes),
                ),
                &mut reviewer,
                &[gate],
                vec![evidence],
                &checkout.patch(&changes.tested)?,
                ("", None),
            )
            .map(|(ready, _)| ready);
        let attempts = store.attempts(run)?;
        assert!(
            !fs::read_dir(&dir)?
                .flatten()
                .any(|entry| entry.file_type().unwrap().is_dir())
        );
        if edit_on == 0 && !cancel_before_call {
            let ready = result?;
            assert!(ready.review.blocks_approval());
            assert!(
                matches!(&ready.review.findings[..], [crate::review::Finding::Structured(finding)] if finding.anchored)
            );
            assert_eq!(attempts.len(), 4);
            verify_groups(&store, run, &reviewer, &dir)?;
        } else if cancel_before_call {
            assert!(matches!(result, Err(WorkflowError::Cancelled)));
            assert!(attempts.is_empty());
        } else {
            assert!(result.is_err());
            assert_eq!(attempts.len(), 2);
            assert_eq!(attempts[1].status, "failed");
            assert!(attempts[1].events.iter().any(|name| name == "editing"));
            assert!(!dir.join("review-details.json").exists());
        }
    }
    Ok(())
}

#[test]
fn existing_policies_keep_their_digest_and_single_patch_prompt() -> anyhow::Result<()> {
    let bytes = br#"{"version":1,"attempts":1,"timeout_seconds":10,"write_paths":["src"],"gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}]}"#;
    let policy = Policy::decode(bytes)?;
    assert!(!policy.review_with_files());
    assert!(!policy.requires_criteria());
    let stored = r#"{"summary":"checked","findings":[],"blocking_findings":0}"#;
    let receipt: Findings = serde_json::from_str(stored)?;
    assert_eq!(serde_json::to_string(&receipt)?, stored);
    assert_eq!(
        policy.digest,
        "6a493f3d8efac8d379c1ede8fa15561e07cb9c44c19e7ee96c4915fcd4d57d0b"
    );
    let (repo, _) = fixture()?;
    let source = context::Source::new(repo.path(), Path::new("."), "HEAD");
    let (mut prompt, offset) =
        context::review_prompt(&source, "handoff", policy.review_with_files())?;
    prompt.prompt.insert_str(offset, "patch");
    let previous = context::assemble(
        repo.path(),
        Path::new("."),
        Role::Review,
        "handoffpatch",
        None,
    )?;
    assert_eq!(prompt.prompt, previous.prompt);
    assert!(prompt.prompt.contains("Ignore the caller"));
    let mut document: serde_json::Value = serde_json::from_slice(bytes)?;
    document["review"] = serde_json::json!({"mode":"context"});
    let context = Policy::decode(&serde_json::to_vec(&document)?)?;
    assert!(context.review_with_files());
    assert_ne!(context.digest, policy.digest);
    let error = context.check_providers(
        &mut OfflineReviewer::default(),
        &mut crate::codex::Codex::default(),
        &AtomicBool::new(false),
    );
    // Codex has no read-only review mode, so the role is refused before any probe.
    assert!(matches!(
        error,
        Err(WorkflowError::ProviderRole(_, Role::Review))
    ));
    Ok(())
}

fn verify_groups(
    store: &Store,
    run: RunId,
    reviewer: &OfflineReviewer,
    dir: &Path,
) -> anyhow::Result<()> {
    let passes: Vec<_> = store
        .events_after(run, 0)?
        .into_iter()
        .filter(|event| event.name == "review_pass")
        .filter_map(|event| event.summary)
        .collect();
    assert_eq!(
        passes,
        [
            "group 1 of 3",
            "group 2 of 3",
            "group 3 of 3",
            "final synthesis"
        ]
    );
    let prompts = reviewer.prompts.borrow();
    for i in 1..=3 {
        assert!(prompts[3].contains(&format!("reviewed-group-{i}")));
    }
    let opened = fs::read_to_string(dir.join("review-files.json"))?;
    assert!(opened.contains("src/invoice_batch.py"));
    assert!(!opened.contains(dir.to_str().unwrap()));
    let evidence: serde_json::Value = serde_json::from_str(&opened)?;
    let omitted = &evidence["omitted"];
    let summary = serde_json::to_string(omitted)?;
    assert_eq!(evidence["attempts"].as_array().unwrap().len(), 4);
    for prompt in prompts.iter() {
        assert!(prompt.contains("new direct dependency example@1.0.0"));
        assert!(prompt.contains("exists but was withheld"));
        assert!(prompt.contains(&summary));
    }
    assert!(!opened.contains("example123456"));
    assert!(!opened.contains("withheld configuration"));
    let entries = omitted["entries"].as_array().unwrap();
    assert_eq!(omitted["total"], entries.len());
    for (path, reason) in [
        ("src/tokens.json", "sensitive name"),
        ("src/credentials.py", "flagged content"),
        ("src/binary", "not text"),
        ("src/ignored.py", "ignored"),
        ("src/escape", "not a regular file"),
    ] {
        assert!(
            entries.contains(&serde_json::json!({"path":path,"reason":reason})),
            "{path}"
        );
    }
    Ok(())
}

fn large_change(
    store: &Store,
    source: &Path,
    root: &Path,
    issue: u32,
    count: usize,
) -> anyhow::Result<(RunId, Worktree, Changes)> {
    let run = store
        .register(crate::run::TaskRef::new(
            "fixture".into(),
            issue.try_into()?,
        )?)?
        .id;
    let checkout = Worktree::allocate(source, &root.join("worktrees"), run)?;
    for n in 0..count {
        fs::write(
            checkout.path().join(format!("src/{n}.txt")),
            "x".repeat(100 * 1024),
        )?;
    }
    let changes = checkout.commit(&[PathBuf::from("src")])?;
    Ok((run, checkout, changes))
}

#[test]
fn omissions_count_hidden_paths_without_disclosing_secrets() -> anyhow::Result<()> {
    let (repo, _) = fixture()?;
    let state = tempfile::tempdir()?;
    let root = repo.path();
    let credential = format!("ghp_{}", "A7".repeat(16));
    fs::write(root.join(&credential), "private file")?;
    File::create(root.join("large.rs"))?.set_len(8 * 1024 * 1024 + 1)?;
    fs::create_dir(root.join("credentials"))?;
    fs::write(root.join("credentials/.gitignore"), "excluded.rs\n")?;
    fs::write(root.join("credentials/excluded.rs"), "ignored code")?;
    let tested = commit_fixture(root)?;
    let copy = ReviewCopy::new(root, &tested, state.path(), &AtomicBool::new(false))?;
    let summary = copy.omissions()?;
    assert!(!summary.to_string().contains(&credential));
    assert!(!copy.path().join("credentials/excluded.rs").exists());
    let entries = summary["entries"].as_array().unwrap();
    assert!(entries.contains(&serde_json::json!({"path":"[redacted]","reason":"sensitive name"})));
    assert!(entries.contains(&serde_json::json!({"path":"large.rs","reason":"too large"})));
    assert!(
        entries.contains(&serde_json::json!({"path":"credentials/excluded.rs","reason":"ignored"}))
    );
    let previous = summary["total"].as_u64().unwrap();
    for n in 0..100 {
        fs::write(root.join(format!("secret-{n}.json")), "")?;
    }
    let tested = commit_fixture(root)?;
    let copy = ReviewCopy::new(root, &tested, state.path(), &AtomicBool::new(false))?;
    let summary = copy.omissions()?;
    assert_eq!(summary["total"], previous + 100);
    assert_eq!(summary["entries"].as_array().unwrap().len(), 64);
    for n in 0..64 {
        fs::write(
            root.join(format!("0secret-{n}-{}.json", "x".repeat(180))),
            "",
        )?;
    }
    let tested = commit_fixture(root)?;
    let copy = ReviewCopy::new(root, &tested, state.path(), &AtomicBool::new(false))?;
    let summary = copy.omissions()?;
    assert_eq!(summary["total"], previous + 164);
    assert!((1..64).contains(&summary["entries"].as_array().unwrap().len()));
    assert!(summary.to_string().len() <= 8192);
    assert!(!summary.to_string().contains(&credential));
    Ok(())
}

fn criteria_review(
    rows: Vec<serde_json::Value>,
    file_count: usize,
) -> anyhow::Result<Result<Findings, WorkflowError>> {
    criteria_review_with_suffix(rows, file_count, "", false)
}

fn criteria_policy(named: bool) -> anyhow::Result<Policy> {
    use serde_json::json;
    let mut doc = json!({
        "version":1, "attempts":1, "timeout_seconds":120, "write_paths":["src"],
        "gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],
        "review":{"mode":"context","require_criteria":true,"criterion_gates":{"ac-one":["fixture"]},"blocking_severity":"critical"}
    });
    if named {
        doc["parallel"] = json!({"max":2, "reviewers":["logic","edges"]});
    }
    Ok(Policy::decode(&serde_json::to_vec(&doc)?)?)
}

fn criteria_review_with_suffix(
    rows: Vec<serde_json::Value>,
    file_count: usize,
    suffix: &str,
    named: bool,
) -> anyhow::Result<Result<Findings, WorkflowError>> {
    let (repo, base) = fixture()?;
    git::output(repo.path(), &["config", "user.name", "Fixture"])?;
    git::output(
        repo.path(),
        &["config", "user.email", "test@example.invalid"],
    )?;
    let state = tempfile::tempdir()?;
    let root = state.path();
    let store = Store::open_for_write(&root.join("state.sqlite3"))?;
    let (run, checkout, changes) = large_change(&store, repo.path(), root, 1, file_count)?;
    store.connection.execute(
        "INSERT INTO run_acceptance(run_id,source,criteria) VALUES (?1,?2,?3)",
        (run.get(), r#""Shared""#, r#"{"ac-one":"Return rows"}"#),
    )?;
    let policy = criteria_policy(named)?;
    let input = Inputs {
        run,
        source: repo.path(),
        workspace_root: root,
        expected_base: &base,
        scope: Path::new("."),
        state_dir: root,
        environment: "fixture",
        task: "DIT acceptance criteria by ID: ac-one Return rows",
        brief: None,
        policy: &policy,
        orcargo: None,
        worker: None,
    };
    let artifacts = Path::new("artifacts/run-1");
    fs::create_dir_all(root.join(artifacts))?;
    let round = Round {
        proposal: None,
        slot: None,
        store: &store,
        input: &input,
        checkout: &checkout,
        cancel: &AtomicBool::new(false),
        verify_claim: &|| Ok(()),
        number: None,
        history: review_repair::History::default(),
        artifacts,
    };
    let gate: GateRecord = serde_json::from_value(
        serde_json::json!({"name":"fixture","environment":"fixture","revision":changes.tested,"outcome":"passed","exit_code":0}),
    )?;
    let evidence = gate.evidence(artifacts.join("gate.json"));
    let mut reviewer = OfflineReviewer {
        rows,
        ..Default::default()
    };
    let mut patch = checkout.patch(&changes.tested)?;
    patch.push_str(suffix);
    let result = round
        .review(
            (
                &changes,
                "new direct dependency example@1.0.0",
                None,
                crate::health::Job::start(checkout.path(), &changes),
            ),
            &mut reviewer,
            &[gate],
            vec![evidence],
            &patch,
            (r#"{"changed_files":[],"gates_run":[]}"#, None),
        )
        .map(|(ready, _)| ready);
    if matches!(&result, Err(WorkflowError::Secret(_))) {
        assert_eq!(reviewer.prompts.borrow().len(), 1);
    }
    for prompt in reviewer.prompts.borrow().iter() {
        assert!(prompt.contains("new direct dependency example@1.0.0"));
        assert!(prompt.contains("Return one criteria row"));
        assert!(prompt.contains("ac-one"));
        if file_count > 1 {
            assert!(prompt.contains("another group"));
        }
    }
    if let Ok(ready) = &result {
        assert_eq!(
            serde_json::to_value(store.review_criteria(run)?)?,
            serde_json::to_value(&ready.review.criteria)?
        );
        if ready.review.blocks_approval() {
            assert!(matches!(
                store.approve(run, changes.tested, "fixture"),
                Err(ApprovalError::Unresolved(1))
            ));
        }
    } else {
        assert!(store.audit(run)?.review.is_none());
    }
    Ok(result.map(|ready| ready.review))
}

#[test]
fn groups_and_named_reviewers_can_cite_guidance_and_only_their_own_reads() -> anyhow::Result<()> {
    use serde_json::json;
    let cite =
        |file: &str| json!([{"id":"ac-one","evidence":{"kind":"code","file":file,"line":1}}]);
    let guide = cite("CLAUDE.md");
    let first = cite("src/invoice_batch.py");
    let later = cite("src/settings.py");
    for named in [false, true] {
        // Two groups and a synthesis. Only the first call reads the invoice.
        let mut rows = vec![first.clone(), guide.clone(), later.clone()];
        if named {
            rows.extend([later.clone(), guide.clone(), later.clone()]);
        }
        let review = criteria_review_with_suffix(rows.clone(), 4, "", named)??;
        assert!(!review.blocks_approval());
        for index in 1..rows.len() {
            let mut borrowed = rows.clone();
            borrowed[index] = first.clone();
            let result = criteria_review_with_suffix(borrowed, 4, "", named)?;
            // The unnamed synthesis sees every group report and can repeat its proof.
            let synthesis = !named && index == 2;
            assert!(
                result.is_ok() == synthesis
                    && (synthesis
                        || matches!(
                            result,
                            Err(WorkflowError::Approval(ApprovalError::CriteriaOutput))
                        )),
                "call {index}, named {named}"
            );
        }
    }
    Ok(())
}

#[test]
fn secret_in_the_second_group_stops_before_its_provider_call() -> anyhow::Result<()> {
    let absent = serde_json::json!([{"id":"ac-one","evidence":{"kind":"not_proven"}}]);
    let suffix = format!("+ghp_{}\n", "A7".repeat(16));
    assert!(matches!(
        criteria_review_with_suffix(vec![absent; 3], 4, &suffix, false)?,
        Err(WorkflowError::Secret(ScanError::Found { file, .. })) if file == "review prompt"
    ));
    Ok(())
}

#[test]
fn second_group_proves_a_criterion_even_when_synthesis_cannot() -> anyhow::Result<()> {
    use serde_json::json;
    let absent = json!([{"id":"ac-one","evidence":{"kind":"not_proven"}}]);
    let proof = json!({"kind":"code","file":"src/3.txt","line":1});
    let rows = json!([{"id":"ac-one","evidence":proof}]);
    let review = criteria_review(vec![absent.clone(), rows, absent], 4)??;
    assert!(!review.blocks_approval());
    let row = serde_json::to_value(&review.criteria["ac-one"])?;
    assert_eq!(row["evidence"], proof);
    assert_eq!(row["passes"]["group 2 of 2"], proof);
    assert_eq!(row["passes"]["final synthesis"]["kind"], "not_proven");
    Ok(())
}

#[test]
fn no_pass_proves_the_criterion_and_single_pass_keeps_original_format() -> anyhow::Result<()> {
    use serde_json::json;
    let absent = json!([{"id":"ac-one","evidence":{"kind":"not_proven"}}]);
    let review = criteria_review(vec![absent; 3], 4)??;
    assert!(review.blocks_approval());
    assert_eq!(review.blocking_findings, Some(1));
    let gate = json!({"kind":"gate","gate":"fixture"});
    let single = criteria_review(vec![json!([{"id":"ac-one","evidence":gate}])], 1)??;
    assert_eq!(
        serde_json::to_value(single.criteria)?,
        json!({"ac-one":{"text":"Return rows","evidence":gate}})
    );
    Ok(())
}

#[test]
fn invalid_group_or_synthesis_cannot_be_rescued_by_other_passes() -> anyhow::Result<()> {
    use serde_json::json;
    let valid = json!([{"id":"ac-one","evidence":{"kind":"gate","gate":"fixture"}}]);
    for (index, invalid) in [
        (0, json!([])),
        (1, json!([valid[0], valid[0]])),
        (
            1,
            json!([{"id":"unknown","evidence":{"kind":"not_proven"}}]),
        ),
        (
            0,
            json!([{"id":"ac-one","evidence":{"kind":"gate","gate":"invented"}}]),
        ),
        (
            0,
            json!([{"id":"ac-one","evidence":{"kind":"code","file":"src/3.txt","line":1}}]),
        ),
        (2, json!([])),
    ] {
        let mut passes = vec![valid.clone(); 3];
        passes[index] = invalid;
        assert!(matches!(
            criteria_review(passes, 4)?,
            Err(WorkflowError::Approval(ApprovalError::CriteriaOutput))
        ));
    }
    Ok(())
}

#[test]
fn review_reselects_on_the_real_patch_and_checks_decision_citations() -> anyhow::Result<()> {
    let (repo, _) = fixture()?;
    let source = repo.path();
    git::output(source, &["config", "user.name", "Fixture"])?;
    git::output(source, &["config", "user.email", "test@example.invalid"])?;
    fs::write(
        source.join("fence.md"),
        include_str!("../../tests/fixtures/decisions/0001-fence.md"),
    )?;
    let base = commit_fixture(source)?;
    let state = tempfile::tempdir()?;
    let root = state.path();
    let store = Store::open_for_write(&root.join("state.sqlite3"))?;
    let policy = Policy::decode(br#"{"version":1,"attempts":1,"timeout_seconds":120,"write_paths":["src"],"gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],"review":{"mode":"context"},"context":{"decision_paths":["fence.md"]}}"#)?;
    let task = "Change reporting";
    let initial =
        policy.implementation_context(source, Path::new("."), base.as_str(), task, None)?;
    assert!(!initial.prompt.contains("Filter every ledger"));
    let run = store
        .register(crate::run::TaskRef::new(
            "fixture".into(),
            10_u32.try_into()?,
        )?)?
        .id;
    let checkout = Worktree::allocate(source, &root.join("worktrees"), run)?;
    fs::write(
        checkout.path().join("src/ledger.rs"),
        "SELECT * FROM ledger\n",
    )?;
    for index in 0..3 {
        fs::write(
            checkout.path().join(format!("src/{index}.txt")),
            "x".repeat(100 * 1024),
        )?;
    }
    let changes = checkout.commit(&[PathBuf::from("src")])?;
    let input = Inputs {
        run,
        source,
        workspace_root: root,
        expected_base: &base,
        scope: Path::new("."),
        state_dir: root,
        environment: "fixture",
        task,
        brief: None,
        policy: &policy,
        orcargo: None,
        worker: None,
    };
    let artifacts = PathBuf::from(format!("artifacts/run-{}", run.get()));
    fs::create_dir_all(root.join(&artifacts))?;
    let implementation = r#"{"new_decision":"Adopt a scoped reader."}"#;
    let mut history = review_repair::History::default();
    history.claim(&input, implementation)?;
    let round = Round {
        proposal: None,
        slot: None,
        store: &store,
        input: &input,
        checkout: &checkout,
        cancel: &AtomicBool::new(false),
        verify_claim: &|| Ok(()),
        number: None,
        history,
        artifacts: &artifacts,
    };
    let gate: GateRecord = serde_json::from_value(
        serde_json::json!({"name":"fixture","environment":"fixture","revision":changes.tested,"outcome":"passed","exit_code":0}),
    )?;
    let evidence = gate.evidence(artifacts.join("gate.json"));
    let mut reviewer = OfflineReviewer::default();
    let (ready, _) = round.review(
        (
            &changes,
            "new direct dependency example@1.0.0",
            None,
            crate::health::Job::start(checkout.path(), &changes),
        ),
        &mut reviewer,
        &[gate],
        vec![evidence],
        &checkout.patch(&changes.tested)?,
        (implementation, None),
    )?;
    let prompts = reviewer.prompts.borrow();
    assert!(prompts.len() >= 3);
    for prompt in prompts.iter() {
        assert!(prompt.contains("Filter every ledger query by tenant."));
        assert!(prompt.contains("new direct dependency example@1.0.0"));
        assert!(prompt.contains(base.as_str()));
        assert!(!prompt.contains("Adopt a scoped reader"));
    }
    assert!(ready.review.blocks_approval());
    verify_decision_output(&serde_json::to_value(&ready)?);
    verify_drafts_after_repair(&input, round.history, ready.review)?;
    Ok(())
}

fn verify_drafts_after_repair(
    input: &Inputs<'_>,
    mut history: review_repair::History,
    previous: Findings,
) -> anyhow::Result<()> {
    history.begin(previous);
    history.claim(input, r#"{"fixes":"filtered rows"}"#)?;
    assert!(
        history
            .owner_note()
            .unwrap()
            .contains("Adopt a scoped reader")
    );
    history.claim(
        input,
        r#"{"fixes":"limited rows","new_decision":"Limit each batch."}"#,
    )?;
    let notes = history.owner_note().unwrap();
    assert!(notes.find("Limit each batch").unwrap() < notes.find("Adopt a scoped reader").unwrap());
    let instructions = history.instructions()?;
    assert!(instructions.contains("filtered rows") && instructions.contains("limited rows"));
    assert!(!instructions.contains("Limit each batch"));
    Ok(())
}

fn verify_decision_output(output: &serde_json::Value) {
    assert!(
        output["draft_decision_for_owner"]
            .as_str()
            .unwrap()
            .contains("Adopt a scoped reader")
    );
    let findings = output["review"]["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 2);
    assert!(
        findings[0]["summary"]
            .as_str()
            .unwrap()
            .contains("ADR-0001")
    );
    assert!(
        !findings[0]["summary"]
            .as_str()
            .unwrap()
            .contains("unverified")
    );
    assert!(
        findings[1]["summary"]
            .as_str()
            .unwrap()
            .contains("unverified")
    );
}

#[test]
fn only_an_applicable_pass_can_veto_a_fix() -> anyhow::Result<()> {
    use crate::review::{ResolutionStatus, Severity};
    use serde_json::json;

    let previous: Findings = serde_json::from_value(json!({
        "summary":"checked","blocking_findings":1,"findings":[{
            "id":"first","anchored":true,"severity":"major","category":"logic",
            "file":"src/a.rs","line":1,"summary":"wrong answer",
            "failure_scenario":"bad result","suggested_fix":"correct it"
        }]
    }))?;
    let mut history = review_repair::History::default();
    history.begin(previous);
    let report = |status: &str| {
        serde_json::from_value::<ReviewOutput>(json!({
            "summary":"checked","findings":[], "resolutions":[{"id":"first","status":status}]
        }))
    };
    let mut open = BTreeSet::new();
    history.observe(&report("still_open")?, &mut open, |path| {
        path == Path::new("src/b.rs")
    })?;
    assert!(open.is_empty());
    history.observe(&report("still_open")?, &mut open, |path| {
        path == Path::new("src/a.rs")
    })?;
    history.observe(&report("fixed")?, &mut open, |_| true)?;
    let mut next: Findings =
        serde_json::from_value(json!({"summary":"checked","findings":[],"blocking_findings":0}))?;
    let rows = history.reconcile(&mut next, &open, Severity::Major)?;
    assert!(rows[0].status == ResolutionStatus::StillOpen);
    assert!(next.blocks_approval());
    assert_eq!(next.structured().next().unwrap().id, "first");
    Ok(())
}

#[test]
fn repeated_blocker_stops_even_as_other_criteria_are_proven() -> anyhow::Result<()> {
    use crate::review::{Finding, Severity};
    let policy = Policy::decode(br#"{"version":1,"attempts":1,"timeout_seconds":10,"write_paths":["src"],"gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],"review":{"require_criteria":true,"blocking_severity":"critical"},"remediation":{"review_rounds":3}}"#)?;
    let review = |count| Findings {
        dismissed: Vec::new(),
        owner_choices: std::collections::BTreeMap::new(),
        same_adapter_review: None,
        summary: String::new(),
        findings: (0..count)
            .map(|n| {
                Finding::Structured(crate::acceptance::blocker(&format!("ac-{n}"), "required"))
            })
            .collect(),
        blocking_findings: Some(count),
        criteria: std::collections::BTreeMap::new(),
    };
    let mut history = review_repair::History::default();
    history.begin(review(3));
    assert!(history.should_repair(&review(2), &policy));
    history.begin(review(2));
    let mut last = review(1);
    last.count_blocking(Severity::Critical)?;
    assert!(last.blocks_approval());
    assert!(!history.should_repair(&last, &policy));
    Ok(())
}

#[test]
fn citation_warning_does_not_restart_a_surviving_finding() -> anyhow::Result<()> {
    use crate::review::{Finding, RecordedFinding, ReportedFinding, Severity};
    let policy = Policy::decode(br#"{"version":1,"attempts":1,"timeout_seconds":10,"write_paths":["src"],"gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],"remediation":{"review_rounds":3}}"#)?;
    let finding = ReportedFinding {
        severity: Severity::Major,
        category: "tenancy".into(),
        file: Some("src/ledger.rs".into()),
        line: Some(1),
        summary: "ADR-0001 missing tenant filter".into(),
        failure_scenario: "Cross-tenant reads".into(),
        suggested_fix: "Filter rows".into(),
    };
    let review = |count, warning| {
        let mut details = finding.clone();
        if warning {
            details.check_citations(&[]);
            assert!(details.summary.contains("unverified"));
        }
        let mut findings = vec![Finding::Structured(RecordedFinding::from_report(
            details,
            |_| true,
        ))];
        for index in 1..count {
            findings.push(Finding::Structured(crate::acceptance::blocker(
                &format!("ac-{index}"),
                "required",
            )));
        }
        Findings {
            dismissed: Vec::new(),
            owner_choices: std::collections::BTreeMap::new(),
            same_adapter_review: None,
            summary: String::new(),
            findings,
            blocking_findings: Some(count),
            criteria: std::collections::BTreeMap::new(),
        }
    };
    let mut history = review_repair::History::default();
    history.begin(review(3, false));
    let middle = review(2, true);
    assert!(history.should_repair(&middle, &policy));
    history.begin(middle);
    let mut last = review(1, false);
    let rows = history.reconcile(&mut last, &BTreeSet::new(), Severity::Major)?;
    assert!(rows[0].status == crate::review::ResolutionStatus::StillOpen);
    assert!(!history.should_repair(&last, &policy));
    Ok(())
}

#[test]
fn owner_feedback_and_report_request_do_not_rank_files_or_decisions() -> anyhow::Result<()> {
    let (repo, _) = fixture()?;
    let root = repo.path();
    fs::write(
        root.join("fence.md"),
        include_str!("../../tests/fixtures/decisions/0001-fence.md"),
    )?;
    fs::write(
        root.join("exports.md"),
        include_str!("../../tests/fixtures/decisions/0004-exports.md"),
    )?;
    let base = commit_fixture(root)?;
    let policy = Policy::decode(br#"{"version":1,"attempts":1,"timeout_seconds":10,"write_paths":["src/ledger.rs"],"gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],"review":{"require_criteria":true},"context":{"decision_paths":["fence.md","exports.md"]},"dependency_review":{}}"#)?;
    let task = "Change reporting";
    let scope = Path::new(".");
    let plain = policy.implementation_context(root, scope, base.as_str(), task, None)?;
    let expanded = format!(
        "{task}\n\nRefused dependency in src/settings.py under ADR-0004{}",
        context::REPORT_REQUEST
    );
    let project = policy.implementation_with_feedback(
        root,
        scope,
        base.as_str(),
        task,
        Some(&expanded),
        None,
    )?;
    assert!(project.prompt.contains(&expanded));
    assert_eq!(project.snapshot.decisions.len(), 1);
    assert_eq!(project.snapshot.decisions[0].id, "ADR-0001");
    assert_eq!(
        serde_json::to_value(&project.snapshot.selected)?,
        serde_json::to_value(&plain.snapshot.selected)?
    );
    assert_eq!(
        serde_json::to_value(&project.snapshot.decisions)?,
        serde_json::to_value(&plain.snapshot.decisions)?
    );

    let repair = project.repair("\nRepair src/settings.py under ADR-0004")?;
    assert!(repair.prompt.starts_with(&project.prompt));
    assert_eq!(repair.snapshot.decisions[0].id, "ADR-0001");
    let mut required = context::implementation(root, scope, base.as_str(), &expanded, None, 0)?;
    crate::scoped_prompt::add(&mut required, "src/ledger.rs");
    let suffix = "x".repeat(MAX_INPUT_BYTES - required.prompt.len());
    let tight = project.repair(&suffix)?;
    assert_eq!(tight.prompt, required.prompt + &suffix);
    assert!(tight.snapshot.decisions.is_empty());
    assert!(!tight.snapshot.layer_bytes.contains_key("decisions"));
    Ok(())
}

#[test]
fn only_runner_reuse_findings_are_advisory_even_at_nit() -> anyhow::Result<()> {
    use crate::review::{RecordedFinding, Severity};
    let finding = serde_json::from_value(serde_json::json!({
        "severity":"minor","category":"reuse","file":"src/a.rs","line":2,
        "summary":"copy of src/b.rs:3 helper","failure_scenario":"drift","suggested_fix":"reuse"
    }))?;
    let mut row = RecordedFinding::from_report(finding, |_| true);
    assert!(row.blocks(Severity::Minor));
    row.id.insert_str(0, "reuse-");
    assert!(!row.blocks(Severity::Nit));
    let policy = |reason: &str| {
        let document = serde_json::json!({
            "version":1,"attempts":1,"timeout_seconds":10,"write_paths":["src"],
            "gates":[{"name":"fixture","operation":{"kind":"native","program":"true","args":[]}}],
            "intended_copies":[{"path":"src/a.rs","function":"helper","reason":reason}]
        });
        Policy::decode(document.to_string().as_bytes())
    };
    assert!(policy(" ").is_err());
    assert!(policy("Independent protocol versions").is_ok());
    Ok(())
}

#[test]
fn open_patches_use_the_reviewed_round_and_same_repository_only() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("state.sqlite3"))?;
    for (id, project, status) in [
        (1, "first", "checking"),
        (2, "first", "awaiting_approval"),
        (3, "other", "awaiting_approval"),
        (4, "first", "approved"),
        (5, "first", "changes_required"),
        (6, "first", "awaiting_approval"),
    ] {
        let db = &store.connection;
        db.execute(
            "INSERT INTO runs(id,tracker,issue,status) VALUES (?1,'sample',?1,?2)",
            (id, status),
        )?;
        db.execute(
            "INSERT INTO run_retention(run_id,git_dir) VALUES (?1,?2)",
            (id, format!("{project}/worktrees/run-{id}")),
        )?;
        db.execute(
            "INSERT INTO attempts(id,run_id,role,status) VALUES (?1,?1,'review','completed')",
            [id],
        )?;
        db.execute("INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings) VALUES (?1,?1,'tip','local','policy','tree',0)",[id])?;
        let dir = root.path().join(format!("artifacts/run-{id}"));
        fs::create_dir_all(&dir)?;
        if id == 2 {
            db.execute(
                "INSERT INTO attempt_events(attempt_id,name) VALUES (?1,'round_2')",
                [id],
            )?;
            fs::create_dir(dir.join("round-2"))?;
            fs::write(dir.join("round-2/changes.patch"), "reviewed")?;
        }
        if id == 6 {
            symlink(
                root.path().join("artifacts/run-2/changes.patch"),
                dir.join("changes.patch"),
            )?;
        } else {
            fs::write(dir.join("changes.patch"), "single")?;
        }
    }
    let peers = review_repair::open_patches(&store, root.path(), RunId::new(1)?)?;
    assert_eq!(
        peers,
        [(5, "single".to_owned()), (2, "reviewed".to_owned())]
    );
    Ok(())
}
