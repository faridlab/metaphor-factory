use super::*;
use crate::run::TaskRef;
use crate::workflow::scripted::{Script, initialize};
use anyhow::Result;
use serde_json::{Value, json};

struct Fixture {
    root: tempfile::TempDir,
    source: PathBuf,
    base: Revision,
    store: Store,
    id: RunId,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        initialize(&source)?;
        fs::create_dir(source.join("rules"))?;
        fs::write(
            source.join("rules/access"),
            "guests = allow\nexports = public\nlogging = raw\nexample_only = public\n",
        )?;
        fs::write(source.join("template.md"), "# Draft\n{{report}}\n")?;
        fs::write(source.join("decision.md"), "Keep existing decisions.\n")?;
        let base = commit(&source)?;
        let store = Store::open_for_write(&root.path().join("state.sqlite3"))?;
        let id = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        Ok(Self {
            root,
            source,
            base,
            store,
            id,
        })
    }

    fn policy(&self, security: bool) -> Result<Policy> {
        Ok(Policy::decode(&serde_json::to_vec(
            &self.settings(security),
        )?)?)
    }

    fn settings(&self, security: bool) -> Value {
        let mut doc =
            json!({"version":1,"attempts":1,"write_paths":[],"timeout_seconds":120,"gates":[]});
        if security {
            doc["workflow"] = json!("security.v1");
            doc["security"] =
                json!({"revision":self.base,"folders":["rules"],"checks":["defaults"]});
            doc["gates"] = json!([{"name":"defaults","operation":{"kind":"native","program":"sh",
                "args":["-c","test ! -e answer && test -f rules/access && echo scoped"]}}]);
        } else {
            doc["workflow"] = json!("architecture.v1");
            doc["architecture"] =
                json!({"documents":["answer","decision.md"],"template":"template.md"});
        }
        doc
    }

    fn exercise(&self, policy: &Policy, first: &[&str], second: &[&str]) -> Result<()> {
        self.exercise_task(
            policy,
            "How should the local web interface render pages?",
            first,
            second,
        )
    }

    fn exercise_task(
        &self,
        policy: &Policy,
        task: &str,
        first: &[&str],
        second: &[&str],
    ) -> Result<()> {
        let input = Inputs {
            run: self.id,
            source: &self.source,
            workspace_root: self.root.path(),
            expected_base: &self.base,
            scope: Path::new("."),
            state_dir: self.root.path(),
            environment: "fixture",
            task,
            brief: None,
            policy,
            orcargo: None,
            worker: None,
        };
        let mut author = script(first);
        let mut critic = script(second);
        generate(
            &self.store,
            &input,
            &mut author,
            &mut critic,
            &AtomicBool::new(false),
            &product::Sample,
        )?;
        let prompts = author.prompts.borrow();
        assert!(prompts[0].contains("Never run attacks"));
        if let Some(text) = policy
            .workspace_rules
            .as_ref()
            .and_then(|r| r.guidance.as_deref())
        {
            assert!(
                prompts
                    .iter()
                    .chain(critic.prompts.borrow().iter())
                    .all(|p| p.contains(text))
            );
        }
        if policy.document.security.is_some() {
            assert!(prompts[0].contains("scoped"));
            assert!(!prompts[0].contains("Keep existing decisions"));
        }
        assert_eq!(critic.prompts.borrow().len(), second.len());
        for prompt in prompts.iter().skip(1).chain(critic.prompts.borrow().iter()) {
            assert!(!prompt.contains("refused-only"));
        }
        assert_eq!(self.store.run(self.id)?.status.as_str(), "report_ready");
        assert_eq!(git::status(&self.source)?.len(), 0);
        assert_eq!(
            fs::read_to_string(self.source.join("decision.md"))?,
            "Keep existing decisions.\n"
        );
        Ok(())
    }
}

fn commit(source: &Path) -> Result<Revision> {
    git::output(source, &["add", "."])?;
    git::output(source, &["commit", "-qm", "rules"])?;
    Ok(git::text(source, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

fn script<'a>(scripts: &'a [&'a str]) -> Script<'a> {
    Script {
        scripts,
        prompts: std::cell::RefCell::default(),
    }
}

fn proposal() -> Value {
    json!({"options":[
        {"id":"html","description":"Render on the server","cost":"templates","risk":"reloads","tasks":["Build page"]},
        {"id":"client","description":"Render in the browser","cost":"bundle","risk":"tooling","tasks":["Build client"]}],
        "assumption":"Readers need only static status","recommendation":"html",
        "evidence":[{"file":"answer","line":1}]})
}

const CRITIC: &str =
    r#"{"challenge":"Live updates may be needed","reason":"Readers monitor runs"}"#;

#[test]
fn report_keeps_workspace_guidance_for_both_roles() -> Result<()> {
    let case = Fixture::new()?;
    let mut policy = case.policy(false)?;
    let entry: crate::workspace_rules::Entry = serde_json::from_value(json!({
        "guidance":"rules.md", "protected_paths":["answer"], "dependency_review":true
    }))?;
    fs::write(case.root.path().join("rules.md"), "Use plain examples.")?;
    let rules = entry.resolve("studio", &case.root.path().join("factory.json"))?;
    let expected = json!(rules);
    policy.bind_workspace(Some(rules))?;
    let choice = proposal().to_string();
    case.exercise(&policy, &[&choice, &choice], &[CRITIC])?;
    assert_eq!(
        case.store.local_report(case.id)?["workspace_rules"],
        expected
    );
    Ok(())
}

#[test]
fn report_policies_have_a_closed_sequence_and_scope() -> Result<()> {
    let case = Fixture::new()?;
    for security in [false, true] {
        let plan = serde_json::to_value(case.policy(security)?.plan())?;
        let steps = plan["steps"].as_array().ok_or(InvalidReport)?;
        let kinds: Vec<_> = steps
            .iter()
            .filter_map(|step| step["kind"].as_str())
            .collect();
        assert_eq!(plan["implementation_attempts"], 0);
        assert!(plan.get("blocking_severity").is_none());
        if security {
            assert_eq!(
                kinds,
                ["collect", "native_gate", "audit", "disprove", "report"]
            );
        } else {
            assert_eq!(kinds, ["collect", "proposal", "critique", "report"]);
        }
        let mut settings = case.settings(security);
        settings["write_paths"] = json!(["rules"]);
        assert!(Policy::decode(&serde_json::to_vec(&settings)?).is_err());
    }
    for (field, value) in [
        ("folders", json!(["../rules"])),
        ("checks", json!(["other"])),
        ("revision", json!("HEAD")),
    ] {
        let mut settings = case.settings(true);
        settings["security"][field] = value;
        assert!(Policy::decode(&serde_json::to_vec(&settings)?).is_err());
    }
    Ok(())
}

#[test]
fn architecture_requires_distinct_choices_and_real_evidence() -> Result<()> {
    for (key, value) in [
        ("options", json!([proposal()["options"][0]])),
        (
            "options",
            json!([proposal()["options"][0], proposal()["options"][0]]),
        ),
        ("recommendation", json!("missing")),
        ("evidence", json!([{"file":"missing","line":1}])),
        ("evidence", json!([{"file":"answer","line":2}])),
        ("assumption", json!("bad\u{1b}text")),
        ("assumption", json!("-----BEGIN PRIVATE KEY-----")),
        ("assumption", json!("x".repeat(33000))),
    ] {
        let case = Fixture::new()?;
        let mut bad = proposal();
        bad[key] = value;
        let bad = bad.to_string();
        assert!(
            case.exercise(&case.policy(false)?, &[&bad, &bad], &[CRITIC])
                .is_err()
        );
        assert!(case.store.local_report(case.id).is_err());
    }
    Ok(())
}

#[test]
fn mixed_evidence_keeps_only_verified_links_in_the_draft_and_critique() -> Result<()> {
    let case = Fixture::new()?;
    let mut first = proposal();
    first["evidence"]
        .as_array_mut()
        .ok_or(InvalidReport)?
        .push(json!({"file":"refused-only","line":1}));
    let mut last = proposal();
    last["evidence"]
        .as_array_mut()
        .ok_or(InvalidReport)?
        .push(json!({"file":"answer","line":8}));
    case.exercise(
        &case.policy(false)?,
        &[&first.to_string(), &last.to_string()],
        &[CRITIC],
    )?;
    let report = case.store.local_report(case.id)?;
    assert_eq!(report["proposal"]["evidence"], proposal()["evidence"]);
    assert_eq!(report["evidence"], proposal()["evidence"]);
    assert_eq!(report["refused"][0]["file"], "refused-only");
    assert_eq!(report["refused"][0]["stage"], "proposal");
    assert_eq!(report["refused"][1]["line"], 8);
    assert_eq!(report["refused"][1]["stage"], "report");
    let draft = fs::read_to_string(case.root.path().join("report-1.md"))?;
    assert!(draft.contains("answer#L1"));
    assert!(!draft.contains("answer#L8"));
    Ok(())
}

#[test]
fn final_report_still_requires_valid_choices_and_at_least_one_link() -> Result<()> {
    for field in ["evidence", "options"] {
        let case = Fixture::new()?;
        let mut last = proposal();
        last[field] = json!([]);
        assert!(
            case.exercise(
                &case.policy(false)?,
                &[&proposal().to_string(), &last.to_string()],
                &[CRITIC]
            )
            .is_err()
        );
        assert!(case.store.local_report(case.id).is_err());
    }
    Ok(())
}

#[test]
fn owner_choice_controls_idempotent_followups_and_keeps_rejection() -> Result<()> {
    for choice in [None, Some("client")] {
        let case = Fixture::new()?;
        let doc = proposal().to_string();
        case.exercise(&case.policy(false)?, &[&doc, &doc], &[CRITIC])?;
        let store = &case.store;
        let id = case.id;
        assert_eq!(store.queue_decisions()?.len(), 1);
        let draft = fs::read_to_string(case.root.path().join("report-1.md"))?;
        assert!(draft.starts_with("# Draft"));
        assert!(draft.contains("answer#L1"));
        assert!(follow(store, id, |_, _, _, _| unreachable!()).is_err());
        assert!(
            store
                .decide_report(id, Some("absent"), "owner", "unknown")
                .is_err()
        );
        assert!(store.decide_report(id, choice, "owner", "").is_err());
        store.decide_report(id, choice, "owner", "Need updates")?;
        assert!(store.decide_report(id, None, "owner", "Again").is_err());
        assert_eq!(store.queue_decisions()?.len(), 0);
        let report = store.local_report(id)?;
        assert_eq!(report["decision"]["reason"], "Need updates");
        let mut sent = Vec::new();
        for _ in 0..2 {
            let result = follow(store, id, |_, title, body, _| {
                sent.push(format!("{title} {body}"));
                Ok("#2".into())
            });
            assert_eq!(result.is_ok(), choice.is_some());
        }
        if choice.is_some() {
            assert_eq!(sent.len(), 1);
            assert!(sent[0].contains("Build client"));
            assert!(sent[0].contains("report show 1"));
        } else {
            assert_eq!(report["decision"]["status"], "rejected");
            assert_eq!(sent.len(), 0);
        }
    }
    Ok(())
}

fn faults() -> Value {
    let findings: Vec<_> = ["Guest access", "Public export", "Raw logs", "Sample rule"]
        .into_iter()
        .enumerate()
        .map(|(i, title)| {
            json!({"title":title,"severity":"high","file":"rules/access","line":i+1,
                "attack_path":"Unexpected reader sees data","proof":"Unsafe default"})
        })
        .collect();
    json!({"findings":findings})
}

const ACTIVE: &str = r#"{"verdicts":[{"id":1,"disproved":false,"reason":"Active rule"}]}"#;

#[test]
fn refuse_bad_findings_locally_before_critique_and_followups() -> Result<()> {
    let case = Fixture::new()?;
    let mut doc = faults();
    let rows = doc["findings"].as_array_mut().ok_or(InvalidReport)?;
    rows[0]["attack_path"] = json!(" ");
    rows[1]["file"] = json!("answer");
    rows[2]["line"] = json!(5);
    let mut missing = rows[0].clone();
    missing
        .as_object_mut()
        .ok_or(InvalidReport)?
        .remove("attack_path");
    rows.insert(0, missing);
    for row in &mut rows[..4] {
        row["title"] = json!("refused-only");
    }
    case.exercise(&case.policy(true)?, &[&doc.to_string()], &[ACTIVE])?;
    let report = case.store.local_report(case.id)?;
    assert_eq!(report["findings"].as_array().ok_or(InvalidReport)?.len(), 1);
    assert_eq!(report["findings"][0]["id"], 1);
    let refused = report["refused"].as_array().ok_or(InvalidReport)?;
    assert_eq!(refused.len(), 4);
    for (row, reason) in refused
        .iter()
        .zip(["attack path", "attack path", "scope", "line"])
    {
        assert_eq!(row["title"], "refused-only");
        assert!(row["reason"].as_str().is_some_and(|s| s.contains(reason)));
        assert!(row.get("status").is_none());
    }
    let summary = case.store.audit(case.id)?.report.ok_or(InvalidReport)?;
    assert_eq!(summary["open_high"], 1);
    assert_eq!(summary["refused"], 4);
    assert!(!summary.to_string().contains("refused-only"));
    let mut created = 0;
    follow(&case.store, case.id, |_, title, body, _| {
        assert!(!format!("{title} {body}").contains("refused-only"));
        created += 1;
        Ok("#2".into())
    })?;
    assert_eq!(created, 1);
    Ok(())
}

#[test]
fn all_refused_skips_critic_and_tracker() -> Result<()> {
    let case = Fixture::new()?;
    let mut doc = faults();
    doc["findings"][0]["line"] = json!(0);
    doc["findings"][1]["line"] = json!(-1);
    doc["findings"][2]["attack_path"] = Value::Null;
    doc["findings"][3]["attack_path"] = json!("");
    case.exercise(&case.policy(true)?, &[&doc.to_string()], &[])?;
    let summary = case.store.audit(case.id)?.report.ok_or(InvalidReport)?;
    assert_eq!(summary["open_high"], 0);
    assert_eq!(summary["refused"], 4);
    follow(&case.store, case.id, |_, _, _, _| unreachable!())?;
    Ok(())
}

#[test]
fn unsafe_replies_and_incomplete_refutations_still_abort() -> Result<()> {
    for text in [
        "-----BEGIN PRIVATE KEY-----".to_owned(),
        "x".repeat(33_000),
        "bad\u{1b}".into(),
    ] {
        let case = Fixture::new()?;
        let mut doc = faults();
        doc["findings"][0]["file"] = json!("answer");
        doc["findings"][0]["proof"] = json!(text);
        assert!(
            case.exercise(&case.policy(true)?, &[&doc.to_string()], &[])
                .is_err()
        );
        assert!(case.store.local_report(case.id).is_err());
    }
    for reply in ["{broken".to_owned(), faults().to_string()] {
        let case = Fixture::new()?;
        assert!(
            case.exercise(&case.policy(true)?, &[&reply], &[r#"{"verdicts":[]}"#])
                .is_err()
        );
        assert!(case.store.local_report(case.id).is_err());
    }
    Ok(())
}

#[test]
fn audit_keeps_disproof_local_and_requires_verified_fix() -> Result<()> {
    let case = Fixture::new()?;
    let policy = case.policy(true)?;
    let verdicts: Vec<_> = (1..=4)
        .map(|id| {
            json!({"id":id,"disproved":id==4,
        "reason":if id==4 {"Only an example"} else {"Active rule"}})
        })
        .collect();
    case.exercise(
        &policy,
        &[&faults().to_string()],
        &[&json!({"verdicts":verdicts}).to_string()],
    )?;
    let store = &case.store;
    let id = case.id;
    let report = store.local_report(id)?;
    assert_eq!(report["findings"][3]["status"], "disproved");
    assert_eq!(report["findings"][3]["reason"], "Only an example");
    assert_eq!(
        store.audit(id)?.report.ok_or(InvalidReport)?["open_high"],
        3
    );
    assert!(store.decide_report(id, None, "owner", "fixed").is_err());
    let mut outgoing = serde_json::to_string(&store.audit(id)?)?;
    let mut count = 0;
    follow(store, id, |_, title, body, _| {
        count += 1;
        outgoing.push_str(title);
        outgoing.push_str(body);
        Ok(format!("#{count}"))
    })?;
    assert_eq!(count, 3);
    for private in [
        "Guest access",
        "Public export",
        "Raw logs",
        "rules/access",
        "Unexpected reader",
    ] {
        assert!(!outgoing.contains(private));
    }
    let check = |revision: &Revision, responses: &[&str]| {
        store.recheck_report(
            id,
            1,
            revision,
            &policy,
            &mut script(responses),
            &AtomicBool::new(false),
        )
    };
    assert!(check(&case.base, &[]).is_err());
    fs::write(
        case.source.join("rules/access"),
        "guests = deny\nexports = public\nlogging = raw\nexample_only = public\n",
    )?;
    let later = commit(&case.source)?;
    assert!(check(&later, &[r#"{"fixed":true}"#]).is_err());
    assert!(
        check(
            &later,
            &[r#"{"fixed":true,"file":"rules/access","line":2,"proof":"Unchanged"}"#]
        )
        .is_err()
    );
    assert_eq!(store.local_report(id)?["findings"][0]["status"], "open");
    check(
        &later,
        &[r#"{"fixed":true,"file":"rules/access","line":1,"proof":"Guest access denied"}"#],
    )?;
    let report = store.local_report(id)?;
    assert_eq!(report["findings"][0]["status"], "fixed");
    assert_eq!(report["findings"][0]["receipt"]["revision"], later.as_str());
    assert_eq!(report["findings"][1]["status"], "open");
    Ok(())
}

impl Fixture {
    fn audit_one(&self, index: usize) -> Result<()> {
        let doc = json!({"findings":[faults()["findings"][index]]});
        self.exercise(&self.policy(true)?, &[&doc.to_string()], &[ACTIVE])
    }

    fn verify(&self, revision: &Revision, reply: &str) -> Result<bool> {
        self.store.recheck_report(
            self.id,
            1,
            revision,
            &self.policy(true)?,
            &mut script(&[reply]),
            &AtomicBool::new(false),
        )
    }
}

#[test]
fn pure_deletion_accepts_either_neighbor_but_no_distant_line() -> Result<()> {
    for line in [1, 2] {
        let case = Fixture::new()?;
        case.audit_one(1)?;
        fs::write(
            case.source.join("rules/access"),
            "guests = allow\nlogging = raw\nexample_only = public\n",
        )?;
        let revision = commit(&case.source)?;
        let reply = |number| {
            json!({"fixed":true,"file":"rules/access","line":number,"proof":"Export rule removed"})
                .to_string()
        };
        assert!(case.verify(&revision, &reply(3)).is_err());
        assert!(case.verify(&revision, &reply(line))?);
        assert_eq!(
            case.store.local_report(case.id)?["findings"][0]["status"],
            "fixed"
        );
    }
    Ok(())
}

#[test]
fn deletion_of_the_only_scoped_file_requires_the_original_path() -> Result<()> {
    let case = Fixture::new()?;
    case.audit_one(0)?;
    fs::remove_file(case.source.join("rules/access"))?;
    fs::remove_file(case.source.join("answer"))?;
    let revision = commit(&case.source)?;
    let reply = |file: &str| {
        json!({"fixed":true,"file":file,"line":1,"proof":"Rule file removed"}).to_string()
    };
    assert!(case.verify(&revision, &reply("answer")).is_err());
    assert!(case.verify(&revision, &reply("rules/access"))?);
    let report = case.store.local_report(case.id)?;
    assert_eq!(
        report["findings"][0]["receipt"]["revision"],
        revision.as_str()
    );
    Ok(())
}

#[test]
fn negative_receipt_survives_invalid_reply_and_later_fix() -> Result<()> {
    let case = Fixture::new()?;
    case.audit_one(0)?;
    fs::write(case.source.join("answer"), "unrelated edit")?;
    let later = commit(&case.source)?;
    let negative = r#"{"fixed":false,"file":"rules/access","line":1,"proof":"Guest rule remains"}"#;
    assert!(!case.verify(&later, negative)?);
    let report = case.store.local_report(case.id)?;
    let row = &report["findings"][0];
    assert_eq!(row["status"], "open");
    assert_eq!(row["receipt"]["revision"], later.as_str());
    assert!(row["receipt"]["attempt"].as_i64().is_some());
    assert_eq!(row["receipt"]["evidence"]["proof"], "Guest rule remains");
    assert!(case.verify(&later, r#"{"fixed":false}"#).is_err());
    assert!(
        case.verify(&later, &negative.replace("rules/access", "answer"))
            .is_err()
    );
    assert_eq!(case.store.local_report(case.id)?, report);
    fs::write(case.source.join("rules/access"), "guests = deny\n")?;
    let fixed = commit(&case.source)?;
    assert!(case.verify(
        &fixed,
        r#"{"fixed":true,"file":"rules/access","line":1,"proof":"Guest access denied"}"#
    )?);
    let report = case.store.local_report(case.id)?;
    let receipts = report["findings"][0]["receipts"]
        .as_array()
        .ok_or(InvalidReport)?;
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[0], row["receipt"]);
    assert_eq!(receipts[1]["revision"], fixed.as_str());
    Ok(())
}

#[test]
fn ordinary_policy_has_no_report_steps_or_new_fields() -> Result<()> {
    let policy = Policy::decode(
        br#"{"version":1,"attempts":1,"write_paths":["src"],"timeout_seconds":5,
        "gates":[{"name":"test","operation":{"kind":"native","program":"true","args":[]}}]}"#,
    )?;
    let plan = serde_json::to_value(policy.plan())?;
    assert!(!policy.is_report());
    assert!(plan.get("workflow").is_none());
    assert_eq!(plan["steps"][0]["kind"], "implement");
    assert!(!plan.to_string().contains("report_ready"));
    let fixture = Fixture::new()?;
    let source = &fixture.source;
    let scope = Path::new(".");
    let base = fixture.base.as_str();
    let mut expected = crate::context::implementation(source, scope, base, "task", None, 0)?;
    crate::scoped_prompt::add(&mut expected, "src");
    let actual = policy.implementation_context(source, scope, base, "task", None)?;
    assert_eq!(actual.prompt, expected.prompt);
    let audit = serde_json::to_value(fixture.store.audit(fixture.id)?)?;
    assert!(audit.get("report").is_none());
    Ok(())
}

#[test]
fn report_adapters_disable_tools_and_restore_ordinary_contracts() -> Result<()> {
    let request = Request {
        role: Role::Implement,
        checkout: Path::new("."),
        prompt: "sample",
    };
    let mut codex = crate::codex::Codex::default();
    codex.require_report(true);
    let call = codex.prepare_probed(&request, None, false)?;
    let args: Vec<_> = call.command.get_args().collect();
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--sandbox", "read-only"])
    );
    assert!(
        codex
            .decode(r#"{"type":"item.started","item":{"type":"command_execution"}}"#)
            .is_err()
    );
    codex.require_report(false);
    assert_eq!(codex.permission_profile(false), "workspace-write");

    let mut claude = crate::claude::Claude::default();
    claude.require_report(true);
    let review = Request {
        role: Role::Review,
        ..request
    };
    let call = claude.prepare_probed(&review, None, false)?;
    let args: Vec<_> = call.command.get_args().collect();
    assert!(args.windows(2).any(|pair| pair == ["--tools", ""]));
    assert!(!call.command.get_args().any(|arg| arg == "--json-schema"));
    let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"{}"}"#;
    assert!(claude.decode(result)?.is_some());
    assert!(
        claude
            .decode(r#"{"type":"assistant","message":{"content":[{"type":"tool_use"}]}}"#)
            .is_err()
    );
    claude.require_report(false);
    let call = claude.prepare_probed(&review, None, false)?;
    assert!(call.command.get_args().any(|arg| arg == "--json-schema"));
    Ok(())
}

#[test]
fn dirty_checkout_stops_before_any_provider_call() -> Result<()> {
    let case = Fixture::new()?;
    fs::write(case.source.join("answer"), "pending edit")?;
    assert!(case.exercise(&case.policy(false)?, &[], &[]).is_err());
    assert_eq!(
        fs::read_to_string(case.source.join("answer"))?,
        "pending edit"
    );
    assert!(case.store.local_report(case.id).is_err());
    Ok(())
}

mod product;

mod rewrite;
