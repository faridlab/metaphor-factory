use super::*;
use metaphor_factory::queue::DECISION_REASONS;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub(super) fn git(path: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(path).args(args).output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub(super) fn repository(root: &Path) -> Result<String> {
    let path = root.join("source");
    fs::create_dir(&path)?;
    git(&path, &["init", "-q"])?;
    git(
        &path,
        &[
            "-c",
            "user.name=Example",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "Initial",
        ],
    )?;
    git(&path, &["rev-parse", "HEAD"])
}

pub(super) fn digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut result = String::new();
    for byte in Sha256::digest(bytes) {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn seed(root: &Path, db: &Connection) -> Result<()> {
    db.execute_batch(r#"
        UPDATE queue_entries SET hold_reason='question' WHERE run_id=3;
        UPDATE queue_entries SET hold_reason='exception' WHERE run_id=4;
        INSERT INTO runs VALUES(9,'demo',19,'gate_held'),(10,'demo',20,'changes_required'),
          (11,'demo',21,'gate_held'),(12,'demo',22,'gate_held'),(13,'demo',23,'report_ready'),
          (14,'demo',24,'report_ready'),(15,'demo',25,'approved'),(16,'demo',26,'tracker_held'),
          (17,'demo',27,'tracker_held'),(18,'demo',28,'needs_input'),(19,'demo',29,'needs_input'),
          (20,'demo',30,'gate_held'),(21,'demo',31,'gate_held'),(22,'demo',32,'awaiting_approval');
        INSERT INTO run_controls(run_id,waiting_since) SELECT id,CURRENT_TIMESTAMP FROM runs WHERE id>=9 OR id=5;
        UPDATE run_controls SET conflict_at=CURRENT_TIMESTAMP WHERE run_id=15;
        INSERT INTO run_coordination(run_id,issue_id,publication_key) VALUES(16,'first','key1'),(17,'second','key2');
        INSERT INTO queue_entries(run_id,issue_id,request,dispatched) VALUES(17,'second','{"shared":{}}',1);
        INSERT INTO gate_decisions(run_id,artifact,revision,gate,outcome,receipt_sha256,held)
            VALUES(5,'receipt','base','build','failed','hash',1);
        INSERT INTO limit_holds(run_id,reason) VALUES(11,'provider limit reached for run attempts (used 4, limit 4)'),
            (21,'provider limit reached for issue tokens (used 42, limit 40)');
        INSERT INTO attempts(id,run_id,status,role,finished_at)
            SELECT id,id,'completed',CASE id WHEN 9 THEN 'plan' WHEN 10 THEN 'review' ELSE 'implement' END,CURRENT_TIMESTAMP
            FROM runs WHERE id IN (9,10,12,19,20);
        INSERT INTO run_retention(run_id,worktree) SELECT 9,worktree FROM reviews;
        INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings,blocking_findings)
            SELECT 10,10,revision,'test','policy',worktree,4,4 FROM reviews WHERE run_id=1;
        INSERT INTO dependency_holds(attempt_id,revision,policy,worktree)
            SELECT 12,revision,policy,worktree FROM reviews WHERE run_id=1;
        INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
            VALUES(10,'ac-1','major','test',1,'Criterion','example','fix'),
             (10,'change-size','major','test',1,'Size','example','fix'),
             (10,lower(hex(zeroblob(32))),'critical','test',1,'Risk','example','fix'),
             (10,'interface-'||lower(hex(zeroblob(32))),'major','test',1,'Contract','example','fix'),
             (12,lower(hex(zeroblob(32))),'critical','test',1,'Dependency','example','fix');
        INSERT INTO team_messages(id,run_id,kind,sender,receiver,topic,reason,evidence)
            VALUES(30,10,'objection','reviewer','implementer','finding:ac-1','Check again','{}');
        INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reply_to,reason,evidence)
            VALUES(10,'answer','implementer','reviewer','finding:ac-1',30,'Already checked','{}');
        INSERT INTO local_reports(run_id,source,document) VALUES(13,'{}','{"kind":"architecture","options":[{"id":"one","title":"First"}]}');
        "#)?;
    db.execute("INSERT INTO technical_plans(run_id,attempt_id,base,policy,context_hash,document,digest,decision)
         SELECT 9,9,revision,'policy','context','{}',?1,'pending' FROM reviews WHERE run_id=1",[digest(b"{}")])?;
    let mut plan = json!({"kind":"product","run":14,"plan":{}});
    let hash = digest(&serde_json::to_vec(&plan)?);
    plan["hash"] = json!(hash);
    db.execute(
        "INSERT INTO local_reports(run_id,source,document) VALUES(14,'{}',?1)",
        [plan.to_string()],
    )?;
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state","provider_limits":{"run":{"attempts":4}}}"#,
    )?;
    questions(root, db)
}

#[test]
fn limit_commands_match_run_show() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    seed(&root, &db)?;
    let run = cli(&root, &["run", "show", "11"], true)?;
    let detail = terminal(&root, &["run", "11"], true)?;
    let stop = run["stop"]["next_step"].as_str().unwrap();
    let args = r#"run raise-limit 11 --scope run --metric attempts --value 8 --operator "$OPERATOR" --reason "$REASON""#;
    assert!(stop.contains(args), "{stop}");
    assert!(!stop.contains("release-limit"), "{stop}");
    for rows in [
        &detail["data"]["run"]["decision"]["options"],
        &detail["data"]["commands"],
    ] {
        assert!(
            rows.as_array().unwrap().iter().any(|row| {
                row["command"]
                    .as_str()
                    .is_some_and(|command| command.ends_with(args))
            }),
            "{rows}"
        );
        assert!(!rows.to_string().contains("release-limit"), "{rows}");
    }
    Ok(())
}

fn identity(path: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

fn questions(root: &Path, db: &Connection) -> Result<()> {
    let conflict = "a".repeat(64);
    let evidence =
        json!({"path":"guide","source_hash":"hash","line":1,"sha256":"hash","quote":"<private>"});
    let report = json!({"revision":"revision","scope":"scope","results":[{"id":conflict,"kind":"asks_for_more",
        "warning":true,"applies":"first","first":evidence,"second":evidence}]});
    db.execute("INSERT INTO instruction_reports(run_id,project,report,question) VALUES(18,'project',?1,?2)",(report.to_string(),conflict))?;
    let source = root.join("source");
    let revision = git(&source, &["rev-parse", "HEAD"])?;
    let tree = git(&source, &["rev-parse", "HEAD^{tree}"])?;
    for id in [19, 20] {
        let document = json!({"result":"needs_input","done":"Ready","questions":[{
            "reason":"changed_scope","question":"Which size?","why":"Size matters",
            "options":["Small","Large"],"recommendation":2}]})
        .to_string();
        let hash = digest(&serde_json::to_vec(&(
            id, id, &revision, &tree, "policy", &document,
        ))?);
        db.execute("INSERT INTO run_questions(run_id,attempt_id,revision,tree,policy,document,digest,over_limit)
            VALUES(?1,?1,?2,?3,'policy',?4,?5,?6)",(id,&revision,&tree,document,hash,id==20))?;
        db.execute(
            "INSERT INTO run_checkpoints(run_id,actor,inputs,progress) VALUES(?1,'example',?2,?3)",
            (
                id,
                json!({"source worktree":source,"policy digest":"policy"}).to_string(),
                json!([{"held_tree":tree}]).to_string(),
            ),
        )?;
        let path = root.join(format!("state/worktrees/run-{id}"));
        git(
            &source,
            &["worktree", "add", "--detach", path.to_str().unwrap()],
        )?;
        let artifacts = root.join(format!("state/artifacts/run-{id}"));
        fs::create_dir_all(&artifacts)?;
        db.execute("INSERT INTO run_retention(run_id,worktree,git_dir,worktree_identity,artifacts_identity)
            VALUES(?1,?2,?3,?4,?5)",(id,path.to_str().unwrap(),git(&path,&["rev-parse","--absolute-git-dir"])?,
            format!("{}:{}",identity(&path)?,identity(&path.join(".git"))?),identity(&artifacts)?))?;
    }
    Ok(())
}

fn refused_approval(decision: &Value) {
    let options = decision["options"].as_array().unwrap();
    let approve = options.iter().find(|o| o["label"] == "Approve").unwrap();
    assert_eq!(approve["refused"], true);
    assert!(approve["command"].is_null());
    assert!(approve["sentence"].is_string());
}

fn check_options(row: &Value) -> Vec<&str> {
    let options = row["options"].as_array().unwrap();
    assert!(!options.is_empty() || row["options_note"].is_string());
    assert!(options.iter().filter(|o| o["recommended"] == true).count() <= 1);
    for option in options {
        assert!(option["refused"].is_boolean());
        assert_eq!(option["recommended"], option["reason"].is_string());
        if option["recommended"] == true {
            assert!(option["command"].is_string());
        }
        assert!(option["sentence"].is_string());
    }
    options
        .iter()
        .map(|o| o["label"].as_str().unwrap())
        .collect()
}

#[test]
fn every_decision_runs_on_a_fresh_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    seed(&root, &db)?;
    let inbox = terminal(&root, &["decisions"], true)?;
    shape::check("decisions", &inbox)?;
    let group = &inbox["data"]["groups"]["blocking"];
    let items = group["items"].as_array().unwrap();
    assert_eq!(group["total"], items.len());
    let mut reasons = BTreeSet::new();
    for (id, code, expected) in [
        (1, "approval", "Approve"),
        (3, "question", "Resume the run"),
        (4, "exception", "Resume the run"),
        (5, "gate_failure", "Register a new run"),
        (9, "technical_plan", "Reject the plan"),
        (10, "changes_required", "Reject as wrong: Risk"),
        (11, "limit", "Raise the limit to 8"),
        (12, "dependency_review", "Accept the risk: Dependency"),
        (13, "architecture_decision", "Accept: First"),
        (14, "product_plan", "Approve the product plan"),
        (15, "integration_conflict", ""),
        (16, "publication", ""),
        (17, "publication", "Run the queue"),
        (18, "question", "Ignore this instruction"),
        (19, "question", "Small"),
        (20, "question", "Read the questions first"),
        (21, "limit", "Release the hold"),
        (22, "approval", "Approve"),
    ] {
        let row = items
            .iter()
            .find(|item| item["run_id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in {group}"));
        assert_eq!(row["decision"]["code"], code);
        reasons.insert(code);
        let detail = terminal(&root, &["run", &id.to_string()], true)?;
        shape::check("run", &detail)?;
        let decision = &detail["data"]["run"]["decision"];
        for key in ["options", "options_note", "question", "blocks", "who"] {
            assert_eq!(row[key], decision[key], "{id}");
        }
        let labels = check_options(row);
        assert!(
            if expected.is_empty() {
                labels.is_empty()
            } else {
                labels.contains(&expected)
            },
            "{id} {labels:?}"
        );
        assert!(!detail.to_string().contains("run cancel"));
        let options = row["options"].to_string();
        match id {
            10 => {
                assert_eq!(options.matches("Reject as wrong").count(), 1);
                assert!(options.contains("$FINDING_SUMMARY"));
                assert!(options.contains("--supersedes 10"));
                assert_eq!(detail["data"]["messages"]["items"][1]["reply_to"], 1);
                let finding = detail["data"]["findings"]["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|f| f["id"] == "ac-1")
                    .unwrap();
                assert_eq!(
                    finding["decider"],
                    "You decide: the reviewer and the builder disagree."
                );
            }
            18 => assert!(!options.contains("allow")),
            19 => {
                assert_eq!(row["question"], "Which size?");
                assert!(options.contains("prefers"));
                assert!(!options.contains("\"recommended\":true"));
            }
            20 => assert!(!options.contains("run answer")),
            21 => assert!(!options.contains("raise-limit")),
            22 => assert!(!options.contains("console approve")),
            _ => {}
        }
        commands(&root, &row["options"])?;
        commands(&root, &detail["data"]["commands"])?;
    }
    assert_eq!(reasons, DECISION_REASONS.iter().copied().collect());
    db.execute_batch("UPDATE queue_entries SET hold_reason='dit_claim_lost' WHERE run_id=17")?;
    assert!(
        !terminal(&root, &["run", "17"], true)?
            .to_string()
            .contains("queue work")
    );
    Ok(())
}

#[test]
fn choices_are_bounded_and_screened() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    seed(&root, &db)?;
    let secret = format!("ghp_{}", "x".repeat(32));
    db.execute("UPDATE runs SET tracker=?1 WHERE id=10", [&secret])?;
    db.execute(
        "UPDATE review_findings SET summary=?1 WHERE id='ac-1'",
        [&secret],
    )?;
    db.execute_batch(r#"
        WITH RECURSIVE extra(i) AS (VALUES(2) UNION ALL SELECT i+1 FROM extra WHERE i<12)
        INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
            SELECT 10,'ac-'||i,'minor','test',1,'Another','example','fix' FROM extra;
        UPDATE reviews SET findings=15 WHERE run_id=10;
        UPDATE overlap_estimates SET report=json_set(report,'$.comparisons[0].order','/private/example');
        UPDATE local_reports SET document='{"kind":"architecture","options":[{"id":"<private>","title":"Option"},{"id":"ok","title":"/private/example"},{"id":"a\u202eb","title":"Direction"}]}' WHERE run_id=13;
        INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reason,evidence)
            VALUES(10,'objection','reviewer','implementer','finding:<private>','Check again','{}');
        "#)?;
    let (revision, tree): (String, String) = db.query_row(
        "SELECT revision,tree FROM run_questions WHERE run_id=19",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let document = json!({"result":"needs_input","done":"Ready","questions":[{
        "reason":"changed_scope","question":"<private>","why":"Size matters",
        "options":["/private/example","a\u{202e}b",secret],"recommendation":1}]})
    .to_string();
    let hash = digest(&serde_json::to_vec(&(
        19, 19, revision, tree, "policy", &document,
    ))?);
    db.execute(
        "UPDATE run_questions SET document=?1,digest=?2 WHERE run_id=19",
        (document, hash),
    )?;
    let run = terminal(&root, &["run", "10"], true)?;
    let decision = &run["data"]["run"]["decision"];
    assert_eq!(
        decision["options"]
            .to_string()
            .matches("Accept the risk")
            .count(),
        10
    );
    assert!(decision["options_note"].as_str().unwrap().contains('5'));
    assert_eq!(run["data"]["findings"]["total"], 15);
    assert_eq!(
        run["data"]["findings"]["items"].as_array().unwrap().len(),
        10
    );
    for reply in [
        run,
        terminal(&root, &["decisions"], true)?,
        terminal(&root, &["now"], true)?,
        terminal(&root, &["run", "19"], true)?,
    ] {
        for hidden in [
            "ghp_",
            "<private>",
            "/private/example",
            "--supersedes",
            "\u{202e}",
            "--accept ab",
        ] {
            assert!(!reply.to_string().contains(hidden), "{hidden}");
        }
    }
    Ok(())
}

#[test]
fn commands_follow_leases_and_current_evidence() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    seed(&root, &db)?;
    let store = Store::open_for_read(&root.join("state/factory.sqlite3"))?;
    let detail =
        |id: &str| -> Result<Value> { Ok(terminal(&root, &["run", id], true)?["data"].clone()) };
    for id in ["1", "10", "11", "19"] {
        let _lease = store.lock_workflow(id.parse()?)?;
        let result = detail(id)?;
        let message = result["run"]["decision"]["options_note"].as_str().unwrap();
        assert!(message.contains("Another command"));
        for forbidden in [
            "console approve",
            "--supersedes",
            "run finding",
            "release-limit",
            "raise-limit",
            "run answer",
        ] {
            assert!(!result.to_string().contains(forbidden));
        }
    }
    let worker = store.lock_queue()?;
    assert!(!detail("17")?.to_string().contains("queue work"));
    drop(worker);
    db.execute_batch(
        "UPDATE review_findings SET status='fixed' WHERE id='two';
        INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reason,evidence,settled)
          VALUES(1,'agreement','owner','reviewer','handover','Done','{}','owner');",
    )?;
    let result = detail("1")?;
    assert!(
        result["run"]["decision"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["label"] == "Approve" && o["recommended"] == true)
    );
    db.execute_batch(
        "UPDATE reviews SET worktree='missing' WHERE run_id=1;
        UPDATE run_stops SET code='secret' WHERE run_id=5;
        UPDATE local_reports SET document=json_set(document,'$.hash','changed') WHERE run_id=14;",
    )?;
    refused_approval(&detail("1")?["run"]["decision"]);
    db.execute_batch("UPDATE technical_plans SET document='[]' WHERE run_id=9")?;
    refused_approval(&detail("9")?["run"]["decision"]);
    assert!(!detail("1")?.to_string().contains("console approve"));
    assert!(!detail("14")?.to_string().contains("report approve"));
    let secret = detail("5")?;
    assert_eq!(secret["run"]["decision"]["options"], json!([]));
    assert!(
        secret["run"]["decision"]["options_note"]
            .as_str()
            .unwrap()
            .contains("possible secret")
    );
    assert_eq!(secret["commands"], json!([]));
    safety::stop(&root.join("state"), "paused")?;
    assert!(!detail("17")?.to_string().contains("queue work"));
    Ok(())
}

#[test]
fn plan_question_names_topics_without_changing_old_or_damaged_plans() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    seed(&root, &db)?;
    let question = || -> Result<Value> {
        Ok(terminal(&root, &["run", "9"], true)?["data"]["run"]["decision"]["question"].clone())
    };
    let original = "Should work follow this technical plan?";
    assert_eq!(question()?, original);
    let plan = json!({"approach":"edit","files":["a.sql"],"reused_code":[],"risks":[],
        "test_plan":["check"],"open_questions":[],"estimated_lines":1,
        "topics":[{"topic":"database","files":["a.sql"]},{"topic":"money","files":["a.sql"]}]})
    .to_string();
    db.execute(
        "UPDATE technical_plans SET document=?1,digest=?2 WHERE run_id=9",
        [&plan, &digest(plan.as_bytes())],
    )?;
    assert_eq!(
        question()?,
        "This plan touches the database and money. Should work follow it?"
    );
    db.execute_batch("UPDATE technical_plans SET document='[]' WHERE run_id=9")?;
    assert_eq!(question()?, original);
    Ok(())
}
