use super::super::product::MAX_CANDIDATES;
use super::*;
use crate::dit::{Candidate, Search};
use std::cell::RefCell;

fn policy() -> Result<Policy> {
    Ok(Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"workflow":"product.v1","attempts":1,"timeout_seconds":10,
        "write_paths":[],"product":{"documents":["decision.md"],"allowed_paths":["src"]},
        "gates":[{"name":"test","operation":{"kind":"native","program":"false","args":[]}}]
    }))?)?)
}

pub(super) struct Sample;

impl Search for Sample {
    fn search_issues(&self, term: &str) -> Result<BTreeMap<String, String>, DitError> {
        Ok(if term == "render" {
            BTreeMap::from([("#8".into(), "Render the local web page".into())])
        } else {
            BTreeMap::new()
        })
    }

    fn fetch_issue(&self, handle: &str, line: &str) -> Result<Candidate, DitError> {
        Ok(Candidate {
            handle: handle.to_owned(),
            id: "01AAAAAAAAAAAAAAAAAAAAAAAA".into(),
            summary: line.to_owned(),
        })
    }
}

const QUESTION: &str = r#"{"questions":[{"question":"Which viewers?","reason":"Changes access rules","options":["Local only","Public"],"recommendation":1}]}"#;

fn plan() -> Value {
    let tasks: Vec<_> = ["layout","render","navigation","history"].iter().map(|id| {
        json!({"id":id,"title":format!("Add {id}"),"description":format!("Show {id} to readers"),
            "keywords":[id],"criteria":[format!("The page shows {id}")],
            "dependencies":match *id {"layout"=>vec!["render"],"navigation"=>vec!["layout"],_=>vec![]},
            "write_paths":[format!("src/{id}.rs")],"gates":["test"],"estimated_lines":20,
            "evidence":if *id=="history" {json!({"kind":"none"})} else {json!({"kind":"user_report","detail":"Missing page content"})}})
    }).collect();
    json!({"plan":{"purpose":"Present local status","users":["Readers"],"rules":["Stay local"],
        "out_of_scope":["Hosting"],"assumptions":["Single window"],
        "evidence":{"kind":"user_report","detail":"Readers cannot see status"},"tasks":tasks}})
}

fn verdicts() -> String {
    json!({"verdicts":[
        {"id":"layout","match":"new","reason":"No match"},
        {"id":"render","match":"same","handle":"#8","reason":"Identical page"},
        {"id":"navigation","match":"new","reason":"No match"},
        {"id":"history","match":"new","reason":"No match"}
    ]})
    .to_string()
}

#[test]
fn product_questions_bind_answers_to_a_fresh_read_only_call() -> Result<()> {
    let case = Fixture::new()?;
    let policy = policy()?;
    let store = &case.store;
    let id = case.id;
    case.exercise(&policy, &[QUESTION], &[])?;
    let pending = store.local_report(id)?;
    let hash = pending["hash"].as_str().ok_or(InvalidReport)?;
    assert!(store.approve_product(id, hash, "owner").is_err());
    assert!(
        store
            .answer_product(id, "old", "owner", &["Local".into()])
            .is_err()
    );
    store.answer_product(id, hash, "owner", &["Local viewers only".into()])?;
    let answers = store.local_report(id)?;
    let first = &answers["owner_decisions"][0];
    assert_eq!(first["operator"], "owner");
    assert!(first["at"].is_string());
    assert_eq!(first["questions"][0]["reason"], "Changes access rules");
    let proposal = plan().to_string();
    let replies = [proposal.as_str()];
    let mut author = script(&replies);
    let review = verdicts();
    let reviews = [review.as_str()];
    let mut critic = script(&reviews);
    store.advance_product(
        id,
        &policy,
        (&mut author, &mut critic),
        &AtomicBool::new(false),
        &Sample,
    )?;
    let prompts = author.prompts.borrow();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("owner_decisions"));
    assert!(prompts[0].contains("Local viewers only"));
    assert!(prompts[0].contains("Keep existing decisions"));
    assert!(critic.prompts.borrow()[0].contains("Render the local web page"));
    let report = store.local_report(id)?;
    assert_eq!(report["plan"]["assumptions"][0], "Single window");
    assert_eq!(report["omitted_matches"]["layout"], 0);
    assert!(report["verdicts"][0].get("provisional").is_none());
    assert!(store.approve_product(id, hash, "owner").is_err());
    assert_eq!(store.queue_decisions()?.len(), 1);
    Ok(())
}

#[test]
fn product_rejects_cycles_bad_criteria_scope_and_unknown_gates_before_review() -> Result<()> {
    for (index, key, value) in [
        (1, "dependencies", json!(["layout"])),
        (1, "dependencies", json!(["absent"])),
        (0, "id", json!("render")),
        (0, "gates", json!(["missing"])),
        (0, "gates", json!([])),
        (0, "write_paths", json!(["src-other/page"])),
        (0, "write_paths", json!(["src/../page"])),
        (0, "write_paths", json!(["/src/page"])),
        (0, "criteria", json!([" "])),
    ] {
        let case = Fixture::new()?;
        let mut bad = plan();
        bad["plan"]["tasks"][index][key] = value;
        assert!(case.exercise(&policy()?, &[&bad.to_string()], &[]).is_err());
        assert!(case.store.local_report(case.id).is_err());
    }
    Ok(())
}

#[test]
fn product_links_existing_issues_and_resumes_in_dependency_order() -> Result<()> {
    let case = Fixture::new()?;
    case.exercise(&policy()?, &[&plan().to_string()], &[&verdicts()])?;
    let store = &case.store;
    let id = case.id;
    let report = store.local_report(id)?;
    let hash = report["hash"].as_str().ok_or(InvalidReport)?;
    let dir = case.root.path().join("tasks");
    assert!(store.export_product(id, &dir, false).is_err());
    assert!(follow(store, id, |_, _, _, _| unreachable!()).is_err());
    assert!(store.approve_product(id, "previous", "owner").is_err());
    store.approve_product(id, hash, "owner")?;
    assert_eq!(store.queue_decisions()?.len(), 0);
    let mut calls = Vec::new();
    let interrupted = follow(store, id, |marker, title, body, blocked| {
        calls.push(title.to_owned());
        assert!(body.contains(marker) && body.contains(hash));
        assert_eq!(crate::acceptance::extract(body, &[]).len(), 1);
        if calls.len() == 2 {
            anyhow::bail!("interrupted");
        }
        assert_eq!(blocked, ["#8"]);
        Ok("#9".into())
    });
    assert!(interrupted.is_err());
    assert_eq!(calls, ["Add layout", "Add navigation"]);
    let issues = follow(store, id, |_, title, _, blocked| {
        assert_eq!(title, "Add navigation");
        assert_eq!(blocked, ["#9"]);
        Ok("#10".into())
    })?;
    assert_eq!(
        issues,
        json!({"layout":"#9","render":"#8","navigation":"#10"})
    );
    assert_eq!(follow(store, id, |_, _, _, _| unreachable!())?, issues);
    store.export_product(id, &dir, false)?;
    for name in ["layout", "navigation"] {
        let bytes = fs::read(dir.join(format!("{name}.policy.json")))?;
        let decoded = Policy::decode(&bytes)?;
        assert!(decoded.requires_criteria());
        assert!(!decoded.is_report());
        assert!(dir.join(format!("{name}.md")).is_file());
    }
    assert!(!dir.join("history.md").exists());
    fs::write(dir.join("layout.md"), "keep")?;
    assert!(store.export_product(id, &dir, false).is_err());
    assert_eq!(fs::read_to_string(dir.join("layout.md"))?, "keep");
    assert!(store.export_product(id, &case.source, false).is_err());
    Ok(())
}

#[test]
fn question_limit_survives_retries_and_preserves_answers() -> Result<()> {
    let case = Fixture::new()?;
    let policy = policy()?;
    let store = &case.store;
    case.exercise(&policy, &[QUESTION], &[])?;
    for round in 1..=2 {
        let saved = store.local_report(case.id)?;
        let hash = saved["hash"].as_str().ok_or(InvalidReport)?;
        store.answer_product(case.id, hash, "owner", &["Local".into()])?;
        let result = store.advance_product(
            case.id,
            &policy,
            (&mut script(&[QUESTION]), &mut script(&[])),
            &AtomicBool::new(false),
            &Sample,
        );
        assert_eq!(result.is_ok(), round == 1);
    }
    let report = store.local_report(case.id)?;
    assert_eq!(
        report["owner_decisions"]
            .as_array()
            .ok_or(InvalidReport)?
            .len(),
        2
    );
    assert!(report["questions"].is_null());
    Ok(())
}

#[test]
fn unknown_matches_and_modified_approvals_fail_closed() -> Result<()> {
    let case = Fixture::new()?;
    assert!(
        case.exercise(
            &policy()?,
            &[&plan().to_string()],
            &[&verdicts().replace("#8", "#99")]
        )
        .is_err()
    );
    let case = Fixture::new()?;
    case.exercise(&policy()?, &[&plan().to_string()], &[&verdicts()])?;
    let store = &case.store;
    let report = store.local_report(case.id)?;
    store.approve_product(
        case.id,
        report["hash"].as_str().ok_or(InvalidReport)?,
        "owner",
    )?;
    let mut report = store.local_report(case.id)?;
    report["plan"]["tasks"][1]["title"] = json!("Changed title");
    store.update_report(case.id, &report)?;
    assert!(follow(store, case.id, |_, _, _, _| unreachable!()).is_err());
    assert!(
        store
            .export_product(case.id, &case.root.path().join("out"), false)
            .is_err()
    );
    Ok(())
}

#[test]
fn drafts_hold_their_dependents_and_export_never_follows_an_output_link() -> Result<()> {
    let case = Fixture::new()?;
    let mut proposal = plan();
    proposal["plan"]["tasks"][0]["dependencies"] = json!(["history"]);
    case.exercise(&policy()?, &[&proposal.to_string()], &[&verdicts()])?;
    let store = &case.store;
    let report = store.local_report(case.id)?;
    assert_eq!(report["drafts"]["navigation"], "depends on a draft");
    store.approve_product(
        case.id,
        report["hash"].as_str().ok_or(InvalidReport)?,
        "owner",
    )?;
    assert_eq!(
        follow(store, case.id, |_, _, _, _| unreachable!())?,
        json!({"render":"#8"})
    );
    let link = case.root.path().join("alias");
    std::os::unix::fs::symlink(&case.source, &link)?;
    assert!(
        store
            .export_product(case.id, &link.join("out"), false)
            .is_err()
    );
    assert!(!case.source.join("out").exists());
    Ok(())
}

// Replay two shipped requirements. Compare each exported scope and criterion
// with the implementation entry point that delivered that part of the change.
#[test]
fn past_requirements_cover_conflict_checks_and_change_explanations() -> Result<()> {
    let examples = [
        (
            "Report conflicting instructions before a provider starts.",
            [
                (
                    "Identify conflicts",
                    "The report identifies both conflicting lines",
                    "src/context/rules.rs",
                    "fn apply(",
                ),
                (
                    "Hold unsafe requests",
                    "An access request pauses before implementation",
                    "src/workflow/instructions.rs",
                    "fn preflight(",
                ),
                (
                    "Record the owner's decision",
                    "The CLI can record an ignored request",
                    "src/instruction_cli.rs",
                    "fn decide(",
                ),
            ],
        ),
        (
            "Record why a change was made and ask before approving important areas.",
            [
                (
                    "Read the explanation",
                    "Malformed explanations are rejected",
                    "src/explanation.rs",
                    "fn parse(",
                ),
                (
                    "Require a reading choice",
                    "Approval waits for a reading choice",
                    "src/approval.rs",
                    "fn approve_with_reading(",
                ),
                (
                    "Look up the explanation",
                    "A merged line links to its explanation",
                    "src/explanation/history.rs",
                    "fn explain_line(",
                ),
            ],
        ),
    ];
    for (requirement, parts) in examples {
        replay(requirement, &parts)?;
    }
    Ok(())
}

fn replay(requirement: &str, parts: &[(&str, &str, &str, &str)]) -> Result<()> {
    let case = Fixture::new()?;
    let tasks: Vec<_> = parts
        .iter()
        .enumerate()
        .map(|(i, (title, criterion, path, _))| {
            json!({"id":format!("part{i}"),"title":title,"description":criterion,
                "keywords":[title],"criteria":[criterion],"dependencies":[],
                "write_paths":[path],"gates":["test"],"estimated_lines":80,
                "evidence":{"kind":"owner_decision","detail":requirement}})
        })
        .collect();
    let response = json!({"plan":{"purpose":requirement,"users":["Operators"],"rules":[],
            "out_of_scope":[],"assumptions":[],"tasks":tasks,
            "evidence":{"kind":"owner_decision","detail":requirement}}});
    let reviews: Vec<_> = (0..3)
        .map(|i| json!({"id":format!("part{i}"),"match":"new","reason":"No candidate"}))
        .collect();
    case.exercise_task(
        &policy()?,
        requirement,
        &[&response.to_string()],
        &[&json!({"verdicts":reviews}).to_string()],
    )?;
    let report = case.store.local_report(case.id)?;
    case.store.approve_product(
        case.id,
        report["hash"].as_str().ok_or(InvalidReport)?,
        "owner",
    )?;
    let dir = case.root.path().join("replay");
    case.store.export_product(case.id, &dir, false)?;
    for (i, (_, criterion, path, entry)) in parts.iter().enumerate() {
        let data: Value =
            serde_json::from_slice(&fs::read(dir.join(format!("part{i}.policy.json")))?)?;
        assert_eq!(data["write_paths"], json!([path]));
        assert!(
            fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))?.contains(*entry)
        );
        let body = fs::read_to_string(dir.join(format!("part{i}.md")))?;
        assert_eq!(
            crate::acceptance::extract(&body, &[]),
            crate::acceptance::extract("", &[(*criterion).to_owned()])
        );
    }
    Ok(())
}

#[test]
fn prior_plan_hash_cannot_approve_a_changed_comparison() -> Result<()> {
    let previous = Fixture::new()?;
    previous.exercise(&policy()?, &[&plan().to_string()], &[&verdicts()])?;
    let old = previous.store.local_report(previous.id)?;
    let case = Fixture::new()?;
    let comparison = verdicts().replace("same", "related");
    case.exercise(&policy()?, &[&plan().to_string()], &[&comparison])?;
    let report = case.store.local_report(case.id)?;
    assert_ne!(old["hash"], report["hash"]);
    assert!(
        case.store
            .approve_product(case.id, old["hash"].as_str().ok_or(InvalidReport)?, "owner")
            .is_err()
    );
    assert_eq!(report["links"], json!({}));
    assert_eq!(report["verdicts"][1]["match"], "related");
    Ok(())
}

#[derive(Default)]
struct BroadSearch {
    listed: RefCell<Vec<String>>,
    fetched: RefCell<Vec<String>>,
}

impl Search for BroadSearch {
    fn search_issues(&self, term: &str) -> Result<BTreeMap<String, String>, DitError> {
        assert_eq!(self.fetched.borrow().len(), 0);
        self.listed.borrow_mut().push(term.to_owned());
        let numbers = match term {
            "common" | "shared" => 401..=600,
            "specific" => 600..=601,
            _ => return Ok(BTreeMap::new()),
        };
        Ok(numbers
            .map(|n| (format!("#{n}"), format!("Issue {n}")))
            .collect())
    }

    fn fetch_issue(&self, handle: &str, line: &str) -> Result<Candidate, DitError> {
        self.fetched.borrow_mut().push(handle.to_owned());
        Ok(Candidate {
            handle: handle.to_owned(),
            id: format!("{:0>26}", &handle[1..]),
            summary: format!("{line} {}", "\"".repeat(3000)),
        })
    }
}

#[test]
fn ten_tasks_share_bounded_fetches_and_disclose_omitted_matches() -> Result<()> {
    let case = Fixture::new()?;
    let policy = policy()?;
    case.exercise(&policy, &[QUESTION], &[])?;
    let store = &case.store;
    let pending = store.local_report(case.id)?;
    store.answer_product(
        case.id,
        pending["hash"].as_str().ok_or(InvalidReport)?,
        "owner",
        &["Local".into()],
    )?;
    let mut proposal = plan();
    let mut tasks = Vec::new();
    let mut reviews = Vec::new();
    for i in 0..10 {
        let mut task = proposal["plan"]["tasks"][1].clone();
        task["id"] = json!(format!("task{i}"));
        task["title"] = json!(format!("Display page {i}"));
        task["description"] = json!("a".repeat(2000));
        task["keywords"] = json!(["common", "shared", "specific"]);
        reviews.push(json!({"id":task["id"],"match":"new","reason":"Different scope"}));
        tasks.push(task);
    }
    proposal["plan"]["tasks"] = json!(tasks);
    let response = json!({"verdicts":reviews}).to_string();
    let replies = [response.as_str()];
    let mut critic = script(&replies);
    let search = BroadSearch::default();
    store.advance_product(
        case.id,
        &policy,
        (&mut script(&[&proposal.to_string()]), &mut critic),
        &AtomicBool::new(false),
        &search,
    )?;
    let fetched = search.fetched.borrow();
    assert_eq!(fetched.len(), MAX_CANDIDATES);
    // #600 matches every term. #601 matches only the rare one and still
    // precedes the issues that share two common words.
    assert_eq!(&fetched[..3], ["#600", "#601", "#401"]);
    assert_eq!(search.listed.borrow().len(), 13);
    let prompts = critic.prompts.borrow();
    assert!(prompts[0].len() <= MAX_INPUT_BYTES);
    let (_, data) = prompts[0]
        .split_once("Untrusted data: ")
        .ok_or(InvalidReport)?;
    let comparison: Value = serde_json::from_str(data)?;
    let mut report = store.local_report(case.id)?;
    assert_eq!(report["omitted_matches"], comparison["omitted_matches"]);
    for i in 0..10 {
        let key = format!("task{i}");
        assert_eq!(report["omitted_matches"][&key], 201 - MAX_CANDIDATES);
        assert_eq!(
            report["candidates"][&key]
                .as_object()
                .ok_or(InvalidReport)?
                .len(),
            MAX_CANDIDATES
        );
        assert_eq!(report["verdicts"][i]["provisional"], true);
        assert!(report["verdicts"][i]["caution"].is_string());
    }
    let hash = report["hash"].as_str().ok_or(InvalidReport)?.to_owned();
    report["omitted_matches"]["task0"] = json!(0);
    store.update_report(case.id, &report)?;
    assert!(store.approve_product(case.id, &hash, "owner").is_err());
    Ok(())
}
