use super::*;
use serde_json::Value;

#[path = "accounts.rs"]
mod accounts;
#[path = "decide.rs"]
mod decide;
#[path = "knowledge.rs"]
mod knowledge;
#[path = "operations.rs"]
mod operations;
#[path = "paused.rs"]
mod paused;
#[path = "tools.rs"]
mod tools;
#[path = "workspaces.rs"]
mod workspaces;

const BIN: &str = env!("CARGO_BIN_EXE_metaphor-factory");

fn read(response: &str, status: u16) -> Result<Value> {
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    ensure!(
        headers.starts_with(&format!("HTTP/1.1 {status} ")),
        "{headers}"
    );
    assert!(headers.contains("Content-Type: application/json; charset=utf-8"));
    let value: Value = serde_json::from_str(body)?;
    assert_eq!(value["version"], 1);
    Ok(value)
}

fn terminal(root: &Path, args: &[&str], success: bool) -> Result<Value> {
    cli(root, &[&["console", "data"][..], args].concat(), success)
}

fn cli(root: &Path, args: &[&str], success: bool) -> Result<Value> {
    let output = Command::new(BIN)
        .current_dir(root)
        .args(["--config", "./factory.json"])
        .args(args)
        .output()?;
    ensure!(
        output.status.success() == success,
        "{args:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn empty_answers_and_errors_need_no_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("factory.json");
    fs::write(&file, r#"{"version":1,"state_dir":"state"}"#)?;
    let server = Server::configured(&file, &[])?;
    let cookie = server.cookie()?;
    for path in ["decisions", "now", "work"] {
        let response = server.request("GET", &format!("/api/v1/{path}"), &cookie)?;
        let reply = read(&response, 200)?;
        let data = &reply["data"];
        match path {
            "decisions" => assert_eq!(
                data["groups"],
                json!({"blocking":{"items":[],"total":0},"suggestions":{"items":[],"total":0}})
            ),
            "work" => {
                assert_eq!(data["projects"]["total"], 0);
                assert!(
                    data["stages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|s| s["items"] == json!([]))
                );
            }
            _ => {
                for key in ["moving", "queued", "held", "waiting_on_you", "shared_work"] {
                    assert_eq!(data[key]["items"], json!([]));
                }
                assert_eq!(
                    data["spend_today"],
                    json!({"usd":0.0,"calls_with_cost":0,"calls_without_cost":0})
                );
            }
        }
    }
    for (method, path, auth, status, code) in [
        ("GET", "/api/v1/now", "", 403, "not_signed_in"),
        ("POST", "/api/v1/work", &cookie, 405, "method_not_allowed"),
        ("GET", "/api/v1/runs/42", &cookie, 404, "not_found"),
        ("GET", "/api/unknown", &cookie, 404, "not_found"),
    ] {
        let value = read(&server.request(method, path, auth)?, status)?;
        assert_eq!(value["error"]["code"], code);
    }
    for question in [
        "now?x=1",
        "runs/1?project=x",
        "work?unknown=x",
        "work?project=%",
        "work?project=%ff",
        "work?project=%0A",
        "work?project=%GG",
        "work?project=x&x=y",
        "work?project=x&project=y",
    ] {
        assert_eq!(
            read(
                &server.request("GET", &format!("/api/v1/{question}"), &cookie)?,
                400
            )?["error"]["code"],
            "bad_request"
        );
    }
    assert_eq!(
        terminal(dir.path(), &["run", "42"], false)?["error"]["code"],
        "not_found"
    );
    assert!(!dir.path().join("state").exists());
    Ok(())
}

#[test]
fn embedded_files_have_a_separate_policy_and_require_the_session() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let server = Server::start(dir.path())?;
    let cookie = server.cookie()?;
    let redirect = server.request("GET", "/app", &cookie)?;
    assert!(redirect.starts_with("HTTP/1.1 303 "));
    assert!(redirect.contains(&format!("Location: {}/app/\r\n", server.scope)));
    assert!(!redirect.contains("Set-Cookie"));
    let mut nonces = std::collections::BTreeSet::new();
    for path in [
        "/app/",
        "/app/",
        "/app/now",
        "/app/run?id=41",
        "/app/work?project=A%2FB_~!'()*&a=+",
    ] {
        let page = server.request("GET", path, &cookie)?;
        assert!(page.starts_with("HTTP/1.1 200 "));
        assert!(page.contains("script-src 'self'") && page.contains("connect-src 'self'"));
        let nonce = page
            .split_once("style-src 'self' 'nonce-")
            .unwrap()
            .1
            .split_once('\'')
            .unwrap()
            .0;
        assert!(nonce.len() >= 32 && nonces.insert(nonce.to_owned()));
        assert_eq!(page.matches(&format!("nonce=\"{nonce}\"")).count(), 3);
        assert!(!page.contains("__CSP_NONCE__") && !page.contains("unsafe-inline"));
    }
    for (path, mime) in [
        ("/app/", "text/html"),
        ("/app/app.js", "text/javascript"),
        ("/app/app.css", "text/css"),
        ("/app/app.woff2", "font/woff2"),
        ("/app/licenses.md", "text/markdown"),
    ] {
        assert!(
            server
                .request("GET", path, "")?
                .starts_with("HTTP/1.1 403 ")
        );
        let head = server.request("HEAD", path, &cookie)?;
        assert!(head.starts_with("HTTP/1.1 200 ") && head.ends_with("\r\n\r\n"));
        assert!(head.contains(&format!("Content-Type: {mime}")));
    }
    for path in [
        "/app/x/y",
        "/app/other.js",
        "/app/.env",
        "/app/../factory.json",
        "/app/%2Eenv",
        "/app/a%2fb",
    ] {
        assert!(
            server
                .request("GET", path, &cookie)?
                .starts_with("HTTP/1.1 404 "),
            "{path}"
        );
    }
    Ok(())
}

fn records(root: &Path) -> Result<Connection> {
    let path = root.join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    let db = Connection::open(path)?;
    db.execute_batch(r#"
        INSERT INTO runs VALUES(1,'demo',11,'awaiting_approval'),(2,'demo',12,'implementing'),
            (3,'demo',13,'registered'),(4,'demo',14,'registered'),(5,'demo',15,'registered'),
            (6,'demo',16,'registered'),(7,'demo',17,'registered'),(8,'demo',18,'registered');
        UPDATE runs SET status='gate_held' WHERE id=5;
        UPDATE runs SET status='cancelled' WHERE id=8;
        INSERT INTO run_controls(run_id,workspace,project) VALUES(1,'sample','A/B + café'),(2,'sample','.');
        INSERT INTO attempts(id,run_id,status,role,started_at,finished_at) VALUES
            (1,1,'completed','plan',datetime('now','-4 days'),datetime('now','-3 days')),
            (2,1,'failed','implement',datetime('now','-3 days'),datetime('now','-2 days')),
            (3,1,'completed','implement',datetime('now','-2 days'),datetime('now','-1 day')),
            (4,1,'completed','review',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
            (5,2,'completed','plan',datetime('now','-2 days'),datetime('now','-1 day')),
            (6,2,'running','implement',CURRENT_TIMESTAMP,NULL);
        INSERT INTO attempt_models(attempt_id,provider,tool_version,requested_model,effort,prompt_version)
            SELECT id,'sample-provider','1','model','low','1' FROM attempts;
        INSERT INTO attempt_usage(attempt_id,project,source,cost_usd,cost_source)
            VALUES(4,'sample','reported',1.25,'estimated'),(5,'sample','reported',2.5,'estimated');
        INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings,blocking_findings)
            VALUES(1,4,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','test','policy','private-worktree',2,0);
        INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
            VALUES(4,'one','minor','test',1,'Missing check','private-scenario','private-fix'),
            (4,'two','nit','test',1,'Missing timeout','private-scenario','private-fix');
        INSERT INTO finding_decisions(attempt_id,finding_id,revision,policy,disposition,operator,reason)
            SELECT 4,'one',revision,policy,'accepted','owner','Accepted for now' FROM reviews;
        INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reason,evidence)
            VALUES(1,'objection','reviewer','implementer','handover','Add a test','{}');
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<65)
            INSERT INTO attempt_events(id,attempt_id,name) SELECT n,3,'reading' FROM ids;
        INSERT INTO attempt_events(id,attempt_id,name) VALUES(66,3,'gate_started'),(67,3,'gate_finished');
        INSERT INTO event_results VALUES(67,'passed',12000);
        INSERT INTO queue_entries(run_id,issue_id,request,hold_reason) VALUES
            (3,'a','{"spec":{"target":{"workspace":"demo","project":"shop"}}}',NULL),
            (4,'b','{"spec":{"target":{"workspace":"demo","project":"shop"}}}','overlap'),
            (6,'c','{}','operator_paused'),(7,'d','{}',NULL);
        INSERT INTO run_stops(run_id,code,reason) VALUES(5,'gate','private reason');
        INSERT INTO overlap_estimates VALUES(4,'{"run_id":4,"held":true,"comparisons":[{"estimate":"same_area","other_run":2}]}');
        "#)?;
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state","overlap":{"mode":"hold"}}"#,
    )?;
    let revision = decide::repository(root)?;
    db.execute(
        "UPDATE reviews SET worktree=?1,revision=?2",
        [root.join("source").to_str().unwrap(), &revision],
    )?;
    db.execute("UPDATE finding_decisions SET revision=?1", [revision])?;
    Ok(db)
}

fn compare(root: &Path, server: &Server, cookie: &str, path: &str, args: &[&str]) -> Result<Value> {
    let response = server.request("GET", &format!("/api/v1/{path}"), cookie)?;
    let mut web = read(&response, 200)?;
    let mut local = terminal(root, args, true)?;
    for answer in [&mut web, &mut local] {
        assert!(answer["read_at"].as_str().unwrap().ends_with('Z'));
        assert_eq!(answer["person"], json!({"name":null,"role":null}));
        assert!(!answer.to_string().contains("uncommitted"));
        if matches!(path, "spend" | "team" | "production" | "releases") {
            answer["read_at"] = Value::Null;
        } else {
            scrub_clock(answer);
        }
    }
    assert_eq!(web, local);
    read(&response, 200)
}

fn scrub_clock(value: &mut Value) {
    match value {
        Value::Array(rows) => {
            for row in rows {
                scrub_clock(row);
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                if key == "read_at" || key.ends_with("_seconds") {
                    *item = Value::Null;
                } else {
                    scrub_clock(item);
                }
            }
        }
        _ => {}
    }
}

fn execute_copy(root: &Path, args: &str) -> Result<()> {
    let copy = tempfile::tempdir()?;
    let state = copy.path().join("state");
    fs::create_dir(&state)?;
    fs::copy(root.join("factory.json"), copy.path().join("factory.json"))?;
    let db = state.join("factory.sqlite3");
    fs::copy(root.join("state/factory.sqlite3"), &db)?;
    let store = Store::open_for_read(&db)?;
    let _worker = args
        .strip_prefix("run cancel ")
        .map(|id| -> Result<_> { Ok(store.lock_workflow(id.parse()?)?) })
        .transpose()?;
    if args == "queue work" {
        ensure!(!store.queue_stopped()? && !store.queue_worker_active()?);
        ensure!(
            store
                .queued_requests()?
                .iter()
                .any(|request| request.resume_publication)
        );
        ensure!(
            Command::new(BIN)
                .args(["queue", "work", "--help"])
                .output()?
                .status
                .success()
        );
        return Ok(());
    }
    let output = Command::new("python3")
        .current_dir(copy.path())
        .args(["-c", include_str!("commands.py"), BIN, args])
        .arg(root.join("source"))
        .env("USER", "owner")
        .output()?;
    ensure!(
        output.status.success(),
        "{args} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn commands(root: &Path, value: &Value) -> Result<()> {
    match value {
        Value::Array(rows) => {
            for row in rows {
                commands(root, row)?;
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                if matches!(key.as_str(), "command" | "check_command") && !item.is_null() {
                    let path = root.canonicalize()?.join("factory.json");
                    let prefix = format!(
                        "metaphor-factory --config {} ",
                        metaphor_factory::commands::quote(path.to_str().unwrap())
                    );
                    let raw = item.as_str().unwrap();
                    let args = raw.strip_prefix(&prefix).unwrap();
                    assert!(
                        !args.contains(['<', '>'])
                            && !args.contains("REV")
                            && !args.contains("--confirmed-stopped"),
                        "{args}"
                    );
                    assert!(
                        !args
                            .replace("\"$OPERATOR\"", "")
                            .replace("\"$REASON\"", "")
                            .replace("\"$FINDING_SUMMARY\"", "")
                            .contains('$')
                    );
                    execute_copy(root, args)?;
                } else {
                    commands(root, item)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[test]
fn answers_match_in_both_clients_and_read_only_committed_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    for writing in [false, true] {
        if writing {
            db.execute_batch("BEGIN IMMEDIATE; UPDATE runs SET tracker='uncommitted';")?;
        }
        for (path, args, fixture) in [
            ("decisions", &["decisions"][..], "decisions"),
            ("now", &["now"], "now"),
            ("work", &["work"], "work"),
            ("runs/1", &["run", "1"], "run"),
        ] {
            let reply = compare(&root, &server, &cookie, path, args)?;
            shape::populated(fixture, &reply["data"]);
            if !writing {
                shape::check(fixture, &reply)?;
                commands(&root, &reply)?;
            }
            let data = &reply["data"];
            match fixture {
                "now" => {
                    assert_eq!(
                        data["spend_today"],
                        json!({"usd":1.25,"calls_with_cost":1,"calls_without_cost":1})
                    );
                    assert_eq!(data["queued"]["items"][0]["run_id"], 3);
                    assert_eq!(data["queued"]["items"][1]["position"], 2);
                    assert_eq!(data["shared_work"]["items"][0]["held_by_run_id"], 2);
                    assert_eq!(data["moving"]["items"][0]["project"], "sample");
                    assert!(
                        data["moving"]["items"][0]["in_step_seconds"]
                            .as_i64()
                            .unwrap()
                            < 3600
                    );
                }
                "run" => {
                    assert_eq!(data["steps"]["items"][1]["attempts"], 2);
                    assert_eq!(data["steps"]["items"][2]["duration_seconds"], 12);
                    assert_eq!(data["messages"]["items"][1]["id"], 2);
                    assert_eq!(data["messages"]["open_disagreements"], 1);
                    assert_eq!(data["run"]["state"]["code"], "waiting_on_owner");
                    assert_eq!(data["run"]["decision"]["code"], "approval");
                    assert!(data["run"]["held"].is_null());
                    assert!(data["commands"].to_string().contains("console approve 1"));
                }
                _ => {}
            }
        }
        let work = compare(
            &root,
            &server,
            &cookie,
            "work?project=A%2FB%20%2B%20caf%C3%A9",
            &["work", "--project", "A/B + café"],
        )?;
        shape::check("work", &work)?;
        let card = &work["data"]["stages"][4]["items"][0];
        assert_eq!(card["decision"]["code"], "approval");
        assert!(card["held"].is_null());
        assert_eq!(card["project"], "A/B + café");
    }
    Ok(())
}

mod shape {
    use super::{Path, Result, Value, fs, json};
    use std::collections::BTreeSet;

    const NULLABLE: &[&str] = &[
        "new_work",
        "other_work",
        "filter.only",
        "retry_at",
        "files",
        "advice",
        "stuck",
        "steps.items[].stuck.cost",
        "moving.items[].stuck.cost",
        "stages[].items[].stuck.cost",
        "stages[].items[].state",
        "options_note",
        "deadline",
        "run.decision.who.name",
        "groups.blocking.items[].who.name",
        "failed.items[].command",
        "failed_at",
        "findings.items[].options",
        "decider",
        "reply_to",
        "topic",
        "binds",
        "person.name",
        "person.role",
        "project",
        "workspace",
        "role",
        "provider",
        "usd",
        "risk",
        "held_by_run_id",
        "position",
        "run.stage",
        "run.held",
        "run.decision",
        "findings.items[].sentence",
        "passed",
        "messages.items[].reason",
        "estimate",
        "cost_estimate",
        "remaining",
        "stages[].items[].decision",
        "stages[].items[].held",
        "waiting_since",
        "held_since",
        "since",
        "started_at",
        "finished_at",
        "updated_at",
        "created_at",
        "recorded_at",
        "queued_at",
        "reaches",
        "scope",
        "waiting",
        "lookup",
        "report",
        "gaps",
        "start",
        "sources.items[].stale",
        "sources.items[].changes_since_read",
        "sources.items[].on",
        "memories.items[].agent",
        "memories.items[].learned_at",
        "memories.items[].accepted_by",
        "memories.items[].run_id",
        "memories.items[].tracker",
        "memories.items[].issue",
        "memories.items[].check",
        "memories.items[].note",
        "workspaces.items[].client",
        "workspaces.items[].spaces.items[].tracker",
        "add[].reason",
        "looks",
        "access_mode",
        "held",
        "requests",
        "sign_ins.items[].given_by",
        "sign_ins.items[].given_at",
        "sign_ins.items[].ends_at",
        "sign_ins.items[].uses",
        "sign_ins.items[].on_end",
        "sign_ins.items[].used_by",
        "sign_ins.items[].paused",
        "role_tools.items[].groups[].tools[].access",
        "role_tools.items[].groups[].tools[].asks",
        "role_tools.items[].groups[].tools[].warning",
        "connections.items[].connected",
        "connections.items[].open_items",
        "tool_servers.items[].state",
        "duration_seconds",
        "in_stage_seconds",
        "in_step_seconds",
        "elapsed_seconds",
        "active_seconds",
        "summary.moving",
        "summary.held",
        "summary.waiting_on_you",
        "summary.queued",
    ];

    pub(super) fn populated(name: &str, data: &Value) {
        let collections: &[&str] = match name {
            "run" => &["steps", "findings", "evidence", "messages"],
            "now" => &["moving", "queued", "waiting_on_you", "held", "shared_work"],
            "work" => &["projects"],
            "decisions" => &[],
            "workspaces" => &["workspaces", "paused"],
            "tools" => &["sign_ins", "role_tools", "connections", "tool_servers"],
            "knowledge" => &["sources", "memories", "handovers"],
            _ => unreachable!(),
        };
        for &key in collections {
            let rows = data[key]["items"].as_array().unwrap();
            assert!(!rows.is_empty(), "{key}");
            assert_eq!(data[key]["total"], json!(rows.len()));
        }
        let fields: &[&str] = match name {
            "run" => &[
                "/run/decision/waiting_since",
                "/run/elapsed_seconds",
                "/steps/items/0/duration_seconds",
                "/findings/items/0/sentence",
                "/evidence/items/0/passed",
                "/messages/items/0/reason",
            ],
            "now" => &[
                "/moving/items/0/started_at",
                "/moving/items/0/provider",
                "/moving/items/0/role",
                "/moving/items/0/cost/usd",
                "/waiting_on_you/items/0/waiting_since",
                "/shared_work/items/0/held_by_run_id",
            ],
            "work" => &[
                "/stages/1/items/0/provider",
                "/stages/4/items/0/decision",
                "/stages/4/items/0/risk",
            ],
            "decisions" => &[
                "/groups/blocking/items/0/project",
                "/groups/blocking/items/0/workspace",
                "/groups/blocking/items/0/waiting_since",
            ],
            "workspaces" => &[
                "/workspaces/items/0/client",
                "/workspaces/items/0/spaces/items/0/tracker",
                "/workspaces/items/0/spaces/items/0/spend_today/usd",
                "/workspaces/items/0/connections/items/0/disconnect/command",
                "/paused/items/0/retry_at",
            ],
            "tools" => &[
                "/sign_ins/items/0/source/sentence",
                "/role_tools/items/0/groups/0/tools/0/access",
                "/connections/items/0/name",
                "/tool_servers/items/0/name",
            ],
            "knowledge" => &[
                "/sources/items/0/read_at",
                "/memories/items/0/learned_at",
                "/handovers/items/0/at",
            ],
            _ => unreachable!(),
        };
        for &field in fields {
            assert!(
                data.pointer(field).is_some_and(|item| !item.is_null()),
                "{field}"
            );
        }
        if name == "now" {
            assert!(
                data["held"]["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["held_since"].is_string())
            );
        }
        if name == "work" {
            assert!(data["stages"].as_array().unwrap().iter().any(|stage| {
                stage["items"].as_array().unwrap().iter().any(|item| {
                    item["updated_at"].is_string() && item["in_stage_seconds"].is_number()
                })
            }));
        }
    }

    pub(super) fn check(name: &str, actual: &Value) -> Result<()> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("webapp/src/factory/fixtures")
            .join(format!("{name}.json"));
        let fixture: Value = serde_json::from_slice(&fs::read(path)?)?;
        visit(name, "", &[&fixture], actual);
        if name == "team" && actual["data"]["configuration"]["state"]["code"] != "missing" {
            let codes = |answer: &Value, list: &str| {
                answer["data"][list]["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["code"].as_str().unwrap().to_owned())
                    .filter(|code| !code.starts_with("guide_"))
                    .collect::<BTreeSet<_>>()
            };
            for list in ["limits", "actions", "rules"] {
                assert_eq!(codes(actual, list), codes(&fixture, list));
            }
            for action in actual["data"]["actions"]["items"].as_array().unwrap() {
                assert!(matches!(
                    action["answer"]["code"].as_str(),
                    Some("always_owner" | "asks_when" | "no_ask" | "by_policy" | "not_done")
                ));
            }
        }
        Ok(())
    }

    fn operation_null(page: &str, path: &str, field: &str) {
        assert!(
            matches!(path, "person.name" | "person.role")
                || match page {
                    "releases" => matches!(
                        field,
                        "project"
                            | "workspace"
                            | "previous_version"
                            | "checked_at"
                            | "database"
                            | "tracker"
                            | "run_id"
                            | "title"
                            | "by"
                            | "signed_at"
                            | "target"
                            | "environment"
                            | "started_at"
                            | "duration_seconds"
                            | "backup_finished_at"
                            | "approved_by"
                            | "way_back"
                            | "removes_fixes"
                            | "approved_at"
                            | "weekly"
                            | "revision"
                    ),
                    _ => matches!(
                        field,
                        "heartbeat_at"
                            | "stale_after_seconds"
                            | "off_reason"
                            | "action"
                            | "project"
                            | "workspace"
                            | "last_reading_at"
                            | "blind_since"
                            | "version"
                            | "deployed_at"
                            | "until"
                            | "answers_again_at"
                            | "watching_until"
                            | "closed_at"
                            | "close_reason"
                            | "cause"
                            | "step"
                            | "fix"
                            | "still_wrong"
                            | "written_by"
                            | "confidence"
                            | "from"
                            | "to"
                            | "database"
                            | "goes_with_it"
                            | "prepared_at"
                            | "authority"
                            | "approved_by"
                            | "approved_at"
                            | "started_at"
                            | "finished_at"
                            | "by_hand"
                            | "by"
                            | "at"
                            | "method"
                            | "sent_at"
                            | "state"
                            | "ticket"
                            | "url"
                            | "run_id"
                            | "command"
                            | "name"
                    ),
                },
            "{path}"
        );
    }

    fn scalar(page: &str, path: &str, field: &str, samples: &[&Value], actual: &Value) {
        let extra = (page == "production"
            && matches!(
                field,
                "off_reason"
                    | "blind_since"
                    | "close_reason"
                    | "approved_at"
                    | "command"
                    | "name"
                    | "method"
            ))
            || (page == "releases"
                && matches!(field, "signed_at" | "by" | "approved_by" | "approved_at"))
            || (page == "team" && path == "roles.items[].agent.sha256")
            || (page == "spend" && path == "limits.items[].provider")
            || matches!(field, "options_note" | "topic" | "advice" | "binds")
            || path == "filter.only";
        assert!(
            samples
                .iter()
                .any(|v| std::mem::discriminant(*v) == std::mem::discriminant(actual))
                || (page == "spend"
                    && path.ends_with(".account_checks.cost.usd")
                    && actual.is_number())
                || (actual.is_string()
                    && (extra || path == "filter.project" || path == "run.finished_at")),
            "{path} {actual}"
        );
    }

    fn visit(page: &str, path: &str, samples: &[&Value], actual: &Value) {
        let field = path.rsplit('.').next().unwrap();
        if actual.is_null() && matches!(page, "releases" | "production") {
            operation_null(page, path, field);
            return;
        }
        if actual.is_null() && matches!(page, "team" | "spend") {
            assert!(super::accounts::nullable(page, path), "{page} {path}");
            return;
        }
        if actual.is_null() {
            assert!(
                (path.ends_with("options[].command") || path.ends_with("options[].reason"))
                    || NULLABLE.contains(&path)
                    || NULLABLE.contains(&field)
                    || (field == "title" && path != "findings.items[].title"),
                "{path}"
            );
            return;
        }
        match actual {
            Value::Array(items) => {
                assert!(samples.iter().any(|v| v.is_array()), "{path}");
                let examples: Vec<_> = samples
                    .iter()
                    .filter_map(|v| v.as_array())
                    .flatten()
                    .collect();
                for item in items {
                    visit(page, &format!("{path}[]"), &examples, item);
                }
            }
            Value::Object(map) => {
                let words = json!({"code":"","sentence":""});
                let mut objects: Vec<_> = samples.iter().filter_map(|v| v.as_object()).collect();
                if path == "groups.blocking.items[]" {
                    let service = matches!(
                        actual["kind"].as_str(),
                        Some("recovery_approval" | "watcher_stopped")
                    );
                    objects.retain(|o| {
                        (o.get("kind") == Some(&json!("recovery_approval"))) == service
                    });
                }
                let action = json!({"label":"","sentence":"","command":"","refused":false});
                if objects.is_empty() && path == "watcher.action" {
                    objects.push(action.as_object().unwrap());
                }
                if objects.is_empty() && matches!(path, "run.held" | "prepared.items[].database") {
                    objects.push(words.as_object().unwrap());
                }
                assert!(!objects.is_empty(), "{path}");
                let mut expected: BTreeSet<_> = objects
                    .iter()
                    .flat_map(|m| m.keys().map(String::as_str))
                    .collect();
                if expected.contains("sentence") && expected.contains("code") {
                    if map.get("code") == Some(&json!("limit")) {
                        expected.insert("binds");
                    } else {
                        expected.remove("binds");
                    }
                }
                assert_eq!(
                    expected,
                    map.keys().map(String::as_str).collect::<BTreeSet<_>>(),
                    "{path}"
                );
                for (key, value) in map {
                    let child = if path.is_empty() || path == "data" {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    let mut examples: Vec<_> = objects.iter().filter_map(|m| m.get(key)).collect();
                    if page == "production"
                        && path == "data"
                        && matches!(key.as_str(), "open" | "closed")
                    {
                        let other = if key == "open" { "closed" } else { "open" };
                        examples.extend(objects.iter().filter_map(|m| m.get(other)));
                    }
                    visit(page, &child, &examples, value);
                }
            }
            _ => {
                scalar(page, path, field, samples, actual);
            }
        }
    }
}

#[test]
fn untrusted_fields_do_not_escape_into_data() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    db.execute_batch(
        "UPDATE review_findings SET summary='/private/example/receipt';
        INSERT INTO limit_holds(run_id,reason) VALUES(5,'/private/example/limit');
        UPDATE run_stops SET reason='/private/example/worktree';
        UPDATE attempts SET role='private-role' WHERE id=6;
        UPDATE attempt_models SET provider='codex@work', requested_model='/private/example/sign-in';
        UPDATE queue_entries SET request=json_set(request,'$.spec.policy','/private/example/missing.json') WHERE run_id=3;
        INSERT OR REPLACE INTO run_retention(run_id) VALUES(3);
        INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reason,evidence)
            VALUES(1,'objection','reviewer','implementer','handover','<script>private-markup</script>','{}')",
    )?;
    db.execute(
        "UPDATE run_controls SET project=?1 WHERE run_id=2",
        [HOSTILE],
    )?;
    db.execute(
        "UPDATE review_findings SET summary=?1 WHERE id='two'",
        [format!("ghp_{}", "a".repeat(32))],
    )?;
    db.execute(
        "UPDATE finding_decisions SET reason=?1",
        [format!("ghp_{}", "x".repeat(32))],
    )?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    for question in [
        "production",
        "releases",
        "spend",
        "team",
        "now",
        "decisions",
        "work",
        "runs/1",
        "runs/2",
        "runs/5",
        "runs/8",
    ] {
        let value = read(
            &server.request("GET", &format!("/api/v1/{question}"), &cookie)?,
            200,
        )?;
        let data = &value["data"];
        let raw = data.to_string();
        assert!(!raw.contains(root.join("state").to_str().unwrap()));
        for hidden in [
            "codex@work",
            "private-",
            "/private/example",
            "ghp_",
            "<script",
            "\u{202e}",
            "state/worktrees",
            "state/factory.sqlite3",
        ] {
            assert!(!raw.contains(hidden), "{question} {hidden}");
        }
        match question {
            "runs/1" => {
                shape::check("run", &value)?;
                assert_eq!(data["findings"]["total"], 2);
                assert_eq!(data["findings"]["items"][0]["title"], "[withheld]");
            }
            "runs/5" => {
                shape::check("run", &value)?;
                assert_eq!(data["run"]["held"]["code"], "limit");
            }
            "runs/8" => {
                assert!(data["run"]["stage"].is_null());
                assert_eq!(data["run"]["state"]["code"], "cancelled");
            }
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn settings_reload_and_newer_records_explain_recovery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = records(dir.path())?;
    let file = dir.path().join("factory.json");
    let server = Server::configured(&file, &[])?;
    let cookie = server.cookie()?;
    let now = || server.request("GET", "/api/v1/now", &cookie);
    fs::write(&file, r#"{"version":1,"state_dir":"other"}"#)?;
    assert_eq!(read(&now()?, 503)?["error"]["code"], "unavailable");
    assert!(!dir.path().join("other").exists());
    fs::write(&file, r#"{"version":1,"state_dir":"state"}"#)?;
    assert_eq!(
        read(&now()?, 200)?["data"]["shared_work"]["items"][0]["code"],
        "not_checked"
    );
    db.execute_batch("PRAGMA user_version=9999")?;
    let error = read(&now()?, 503)?;
    assert_eq!(error["error"]["code"], "newer_records");
    assert_eq!(error, terminal(dir.path(), &["now"], false)?);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Upgrade")
    );
    assert!(server.request("GET", "/", &cookie)?.contains("Upgrade"));
    Ok(())
}

#[test]
fn slow_connections_allow_reads_and_commits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = records(dir.path())?;
    let server = Server::configured(&dir.path().join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    let idle = (0..20)
        .map(|_| server.connect())
        .collect::<Result<Vec<_>>>()?;
    let mut stalled = server.connect()?;
    write!(
        stalled,
        "GET {}/app/app.js HTTP/1.1\r\nHost: {}\r\n{cookie}\r\n",
        server.scope, server.addr
    )?;
    db.busy_timeout(Duration::from_secs(1))?;
    db.execute_batch("BEGIN IMMEDIATE; UPDATE runs SET tracker='writing';")?;
    let start = Instant::now();
    read(&server.request("GET", "/api/v1/now", &cookie)?, 200)?;
    assert!(start.elapsed() < Duration::from_secs(2));
    let start = Instant::now();
    db.execute_batch("COMMIT")?;
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(idle);
    Ok(())
}

#[test]
fn board_caps_cards_and_keeps_stops_first() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = records(dir.path())?;
    db.execute_batch(
        "WITH RECURSIVE ids(n) AS (VALUES(9) UNION ALL SELECT n+1 FROM ids WHERE n<22)
        INSERT INTO runs SELECT n,'sample',n,'registered' FROM ids;",
    )?;
    let work = terminal(dir.path(), &["work"], true)?;
    let first = &work["data"]["stages"][0];
    assert_eq!(first["total"], 18);
    let cards = first["items"].as_array().unwrap();
    assert_eq!(cards.len(), 10);
    assert_eq!(cards[0]["held"]["code"], "operator_paused");
    assert_eq!(cards[1]["held"]["code"], "overlap");
    assert!(cards[0]["decision"].is_null());
    safety::stop(&dir.path().join("state"), "paused")?;
    let now = terminal(dir.path(), &["now"], true)?;
    assert_eq!(
        now["data"]["queued"]["items"][0]["reason"]["code"],
        "stopped"
    );
    Ok(())
}

#[test]
fn cancel_needs_a_live_lease_and_closes_with_the_run() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    let store = Store::open_for_read(&root.join("state/factory.sqlite3"))?;
    let run = || terminal(&root, &["run", "2"], true);
    assert!(
        !run()?["data"]["commands"]
            .to_string()
            .contains("run cancel")
    );
    let current_command = || -> Result<Value> {
        Ok(terminal(&root, &["now"], true)?["data"]["moving"]["items"][0]["command"].clone())
    };
    assert!(
        current_command()?
            .as_str()
            .unwrap()
            .ends_with("console follow 2")
    );
    let _lease = store.lock_workflow("2".parse()?)?;
    assert!(
        current_command()?
            .as_str()
            .unwrap()
            .ends_with("run cancel 2")
    );
    let active = run()?;
    assert!(
        active["data"]["commands"]
            .to_string()
            .contains("run cancel 2")
    );
    commands(&root, &active)?;
    db.execute_batch("UPDATE run_controls SET requested_at=CURRENT_TIMESTAMP WHERE run_id=2")?;
    assert!(
        !run()?["data"]["commands"]
            .to_string()
            .contains("run cancel")
    );
    assert!(
        current_command()?
            .as_str()
            .unwrap()
            .ends_with("console follow 2")
    );
    db.execute_batch("UPDATE run_controls SET requested_at=NULL WHERE run_id=2")?;
    db.execute_batch(
        "UPDATE run_controls SET closed=1 WHERE run_id=2;
        UPDATE attempts SET status='cancelled',finished_at=CURRENT_TIMESTAMP WHERE id=6;
        UPDATE runs SET status='cancelled' WHERE id=2;",
    )?;
    let finished = run()?;
    shape::check("run", &finished)?;
    assert!(
        !finished["data"]["commands"]
            .to_string()
            .contains("run cancel")
    );
    assert!(finished["data"]["run"]["finished_at"].is_string());
    Ok(())
}

#[test]
fn withheld_projects_never_reappear_in_the_filter() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    db.execute_batch("UPDATE run_controls SET project='/private/sample-' || run_id")?;
    for query in ["/private/sample-1", "[withheld]"] {
        let board = terminal(root, &["work", "--project", query], true)?;
        assert_eq!(board["data"]["filter"]["project"], "[withheld]");
        assert!(!board.to_string().contains("/private/sample-"));
        for index in [1, 4] {
            assert_eq!(
                board["data"]["stages"][index]["items"][0]["project"],
                "[withheld]"
            );
        }
    }
    Ok(())
}

#[test]
fn spending_distinguishes_no_calls_from_unpriced_calls() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    let empty = json!({"usd":0.0,"calls_with_cost":0,"calls_without_cost":0});
    assert_eq!(
        terminal(root, &["run", "3"], true)?["data"]["run"]["cost"],
        empty
    );
    db.execute_batch("UPDATE attempt_usage SET cost_usd=NULL")?;
    let now = terminal(root, &["now"], true)?;
    let spend = cli(root, &["spend"], true)?;
    let today = &now["data"]["spend_today"];
    assert!(today["usd"].is_null());
    assert_eq!(today["calls_with_cost"], 0);
    assert_eq!(today["calls_without_cost"], spend["total"]["attempts"]);
    db.execute_batch("UPDATE attempts SET started_at=datetime('now','-7 days')")?;
    assert_eq!(
        terminal(root, &["now"], true)?["data"]["spend_today"],
        empty
    );
    Ok(())
}

#[test]
fn an_open_baseline_is_in_checks_in_every_view() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    db.execute_batch("INSERT INTO attempt_events(attempt_id,name) VALUES(6,'baseline_started')")?;
    let now = terminal(root, &["now"], true)?;
    let item = &now["data"]["moving"]["items"][0];
    let work = terminal(root, &["work"], true)?;
    let checks = &work["data"]["stages"][2];
    assert_eq!(checks["code"], "checks");
    assert_eq!(item["stage"]["code"], checks["code"]);
    assert!(
        checks["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|card| card["run_id"] == item["run_id"])
    );
    let run = terminal(root, &["run", "2"], true)?;
    assert_eq!(run["data"]["run"]["stage"], item["stage"]);
    Ok(())
}

#[test]
fn checks_use_the_last_result_for_each_name() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = records(root)?;
    let passed = || -> Result<Value> {
        let answer = terminal(root, &["run", "2"], true)?;
        Ok(answer["data"]["evidence"]["items"][0]["passed"].clone())
    };
    for (name, outcome, expected) in [
        ("unit", "reused", true),
        ("lint", "reused", true),
        ("unit", "failed", false),
        ("unit", "passed", true),
        ("lint", "failed", false),
        ("unit", "passed", false),
        ("lint", "skipped", true),
    ] {
        db.execute(
            "INSERT INTO attempt_events(attempt_id,name) VALUES(6,'gate_finished')",
            [],
        )?;
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO event_details(event_id,summary) VALUES(?1,?2)",
            (id, format!("{name} ({outcome})")),
        )?;
        db.execute(
            "INSERT INTO event_results(event_id,result) VALUES(?1,?2)",
            (id, outcome),
        )?;
        assert_eq!(passed()?, expected, "{name} {outcome}");
    }
    db.execute_batch(
        "INSERT INTO gate_decisions(run_id,artifact,revision,gate,outcome,receipt_sha256)
        VALUES(2,'result','current','unit','failed','hash')",
    )?;
    assert_eq!(passed()?, false);
    db.execute_batch(
        "INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings)
        VALUES(2,6,'newer','test','policy','test',0)",
    )?;
    assert_eq!(passed()?, true);
    Ok(())
}

fn history(root: &Path) -> Result<Connection> {
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state"}"#,
    )?;
    fs::write(
        root.join("policy.json"),
        r#"{"version":1,"write_paths":["src"],"attempts":1,"timeout_seconds":20,
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]}"#,
    )?;
    let path = root.join("state/factory.sqlite3");
    drop(Store::open_for_write(&path)?);
    let db = Connection::open(path)?;
    // Cap the open interval so separate commands see the same active time.
    db.execute_batch(r#"
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<6)
        INSERT INTO runs SELECT n,'tasks',n,CASE n WHEN 6 THEN 'reviewing' ELSE 'approved' END FROM ids;
        INSERT INTO run_checkpoints(run_id,actor,inputs)
            SELECT id,'test','{"workflow definition":"{\"id\":\"feature.v1\"}"}' FROM runs;
        INSERT INTO attempts(id,run_id,status,role,started_at,finished_at)
            SELECT id*2-1,id,'completed','implement',datetime('now','-300 seconds'),datetime('now','-280 seconds') FROM runs
            UNION ALL SELECT id*2,id,CASE id WHEN 6 THEN 'running' ELSE 'completed' END,'review',
                datetime('now','-120 seconds'),CASE WHEN id<6 THEN datetime('now','-30 seconds') END FROM runs;
        INSERT INTO attempt_timeouts VALUES(12,5);
        INSERT INTO attempt_models SELECT id,CASE role WHEN 'implement' THEN 'codex' ELSE 'claude' END,
            'v','unknown','unknown','unknown','v' FROM attempts;
        INSERT INTO attempt_usage(attempt_id,project,source,cost_usd,cost_source)
            SELECT id,'sample','reported',0.25,'estimated' FROM attempts WHERE run_id<6;
    "#)?;
    Ok(db)
}

fn forecasts(root: &Path) -> Result<Value> {
    let now = terminal(root, &["now"], true)?;
    let detail = terminal(root, &["run", "6"], true)?;
    shape::check("now", &now)?;
    shape::check("run", &detail)?;
    let card = &now["data"]["moving"]["items"][0];
    let run = &detail["data"]["run"];
    for key in ["estimate", "cost_estimate", "active_seconds", "remaining"] {
        assert_eq!(card[key], run[key], "{key}");
    }
    Ok(run.clone())
}

#[test]
fn forecasts_match_plan_and_show_and_require_comparable_runs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = history(root)?;
    let estimate = &cli(root, &["plan", "--policy", "policy.json"], true)?["estimate"];
    let left = &cli(root, &["run", "show", "6"], true)?["remaining"];
    let run = forecasts(root)?;
    assert_eq!(run["active_seconds"], 25);
    assert_eq!(
        run["active_seconds"],
        20 + left["step"]["active_seconds"].as_u64().unwrap()
    );
    assert!(run["cost"]["usd"].is_null());
    for (key, source, unit) in [
        ("estimate", &estimate["active_seconds"], "seconds"),
        ("remaining", &left["seconds"], "seconds"),
        ("cost_estimate", &estimate["cost_usd"], "usd"),
    ] {
        assert_eq!(run[key]["runs_compared"], 5);
        assert_eq!(run[key]["runs_compared"], source["runs"]);
        for bound in ["low", "high"] {
            assert_eq!(run[key][format!("{bound}_{unit}")], source[bound]);
        }
    }
    db.execute_batch("UPDATE attempt_models SET provider='other' WHERE attempt_id=2")?;
    let four = forecasts(root)?;
    for key in ["estimate", "remaining", "cost_estimate"] {
        assert!(four[key].is_null());
    }
    db.execute_batch(
        "UPDATE attempt_models SET provider='claude' WHERE attempt_id=2;
        UPDATE attempt_usage SET cost_usd=NULL WHERE attempt_id%2=0",
    )?;
    let partial = forecasts(root)?;
    assert_eq!(partial["estimate"], run["estimate"]);
    assert!(partial["cost_estimate"].is_null());
    db.execute_batch("UPDATE attempts SET status='completed',finished_at=datetime(started_at,'+5 seconds') WHERE id=12;
        UPDATE runs SET status='approved' WHERE id=6")?;
    let done = terminal(root, &["run", "6"], true)?;
    assert_eq!(done["data"]["run"]["estimate"], run["estimate"]);
    assert_eq!(done["data"]["run"]["active_seconds"], 25);
    assert!(done["data"]["run"]["remaining"].is_null());
    Ok(())
}

#[test]
fn a_first_step_is_compared_as_in_run_show() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = history(root)?;
    db.execute_batch(
        "UPDATE attempts SET status='not_started' WHERE id=12;
        UPDATE attempts SET status='running',finished_at=NULL WHERE id=11;
        INSERT INTO attempt_timeouts VALUES(11,5);
        UPDATE runs SET status='implementing' WHERE id=6;
        UPDATE attempt_models SET provider='other' WHERE attempt_id=2",
    )?;
    let run = forecasts(root)?;
    let left = &cli(root, &["run", "show", "6"], true)?["remaining"]["seconds"];
    assert_eq!(run["active_seconds"], 5);
    assert_eq!(run["estimate"]["runs_compared"], 5);
    assert_eq!(run["remaining"]["runs_compared"], left["runs"]);
    assert_eq!(run["remaining"]["low_seconds"], left["low"]);
    assert_eq!(run["remaining"]["high_seconds"], left["high"]);
    Ok(())
}

#[test]
fn approval_requires_current_recorded_evidence() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    let run = || terminal(&root, &["run", "1"], true);
    db.execute_batch("UPDATE reviews SET blocking_findings=2 WHERE run_id=1")?;
    let blocked = run()?;
    assert!(
        !blocked["data"]["commands"]
            .to_string()
            .contains("console approve")
    );
    let reason = blocked["data"]["evidence"]["items"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(
        reason,
        &json!({"kind":"approval","passed":false,"recorded_at":null,
        "sentence":"1 unresolved finding prevents approval."})
    );
    db.execute_batch("UPDATE reviews SET blocking_findings=1 WHERE run_id=1")?;
    let accepted = run()?;
    assert!(
        accepted["data"]["commands"]
            .to_string()
            .contains("console approve")
    );
    commands(&root, &accepted)?;
    for (obstacle, clear) in [
        (
            "INSERT INTO gate_resources(name,run_id) VALUES('test',1)",
            "DELETE FROM gate_resources",
        ),
        (
            "INSERT INTO run_coordination(run_id,completion_required) VALUES(1,1)",
            "DELETE FROM run_coordination",
        ),
        (
            "INSERT INTO run_coordination(run_id,predecessor) VALUES(2,1)",
            "DELETE FROM run_coordination",
        ),
        (
            r#"INSERT INTO run_acceptance(run_id,source,criteria) VALUES(1,'{"Registered":"demo"}','{}')"#,
            "DELETE FROM run_acceptance",
        ),
        (
            r#"INSERT INTO run_checkpoints(run_id,actor,inputs) VALUES(1,'test','{"workflow definition":{"steps":[{"kind":"prove"}]}}')"#,
            "DELETE FROM run_checkpoints",
        ),
    ] {
        db.execute_batch(obstacle)?;
        assert!(
            !run()?["data"]["commands"]
                .to_string()
                .contains("console approve"),
            "{obstacle}"
        );
        db.execute_batch(clear)?;
    }
    db.execute_batch(
        "INSERT INTO attempts(id,run_id,status,role) VALUES(7,1,'completed','implement')",
    )?;
    assert!(
        !run()?["data"]["commands"]
            .to_string()
            .contains("console approve")
    );
    Ok(())
}

#[test]
fn held_commands_follow_the_current_pause_limit_and_cancel_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    db.execute_batch(
        "INSERT INTO queue_entries(run_id,issue_id,request,dispatched) VALUES(5,'held','{}',1);
        INSERT INTO limit_holds(run_id,reason) VALUES(5,'budget');",
    )?;
    let check = |expected: &str| -> Result<()> {
        let now = terminal(&root, &["now"], true)?;
        let held = now["data"]["held"]["items"].as_array().unwrap();
        let card = held.iter().find(|row| row["run_id"] == 5).unwrap();
        assert!(
            card["command"].as_str().unwrap().ends_with(expected),
            "{card}"
        );
        commands(&root, card)?;
        let run = terminal(&root, &["run", "5"], true)?;
        let list = run["data"]["commands"].to_string();
        assert_eq!(
            list.contains("release-limit"),
            expected.contains("release-limit")
        );
        assert_eq!(
            list.contains("queue resume"),
            expected.contains("queue resume")
        );
        commands(&root, &run)
    };
    check("run release-limit 5")?;
    db.execute_batch("UPDATE queue_entries SET hold_reason='operator_paused' WHERE run_id=5")?;
    check("run release-limit 5")?;
    db.execute_batch(
        "UPDATE queue_entries SET hold_reason=NULL WHERE run_id=5;
        INSERT INTO limit_waits(run_id,provider,reason) VALUES(5,'sample','budget')",
    )?;
    check("console show 5")?;
    db.execute_batch("UPDATE queue_entries SET hold_reason='operator_paused' WHERE run_id=5")?;
    check("queue resume 5")?;
    db.execute_batch(
        "UPDATE queue_entries SET hold_reason=NULL WHERE run_id=5;
        DELETE FROM limit_waits;
        INSERT INTO run_controls(run_id,requested_at) VALUES(5,CURRENT_TIMESTAMP)",
    )?;
    check("console show 5")?;
    let paused = terminal(&root, &["run", "6"], true)?;
    assert!(
        paused["data"]["commands"]
            .to_string()
            .contains("queue resume 6")
    );
    commands(&root, &paused)?;
    Ok(())
}

#[test]
fn report_command_requires_a_readable_report() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    db.execute_batch("INSERT INTO runs VALUES(9,'demo',19,'report_ready')")?;
    let run = || terminal(&root, &["run", "9"], true);
    assert!(
        !run()?["data"]["commands"]
            .to_string()
            .contains("report show")
    );
    db.execute_batch(
        r#"INSERT INTO local_reports(run_id,source,document) VALUES(9,'{}','{"kind":"product"}')"#,
    )?;
    let ready = run()?;
    assert!(
        ready["data"]["commands"]
            .to_string()
            .contains("run report show 9")
    );
    commands(&root, &ready)
}

#[test]
fn questions_and_plan_commands_use_the_recorded_state() -> Result<()> {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    db.execute_batch(
        "INSERT INTO runs VALUES(9,'demo',19,'needs_input');
         INSERT INTO attempts(id,run_id,status,role) VALUES(7,5,'completed','plan');",
    )?;
    db.execute(
        "UPDATE run_retention SET worktree=?1 WHERE run_id=5",
        [root.join("source").to_str().unwrap()],
    )?;
    let questions = terminal(&root, &["run", "9"], true)?;
    assert!(
        questions["data"]["commands"]
            .to_string()
            .contains("run questions 9")
    );
    commands(&root, &questions)?;
    let mut digest = String::new();
    for byte in Sha256::digest(b"{}") {
        use std::fmt::Write as _;
        write!(digest, "{byte:02x}")?;
    }
    db.execute(
        "INSERT INTO technical_plans(run_id,attempt_id,base,policy,context_hash,document,digest,decision)
           VALUES(5,7,?1,'policy','context','{}',?2,'pending')",
        [decide::git(&root.join("source"), &["rev-parse","HEAD"])?,digest],
    )?;
    let plan = terminal(&root, &["run", "5"], true)?;
    assert!(plan["data"]["commands"].to_string().contains(" --plan "));
    commands(&root, &plan)?;
    db.execute_batch("UPDATE technical_plans SET document='[]'")?;
    let changed = terminal(&root, &["run", "5"], true)?;
    assert!(
        !changed["data"]["commands"]
            .to_string()
            .contains("console approve")
    );
    Ok(())
}

#[test]
fn a_hotfix_is_first_and_passes_the_decision_limit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    db.execute_batch(
        "INSERT INTO incidents(id,target,production,tracker,marker,details,deployment)
            VALUES(1,'sample',0,'demo','m','{}','d');
        INSERT INTO hotfixes(run,incident,target,repository,source,base,running,patch,policy,task,settings)
            VALUES(7,1,'sample','r','s','b','r','p','p','t','{}');",
    )?;
    let queued = || -> Result<Value> {
        Ok(terminal(&root, &["now"], true)?["data"]["queued"]["items"].clone())
    };
    let words = |rows: &Value| -> Vec<(i64, String)> {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let code = row["reason"]["code"].as_str().unwrap().to_owned();
                (row["run_id"].as_i64().unwrap(), code)
            })
            .collect()
    };
    let expected = |rows: [(i64, &str); 2]| rows.map(|(id, code)| (id, code.to_owned())).to_vec();
    assert_eq!(
        words(&queued()?),
        expected([(7, "no_worker"), (3, "no_worker")])
    );
    let store = Store::open_for_read(&root.join("state/factory.sqlite3"))?;
    let _worker = store.lock_queue()?;
    fs::write(
        root.join("factory.json"),
        r#"{"version":1,"state_dir":"state","decision_limits":{"total":1,"per_project":1}}"#,
    )?;
    assert_eq!(
        words(&queued()?),
        expected([(7, "waiting_for_worker"), (3, "decisions_open")])
    );
    db.execute_batch("UPDATE hotfixes SET cancelled='no longer needed'")?;
    assert_eq!(
        words(&queued()?),
        expected([(3, "decisions_open"), (7, "decisions_open")])
    );
    Ok(())
}
