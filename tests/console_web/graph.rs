use super::{Command, ESCAPED, HOSTILE, Result, Server, ensure, fs, json, seed};
use serde_json::Value;

fn policy(id: &str) -> Value {
    let mut settings = json!({"version":1,"workflow":id,"attempts":1,"timeout_seconds":20,
        "write_paths":[],"gates":[{"name":"test","operation":{"kind":"native","program":"true","args":[]}}]});
    match id {
        "architecture.v1" => {
            settings["architecture"] = json!({"documents":["notes.md"],"template":"template.md"});
            settings["gates"] = json!([]);
        }
        "security.v1" => {
            settings["security"] =
                json!({"revision":"a".repeat(40),"folders":["src"],"checks":["test"]});
        }
        "product.v1" => {
            settings["product"] = json!({"documents":["notes.md"],"allowed_paths":["src"]});
        }
        "rewrite.v1" => {
            settings["rewrite"] = json!({"files":["src"]});
            settings["gates"] = json!([]);
        }
        "feature.v1" => settings["write_paths"] = json!(["src"]),
        "refactor.v1" => {
            settings["write_paths"] = json!(["src", "tests"]);
            settings["refactor"] = json!({"test_paths":["tests"],"gates":["test"]});
        }
        "bugfix.v1" => {
            settings["write_paths"] = json!(["src", "tests"]);
            settings["bugfix"] = json!({"test_paths":["tests"],"gate":"test",
                "runner":{"kind":"expected_text","failed":"broken","passed":"fixed"}});
        }
        _ => panic!("missing test policy for {id}"),
    }
    settings
}

#[test]
fn graph_and_list_follow_the_cli_plan_for_every_shipped_workflow() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("policy.json");
    for entry in fs::read_dir("workflows")? {
        let file: Value = serde_json::from_slice(&fs::read(entry?.path())?)?;
        let id = file["id"].as_str().unwrap();
        fs::write(&path, policy(id).to_string())?;
        let cli = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(dir.path())
            .args(["plan", "--policy", "policy.json"])
            .output()?;
        ensure!(
            cli.status.success(),
            "{}",
            String::from_utf8_lossy(&cli.stderr)
        );
        let plan: Value = serde_json::from_slice(&cli.stdout)?;
        let server = Server::with_args(dir.path(), &["--policy", path.to_str().unwrap()])?;
        let page = server.request("GET", "/workflows/plan", &server.cookie()?)?;
        let steps = plan["steps"].as_array().unwrap();
        for section in [
            page.split_once("<svg")
                .unwrap()
                .1
                .split_once("</svg>")
                .unwrap()
                .0,
            page.split_once("<ol")
                .unwrap()
                .1
                .split_once("</ol>")
                .unwrap()
                .0,
        ] {
            assert_eq!(section.matches("data-step=").count(), steps.len(), "{id}");
            let mut rest = section;
            for step in steps {
                let marker = format!(
                    "data-step={} data-kind={} data-after=\"{}\"",
                    step["id"],
                    step["kind"],
                    step["depends_on"].as_str().unwrap_or_default()
                );
                rest = rest
                    .split_once(&marker)
                    .unwrap_or_else(|| panic!("{id} missing {marker}"))
                    .1;
                assert!(rest.contains(step["name"].as_str().unwrap()));
            }
        }
    }
    Ok(())
}

#[test]
fn candidate_comparison_is_read_only_and_escapes_names() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("draft.json");
    let mut candidate: Value =
        serde_json::from_str(include_str!("../../workflows/feature.v1.json"))?;
    candidate["version"] = json!("2");
    candidate["limits"] = json!({"attempts":1});
    let steps = candidate["steps"].as_array_mut().unwrap();
    steps.pop();
    steps.insert(
        2,
        json!({"id":"extra","kind":"gates","gate":HOSTILE,"after":["implement"]}),
    );
    steps[3]["after"] = json!(["extra"]);
    fs::write(&path, candidate.to_string())?;
    let server = Server::with_args(dir.path(), &["--candidate", path.to_str().unwrap()])?;
    let cookie = server.cookie()?;
    let catalogue = server.request("GET", "/workflows", &cookie)?;
    let start = catalogue
        .split_once(">feature.v1 · version 1</a>")
        .unwrap()
        .0
        .rsplit_once("/workflows/")
        .unwrap()
        .1
        .trim_end_matches('"');
    let detail = server.request("GET", &format!("/workflows/{start}"), &cookie)?;
    assert!(detail.contains("workflow edit-check feature.v1") && detail.contains("<pre"));
    let route = format!("/workflows/{start}/candidate");
    let page = server.request("GET", &route, &cookie)?;
    for label in [
        "Added · extra",
        "Removed · integrate",
        "Changed · gates",
        "Added limit attempts",
        "Removed transition implement → gates",
        "Added transition extra → gates",
        ESCAPED,
    ] {
        assert!(page.matches(label).count() >= 2, "{label}");
    }
    assert!(!page.contains("<script") && !page.contains("<form"));
    assert!(
        server
            .request("POST", &route, &cookie)?
            .starts_with("HTTP/1.1 405 ")
    );
    assert_eq!(fs::read_to_string(path)?, candidate.to_string());
    assert!(!dir.path().join("state").exists());
    Ok(())
}

#[test]
fn run_uses_saved_version_and_shows_the_held_step_and_reason() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let db = seed(&state.join("factory.sqlite3"))?;
    let artifacts = state.join("artifacts/run-3");
    fs::create_dir_all(&artifacts)?;
    let source = include_str!("../../workflows/feature.v1.json")
        .replace("\"version\": \"1\"", "\"version\": \"old\"")
        .replace("\"approve\"", "\"authorize\"");
    let draft = dir.path().join("old.json");
    fs::write(&draft, source)?;
    let mut settings = policy("feature.v1");
    settings["gates"] = json!([
        {"name":"unused","operation":{"kind":"native","program":"true","args":[]}},
        {"name":"test","operation":{"kind":"native","program":"true","args":[]}}
    ]);
    let plan = metaphor_factory::workflow::definition::preview(
        &serde_json::to_vec(&settings)?,
        Some(&metaphor_factory::workflow::definition::File::candidate(
            &draft,
        )?),
        &[],
        &metaphor_factory::registry::Registry::default(),
        &[],
        None,
        false,
    )?;
    fs::write(artifacts.join("plan.json"), plan.to_string())?;
    db.execute_batch(
        "UPDATE runs SET status='gate_held' WHERE id=3;
        INSERT INTO gate_decisions(run_id,artifact,revision,gate,outcome,reason,receipt_sha256,held)
        VALUES (3,'a','rev','unused','skipped','outside scope','hash',0),
               (3,'b','rev','test','failed','base check unavailable','hash',1);",
    )?;
    let server = Server::start(dir.path())?;
    let page = server.request("GET", "/runs/3?after=999", &server.cookie()?)?;
    for label in [
        "feature.v1 · version old",
        "Held at gate-1 · test · base check unavailable",
        "Finished · implement",
        "Skipped · gate-0",
        "Waiting · gate-1",
        "Pending · authorize",
    ] {
        assert!(page.contains(label), "{label}");
    }
    assert!(!page.contains("data-step=\"approve\""));
    Ok(())
}

#[test]
fn implicit_policy_keeps_its_plan_and_waits_at_the_saved_planning_step() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let db = seed(&state.join("factory.sqlite3"))?;
    let artifacts = state.join("artifacts/run-2");
    fs::create_dir_all(&artifacts)?;
    let mut settings = policy("feature.v1");
    settings.as_object_mut().unwrap().remove("workflow");
    settings["planning"] = json!({"always":true});
    let bytes = serde_json::to_vec(&settings)?;
    let original = metaphor_factory::workflow::Policy::decode(&bytes)?;
    let plan = serde_json::to_value(original.plan())?;
    assert!(plan.get("workflow").is_none());
    let file = include_str!("../../workflows/feature.v1.json");
    let inputs = json!({"workflow definition":file,"policy digest":plan["policy"]});
    db.execute(
        "INSERT INTO run_checkpoints(run_id,actor,inputs) VALUES(2,'owner',?1)",
        [inputs.to_string()],
    )?;
    db.execute_batch("UPDATE runs SET status='gate_held' WHERE id=2;
        INSERT INTO attempts(id,run_id,status,role) VALUES(2,2,'completed','plan');
        INSERT INTO technical_plans(run_id,attempt_id,base,policy,context_hash,document,digest,decision)
        VALUES(2,2,'base','policy','hash','{}','digest','pending');")?;
    let saved = artifacts.join("plan.json");
    fs::write(&saved, plan.to_string())?;
    let server = Server::start(dir.path())?;
    let cookie = server.cookie()?;
    let page = server.request("GET", "/runs/2", &cookie)?;
    assert!(page.contains("feature.v1 · version 1"));
    assert!(
        page.contains("Waiting · plan") && page.contains("technical plan needs owner approval")
    );
    assert!(!page.contains("data-step=\"tracker\""));
    db.execute_batch(
        "UPDATE technical_plans SET decision='approved' WHERE run_id=2;
        UPDATE runs SET status='implementing' WHERE id=2;",
    )?;
    let page = server.request("GET", "/runs/2", &cookie)?;
    assert!(page.contains("Finished · plan") && page.contains("Current · implement"));
    assert_eq!(fs::read_to_string(saved)?, plan.to_string());
    assert_eq!(serde_json::to_value(original.plan())?, plan);
    Ok(())
}

#[test]
fn active_parallel_checks_are_independent_of_the_event_cursor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = dir.path().join("state");
    let db = seed(&state.join("factory.sqlite3"))?;
    let artifacts = state.join("artifacts/run-2");
    fs::create_dir_all(&artifacts)?;
    let mut settings = policy("feature.v1");
    settings["gates"] =
        json!(["first", "second", "later"].map(
            |name| json!({"name":name,"operation":{"kind":"native","program":"true","args":[]}})
        ));
    let original = metaphor_factory::workflow::Policy::decode(&serde_json::to_vec(&settings)?)?;
    fs::write(
        artifacts.join("plan.json"),
        serde_json::to_vec(&original.plan())?,
    )?;
    db.execute_batch("UPDATE runs SET status='checking' WHERE id=2;
        INSERT INTO attempts(id,run_id,status,role) VALUES(2,2,'completed','implement');
        INSERT INTO attempt_events(id,attempt_id,name) VALUES(2,2,'gate_started'),(3,2,'gate_started');
        INSERT INTO event_details(event_id,summary) VALUES(2,'first'),(3,'second');")?;
    let server = Server::start(dir.path())?;
    let page = server.request("GET", "/runs/2?after=999", &server.cookie()?)?;
    for label in ["Current · gate-0", "Current · gate-1", "Pending · gate-2"] {
        assert!(page.contains(label), "{label}");
    }
    Ok(())
}
