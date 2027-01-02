use super::*;
use metaphor_factory::run::{RunId, RunStatus};
use serde_json::Value;

const MIGRATE: &str = r#"cat >/dev/null
echo change > second.sql
printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"updated"}'"#;
const PAY: &str = r#"cat >/dev/null
echo change > total.rs
printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"updated"}'"#;
const REPAIR_SQL: &str = r#"cat >/dev/null
if test -f answer.txt; then echo change > second.sql; fi
echo answer > answer.txt
printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"updated"}'"#;

struct Reader<'a> {
    plan: &'a Value,
    planning: bool,
    topics: bool,
    finding: bool,
}

impl Adapter for Reader<'_> {
    fn permission_profile(&self, _: bool) -> &'static str {
        "tools-disabled"
    }

    fn require_plan(&mut self, enabled: bool) {
        self.planning = enabled;
    }

    fn require_plan_topics(&mut self, enabled: bool) {
        self.topics = enabled;
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        FixtureProvider {
            script: REVIEW,
            cancel_on_start: None,
        }
        .probe()
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        let output = if self.planning {
            assert_eq!(request.prompt.contains("personal_data"), self.topics);
            self.plan.clone()
        } else {
            assert!(!self.topics);
            if self.finding {
                json!({"summary":"check","findings":[{"severity":"major","category":"logic",
                    "summary":"wrong answer","file":"answer.txt","line":1,
                    "failure_scenario":"bad result","suggested_fix":"correct it"}]})
            } else {
                json!({"summary":"checked","findings":[]})
            }
        };
        let mut command = Command::new("sh");
        command
            .current_dir(request.checkout)
            .args([
                "-c",
                r#"cat >/dev/null; printf '%s\n' '{"event":"started","session":"reader"}' "$1""#,
                "fixture",
            ])
            .arg(json!({"event":"completed","output":output.to_string()}).to_string());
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
    store: Store,
    base: Revision,
    rules: Value,
    plan: Value,
}

impl Case {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let base = initialize_source(&source)?;
        fs::create_dir(source.join(".dit"))?;
        fs::write(source.join(".dit/config.yaml"), "")?;
        fs::write(source.join("scenario"), "review")?;
        let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
        let (mut rules, mut plan) = planning_fixture("automatic");
        rules["write_paths"] = json!(["answer.txt", "first.sql", "second.sql", "total.rs"]);
        rules["planning"] = json!({"topics":{"money":["total.rs"]}});
        plan["topics"] = json!([]);
        Ok(Self {
            root,
            store,
            base,
            rules,
            plan,
        })
    }

    fn register(&self) -> Result<RunId> {
        Ok(self
            .store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id)
    }

    fn start(
        &self,
        run: RunId,
        script: &'static str,
    ) -> Result<workflow::ReviewReady, WorkflowError> {
        let root = self.root.path();
        let source = root.join("source");
        let mut reader = Reader {
            plan: &self.plan,
            planning: false,
            topics: false,
            finding: self.rules["remediation"]["review_rounds"] == 1,
        };
        let result = workflow::execute(
            &self.store,
            &Tracker::Checkout(&source),
            &Inputs {
                run,
                source: &source,
                workspace_root: root,
                expected_base: &self.base,
                scope: Path::new("."),
                state_dir: root,
                environment: "fixture",
                task: "Update the answer",
                brief: None,
                policy: &Policy::decode(&serde_json::to_vec(&self.rules)?)?,
                orcargo: None,
                worker: None,
            },
            &mut FixtureProvider {
                script,
                cancel_on_start: None,
            },
            &mut reader,
            &AtomicBool::new(false),
        );
        assert!(!reader.topics && !reader.planning);
        result
    }

    fn approve(&self, run: RunId) -> Result<Value> {
        assert!(matches!(
            self.start(run, CHANGE),
            Err(WorkflowError::PlanPending)
        ));
        let plan = self.store.audit(run)?.technical_plan.unwrap();
        self.store
            .decide_plan(run, &self.base, &plan.digest, "owner", true)?;
        Ok(serde_json::from_str(&plan.document)?)
    }

    fn held(
        &self,
        run: RunId,
        script: &'static str,
        topic: &str,
        file: &str,
        attempts: usize,
    ) -> Result<()> {
        assert!(matches!(
            self.start(run, script),
            Err(WorkflowError::PlanTopic(_))
        ));
        let audit = self.store.audit(run)?;
        assert!(audit.run.status == RunStatus::GateHeld);
        assert_eq!(audit.attempts.len(), attempts);
        assert_eq!(
            audit.attempts.last().unwrap().role.as_deref(),
            Some("implement")
        );
        let stop = audit.stop.unwrap();
        assert_eq!(stop.code, "plan_topic");
        assert_eq!(
            stop.reason,
            format!("The change touches {topic} ({file}). The plan did not name this.")
        );
        assert!(stop.next_step.contains("run register") && stop.next_step.contains("write_paths"));
        assert!(stop.worktree.is_some());
        if attempts == 2 {
            assert_eq!(audit.gate_decisions.len(), 0);
            assert!(
                !self
                    .root
                    .path()
                    .join(format!("artifacts/run-{}/gate-0.json", run.get()))
                    .exists()
            );
        }
        Ok(())
    }
}

#[test]
fn decisions() -> Result<()> {
    with_fixture_tracker("plan_topics::decisions", || {
        for rule in [
            json!({"always":true}),
            json!({"paths":["answer.txt"]}),
            json!({"above_lines":4}),
            json!({}),
        ] {
            let mut case = Case::new()?;
            case.rules["planning"] = rule;
            case.rules["planning"]["topics"] = json!({});
            if case.rules["planning"] == json!({"topics":{}}) {
                case.plan["open_questions"] = json!(["Which format?"]);
            }
            case.approve(case.register()?)?;
        }
        let mut case = Case::new()?;
        case.plan["topics"] = json!([{"topic":"money","files":["answer.txt"]}]);
        assert_eq!(
            case.approve(case.register()?)?["topics"],
            case.plan["topics"]
        );
        for topics in [
            json!(null),
            json!([]),
            json!([["money", ["answer.txt"]]]),
            json!([{"topic":"unknown","files":["answer.txt"]}]),
            json!([{"topic":"money","files":[]}]),
            json!([{"topic":"money","files":["first.sql"]}]),
            json!([{"topic":"money","files":["answer.txt"]},{"topic":"money","files":["answer.txt"]}]),
        ] {
            let mut case = Case::new()?;
            if topics.is_null() {
                case.plan.as_object_mut().unwrap().remove("topics");
            } else {
                if topics == json!([]) {
                    case.rules["planning"] = json!({});
                }
                case.plan["topics"] = topics;
            }
            assert!(matches!(
                case.start(case.register()?, CHANGE),
                Err(WorkflowError::InvalidPlan)
            ));
        }
        Ok(())
    })
}

#[test]
fn facts_and_recovery() -> Result<()> {
    with_fixture_tracker("plan_topics::facts_and_recovery", || {
        let mut case = Case::new()?;
        case.plan["files"] = json!(["first.sql"]);
        let run = case.register()?;
        assert_eq!(
            case.approve(run)?["topics"],
            json!([{"topic":"database","files":["first.sql"]}])
        );
        case.start(run, MIGRATE)?;
        let mut case = Case::new()?;
        case.plan["files"] = json!(["first.sql"]);
        let run = case.register()?;
        case.approve(run)?;
        case.held(run, PAY, "money", "total.rs", 2)?;

        let case = Case::new()?;
        case.held(case.register()?, MIGRATE, "the database", "second.sql", 2)?;
        let next = case.register()?;
        assert_eq!(
            case.approve(next)?["topics"],
            json!([{"topic":"database","files":["answer.txt"]}])
        );
        case.start(next, MIGRATE)?;
        assert_eq!(case.store.audit(next)?.attempts.len(), 3);
        Ok(())
    })
}

#[test]
fn holds_and_repairs() -> Result<()> {
    with_fixture_tracker("plan_topics::holds_and_repairs", || {
        let case = Case::new()?;
        let db = rusqlite::Connection::open(case.root.path().join("factory.sqlite3"))?;
        for index in 0..3 {
            let run = case.register()?;
            // Simulate a reused issue number with a different stable identity.
            db.execute(
                "UPDATE run_coordination SET issue_id=?1",
                [format!("other-{index}")],
            )?;
            case.held(run, MIGRATE, "the database", "second.sql", 2)?;
        }
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM watchdog_runs WHERE signature IS NULL",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            3
        );
        assert!(!case.root.path().join("stop-all").exists());
        db.execute("UPDATE event_details SET summary='[\"unknown\"]' WHERE event_id IN (SELECT id FROM attempt_events WHERE name='plan_topic_held')", [])?;
        assert!(matches!(
            case.start(case.register()?, CHANGE),
            Err(WorkflowError::InvalidPlan)
        ));

        for review in [false, true] {
            let mut case = Case::new()?;
            case.rules["remediation"] = json!({"gate_attempts":1,"review_rounds":u8::from(review)});
            if !review {
                case.rules["gates"][0]["operation"] =
                    json!({"kind":"native","program":"test","args":["-f","second.sql"]});
            }
            case.held(
                case.register()?,
                REPAIR_SQL,
                "the database",
                "second.sql",
                if review { 4 } else { 3 },
            )?;
        }
        Ok(())
    })
}

#[test]
fn automatic_series_and_stale_document() -> Result<()> {
    with_fixture_tracker("plan_topics::automatic_series_and_stale_document", || {
        let mut case = Case::new()?;
        case.rules["change_size"] = json!({"target":{"lines":1}});
        let run = case.register()?;
        case.start(run, CHANGE)?;
        assert_eq!(case.store.audit(run)?.attempts[0].templates.len(), 0);
        let mut case = Case::new()?;
        case.rules["prompts"] = json!({});
        case.rules["change_size"] = json!({"target":{"lines":500}});
        case.plan = sliced_proposal();
        case.plan["topics"] = json!([]);
        let run = case.register()?;
        let first = case.start(run, CHANGE)?;
        let audit = case.store.audit(run)?;
        assert_eq!(audit.technical_plan.unwrap().decision, "automatic");
        assert!(
            audit.attempts[0]
                .templates
                .iter()
                .any(|t| t.id == "plan-topics")
        );
        case.store.approve(run, first.tested.clone(), "owner")?;
        command(
            &case.root.path().join("source"),
            "git",
            &["merge", "--ff-only", first.tested.as_str()],
        )?;
        case.base = first.tested;
        let next = case.store.next_slice(run, &case.base, None)?.id;
        let second = case.start(next, r#"cat >/dev/null; echo another >>answer.txt; printf '%s\n' '{"event":"started","session":"writer"}' '{"event":"completed","output":"updated"}'"#)?;

        case.store.approve(next, second.tested.clone(), "owner")?;
        command(
            &case.root.path().join("source"),
            "git",
            &["merge", "--ff-only", second.tested.as_str()],
        )?;
        case.base = second.tested;
        let last = case.store.next_slice(next, &case.base, None)?.id;
        change_root_question(&case)?;
        assert!(matches!(
            case.start(last, CHANGE),
            Err(WorkflowError::StalePlan)
        ));

        let mut case = Case::new()?;
        case.plan["files"] = json!(["first.sql"]);
        let run = case.register()?;
        case.approve(run)?;
        rusqlite::Connection::open(case.root.path().join("factory.sqlite3"))?.execute(
            "UPDATE technical_plans SET document=json_remove(document,'$.topics')",
            [],
        )?;
        assert!(matches!(
            case.start(run, CHANGE),
            Err(WorkflowError::StalePlan)
        ));
        Ok(())
    })
}

// Even a matching digest cannot make an automatic plan with questions eligible.
fn change_root_question(case: &Case) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let mut document = case.plan.clone();
    document["open_questions"] = json!(["Which layout?"]);
    let text = document.to_string();
    let mut digest = String::new();
    for byte in Sha256::digest(text.as_bytes()) {
        write!(digest, "{byte:02x}")?;
    }
    rusqlite::Connection::open(case.root.path().join("factory.sqlite3"))?.execute(
        "UPDATE technical_plans SET document=?1,digest=?2",
        [text, digest],
    )?;
    Ok(())
}
