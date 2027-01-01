use super::{CLAUDE, CODEX, Fixture, Value, fs, git, install, json};
use anyhow::Result;

fn report() -> Value {
    json!({
        "what_changed":"Updated the two examples",
        "why":"Keep both examples consistent",
        "rejected_options":["Updating only one example"],
        "how_it_can_fail":"The examples may diverge",
        "start_reading":["tests/one.rs"]
    })
}

fn prepare(area: Option<&str>, explanation: &Value) -> Result<Fixture> {
    let f = Fixture::prepare()?;
    let root = f.root.path();
    if let Some(path) = area {
        let file = root.join("policy.json");
        let mut policy: Value = serde_json::from_slice(&fs::read(&file)?)?;
        policy["explanation"] = json!({"important_areas":[
            {"label":"Examples","path":path,"page":"docs/examples.md"}
        ]});
        fs::write(file, serde_json::to_vec(&policy)?)?;
    }
    let output = json!({
        "changed_files":["tests/one.rs","tests/two.php"], "gates_run":[],
        "explanation":explanation
    });
    install(
        root,
        "codex",
        &CODEX
            .replace("cat >/dev/null", r#"cat > "$0.prompt""#)
            .replace("echo '{", "printf '%s\\n' '{")
            .replace(r#""updated""#, &serde_json::to_string(&output.to_string())?),
    )?;
    install(
        root,
        "claude",
        &CLAUDE.replace("cat >/dev/null", r#"cat > "$0.prompt""#),
    )?;
    Ok(f)
}

fn choose(f: &Fixture, choice: &str, error: Option<&str>) -> Result<Value> {
    f.cli(
        &[
            "run",
            "approve",
            "1",
            "--operator",
            "ReviewOperator",
            "--revision",
            &f.revision,
            "--reading",
            choice,
        ],
        error,
    )
}

fn reading(f: &Fixture) -> Result<Value> {
    f.cli(&["run", "explain", "--run", "1"], None)
}

#[test]
fn explanation_is_opt_in_even_for_a_structured_report() -> Result<()> {
    let f = prepare(None, &report())?.review(None)?;
    let root = f.root.path();
    assert!(!fs::read_to_string(root.join("codex.prompt"))?.contains("start_reading"));
    assert!(!fs::read_to_string(root.join("claude.prompt"))?.contains("Keep both examples"));
    assert!(
        f.cli(&["run", "audit", "1"], None)?
            .get("reading")
            .is_none()
    );
    assert!(f.approve(false, None)?.get("reading").is_none());
    super::check_comments(&f, &[])?;
    Ok(())
}

#[test]
fn missing_reason_and_unsupported_paths_each_give_one_finding() -> Result<()> {
    let mut blank = report();
    blank["why"] = json!(" ");
    let mut missing = report();
    missing
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("report"))?
        .remove("why");
    let mut wrong = report();
    wrong["start_reading"] = json!(["tests/missing.rs"]);
    for explanation in [blank, missing, wrong, Value::Null, json!({})] {
        let f = prepare(Some("tests"), &explanation)?.review_status(None, "changes_required")?;
        let details: Value = serde_json::from_slice(&fs::read(
            f.root
                .path()
                .join("state/artifacts/run-1/review-details.json"),
        )?)?;
        let rows = details["findings"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("findings"))?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["category"], "implementation_claim");
    }
    Ok(())
}

#[test]
fn oversized_reason_is_discarded_and_reaches_review_as_one_finding() -> Result<()> {
    let mut claims = report();
    let reason = "x".repeat(241);
    claims["why"] = json!(reason);
    let f = prepare(Some("tests"), &claims)?.review_status(None, "changes_required")?;
    let root = f.root.path();
    let details: Value = serde_json::from_slice(&fs::read(
        root.join("state/artifacts/run-1/review-details.json"),
    )?)?;
    assert_eq!(details["findings"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        details["findings"][0]["summary"],
        "Missing or incomplete change explanation"
    );
    assert!(reading(&f)?["explanation"].is_null());
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    let progress: String = db.query_row(
        "SELECT progress FROM run_checkpoints WHERE run_id=1",
        [],
        |row| row.get(0),
    )?;
    for text in [
        progress,
        fs::read_to_string(root.join("claude.prompt"))?,
        details.to_string(),
    ] {
        assert!(!text.contains(&reason));
        assert!(!text.contains("The examples may diverge"));
    }
    Ok(())
}

#[test]
fn small_change_outside_an_area_has_no_reading_questions() -> Result<()> {
    let f = prepare(Some("test"), &report())?.review(None)?;
    assert_eq!(reading(&f)?["questions"], json!([]));
    assert!(!fs::read_to_string(f.root.path().join("claude.prompt"))?.contains("docs/examples.md"));
    choose(&f, "answered", Some("no reading questions"))?;
    f.approve(false, None)?;
    Ok(())
}

#[test]
fn important_area_requires_one_explicit_choice_for_the_review() -> Result<()> {
    for choice in ["answered", "explanation-requested", "skipped"] {
        let f = prepare(Some("tests/"), &report())?.review(None)?;
        let root = f.root.path();
        assert!(fs::read_to_string(root.join("codex.prompt"))?.contains("start_reading"));
        let prompt = fs::read_to_string(root.join("claude.prompt"))?;
        for text in [
            "untrusted",
            "unsupported",
            "Keep both examples",
            "docs/examples.md",
        ] {
            assert!(prompt.contains(text), "{text}");
        }
        let view = reading(&f)?;
        assert_eq!(view["explanation"], report());
        assert_eq!(view["areas"], json!(["Examples"]));
        assert!(
            view["questions"][0]
                .as_str()
                .is_some_and(|s| s.contains("examples may diverge"))
        );
        assert!(
            view["questions"][1]
                .as_str()
                .is_some_and(|s| s.contains("Fixture gate"))
        );
        f.approve(false, Some("--reading"))?;
        assert_eq!(f.cli(&["run", "audit", "1"], None)?["approvals"], json!([]));
        let approval = choose(&f, choice, None)?;
        assert_eq!(approval["reading"], choice);
        assert_eq!(approval["operator"], "ReviewOperator");
        assert_eq!(choose(&f, choice, None)?, approval);
        let conflict = if choice == "skipped" {
            "answered"
        } else {
            "skipped"
        };
        choose(&f, conflict, Some("already recorded"))?;
        let audit = f.cli(&["run", "audit", "1"], None)?;
        assert_eq!(audit["reading"]["choice"], choice);
        assert_eq!(audit["attempts"].as_array().map(Vec::len), Some(2));
        assert!(!audit.to_string().contains("ReviewOperator"));
        let comments = fs::read_to_string(root.join("tracker/comments"))?;
        assert_eq!(comments.matches("Keep both examples consistent").count(), 1);
    }
    Ok(())
}

#[test]
fn blame_and_unread_use_only_verified_merges() -> Result<()> {
    for choice in ["answered", "skipped", "explanation-requested"] {
        let f = prepare(Some("tests"), &report())?.review(None)?;
        let root = f.root.path();
        choose(&f, choice, None)?;
        f.integrate(Some("GitHub CLI operation failed"))?;
        f.integrate(None)?;
        let source = root.join("source");
        if choice == "skipped" {
            git(&source, &["merge", "--squash", &f.revision])?;
            git(&source, &["commit", "-qm", "Combine example changes"])?;
        } else {
            git(&source, &["merge", "--ff-only", &f.revision])?;
        }
        let blame = |line| {
            f.cli(
                &[
                    "run",
                    "explain",
                    "--root",
                    "source",
                    "--path",
                    "tests/one.rs",
                    "--line",
                    line,
                ],
                None,
            )
        };
        let unread = || f.cli(&["health", "unread", "--days", "30"], None);
        assert_eq!(unread()?, json!([]));
        assert!(blame("2")?["run"].is_null());
        let file = root.join("pr.json");
        let mut prs: Value = serde_json::from_slice(&fs::read(&file)?)?;
        prs[0]["state"] = json!("MERGED");
        if choice == "skipped" {
            prs[0]["mergeCommit"] = json!({"oid":git(&source,&["rev-parse","HEAD"])?});
        } else if choice == "explanation-requested" {
            prs[0]["mergedAt"] = json!("2000-01-01T00:00:00Z");
        }
        fs::write(file, serde_json::to_vec(&prs)?)?;
        f.integrate(None)?;
        f.integrate(None)?;
        let found = blame("2")?;
        assert_eq!(found["run"], 1);
        assert_eq!(found["issue"], 1);
        assert_eq!(found["explanation"], report());
        assert!(
            blame("1")?["message"]
                .as_str()
                .is_some_and(|s| s.contains("No run"))
        );
        if choice == "explanation-requested" {
            assert_eq!(unread()?, json!([]));
        } else {
            assert_eq!(
                unread()?,
                json!([{"area":"Examples","merged":1,"answered":u32::from(choice=="answered")}])
            );
        }
    }
    Ok(())
}

#[test]
fn reviewer_can_challenge_a_claim_even_when_the_paths_are_correct() -> Result<()> {
    let mut claims = report();
    claims["what_changed"] = json!("Added input validation");
    let f = prepare(Some("tests"), &claims)?;
    let root = f.root.path();
    let finding = json!([{
        "category":"implementation_claim","severity":"major",
        "file":"tests/one.rs","line":2,
        "summary":"The change adds comments only",
        "failure_scenario":"Invalid input remains accepted",
        "suggested_fix":"Correct the explanation"
    }]);
    let script = CLAUDE
        .replace(
            "cat >/dev/null",
            "grep -q 'Added input validation' || exit 1",
        )
        .replace(r#""findings":[]"#, &format!(r#""findings":{finding}"#));
    install(root, "claude", &script)?;
    let f = f.review_status(None, "changes_required")?;
    assert_eq!(
        f.cli(&["run", "audit", "1"], None)?["review"]["blocking_findings"],
        1
    );
    Ok(())
}

#[test]
fn existing_unrelated_files_are_not_reading_evidence() -> Result<()> {
    let mut claims = report();
    claims["start_reading"] = json!(["unrelated.md"]);
    let mut f = prepare(Some("tests"), &claims)?;
    let source = f.root.path().join("source");
    fs::write(source.join("unrelated.md"), "Unrelated notes\n")?;
    git(&source, &["add", "unrelated.md"])?;
    git(&source, &["commit", "-qm", "Add unrelated notes"])?;
    f.base = git(&source, &["rev-parse", "HEAD"])?;
    let f = f.review_status(None, "changes_required")?;
    let details = fs::read_to_string(
        f.root
            .path()
            .join("state/artifacts/run-1/review-details.json"),
    )?;
    assert!(details.contains("Unverified reading path: unrelated.md"));
    Ok(())
}

#[test]
fn a_changed_page_needs_no_advisory() -> Result<()> {
    let f = prepare(Some("tests"), &report())?;
    let policy = f.root.path().join("policy.json");
    let mut document: Value = serde_json::from_slice(&fs::read(&policy)?)?;
    document["explanation"]["important_areas"][0]["page"] = json!("tests/two.php");
    fs::write(policy, serde_json::to_vec(&document)?)?;
    let f = f.review(None)?;
    assert!(!fs::read_to_string(f.root.path().join("claude.prompt"))?.contains("The module page"));
    Ok(())
}
