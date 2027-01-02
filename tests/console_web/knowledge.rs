use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path};

use super::{cli, compare, read, records, shape, terminal};
use crate::Server;

/// One solution record of a registered checkout.
fn solution(
    db: &Connection,
    project: &str,
    run: Option<i64>,
    problem: &str,
    text: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO solutions(project,revision,source_run,draft) VALUES(?1,?2,?3,?4)",
        params![
            project,
            "a".repeat(40),
            run,
            json!({"problem":problem,"solution":text,"files":["src/range.rs"],"applies":"Ranges"})
                .to_string()
        ],
    )?;
    Ok(())
}

fn context(
    root: &Path,
    file: &str,
    role: &str,
    instructions: &[&str],
    files: &[&str],
) -> Result<()> {
    let path = root.join("state/artifacts").join(file);
    fs::create_dir_all(path.parent().unwrap())?;
    let list = |paths: &[&str]| {
        paths
            .iter()
            .map(|path| json!({"path":path,"git_blob":"b".repeat(40)}))
            .collect::<Vec<_>>()
    };
    fs::write(
        path,
        json!({"role":role,"instructions":list(instructions),"selected":list(files),"decisions":[]})
            .to_string(),
    )?;
    Ok(())
}

/// Records of two clients' spaces. Returns the values no answer may repeat.
fn knowledge(root: &Path, db: &Connection) -> Result<Vec<String>> {
    let token = format!("ghp_{}", "a".repeat(32));
    db.execute_batch("INSERT INTO client_workspaces VALUES('harbour',NULL,1),('orchard',NULL,1)")?;
    for (workspace, space, target, identity) in [
        ("harbour", "api", "A/B + café", "id-api"),
        ("orchard", "shop", ".", "id-shop"),
    ] {
        db.execute(
            "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,
                added_at) VALUES(?1,?2,'sample',?3,?4,?5,1)",
            params![
                workspace,
                space,
                target,
                root.join(space).to_str(),
                identity
            ],
        )?;
    }
    solution(
        db,
        "id-api",
        Some(1),
        "The last element is lost",
        "Use an inclusive bound",
    )?;
    solution(
        db,
        "id-shop",
        None,
        "See /home/example-person/notes",
        &format!("Send {token}"),
    )?;
    solution(db, "id-api", None, "An old problem", "withdrawn-marker")?;
    db.execute_batch(
        "UPDATE solutions SET withdrawn=1 WHERE id=3;
        INSERT INTO solution_uses VALUES(4,1,'digest'),(3,1,'digest')",
    )?;
    db.execute(
        "INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reason,evidence)
            VALUES(1,'handover','implementer','tester','handover','Implementation report submitted.',
                   '{\"private\":\"evidence-marker\"}'),
            (2,'handover','implementer','tester','handover',?1,'{}')",
        [format!("Read /home/example-person/plan with {token}")],
    )?;
    context(
        root,
        "run-1/implementation-context.json",
        "implement",
        &["CLAUDE.md"],
        &["src/lib.rs"],
    )?;
    context(
        root,
        "run-1/review-context.json",
        "review",
        &["CLAUDE.md"],
        &[],
    )?;
    context(
        root,
        "run-2/round-1/implementation-context.json",
        "implement",
        &["/home/example-person/CLAUDE.md"],
        &[],
    )?;
    context(
        root,
        "outside.json",
        "implement",
        &["linked-marker.md"],
        &[],
    )?;
    symlink(
        root.join("state/artifacts/outside.json"),
        root.join("state/artifacts/run-2/review-context.json"),
    )?;
    Ok(vec![
        token,
        "ghp_".into(),
        "example-person".into(),
        "withdrawn-marker".into(),
        "evidence-marker".into(),
        "linked-marker".into(),
        root.to_str().unwrap().into(),
    ])
}

fn row<'a>(data: &'a Value, list: &str, key: &str, value: &str) -> &'a Value {
    data[list]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row[key] == value)
        .unwrap_or_else(|| panic!("{list} {value}"))
}

#[test]
fn records_are_listed_under_their_own_project_without_private_text() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    let hidden = knowledge(&root, &db)?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    let reply = compare(&root, &server, &cookie, "knowledge", &["knowledge"])?;
    let data = &reply["data"];
    shape::populated("knowledge", data);
    shape::check("knowledge", &reply)?;
    let raw = reply.to_string();
    for value in &hidden {
        assert!(!raw.contains(value), "{value}");
    }
    // Two clients have records, so no single project is named for the page.
    for key in ["scope", "waiting", "lookup", "report", "gaps", "start"] {
        assert!(data[key].is_null(), "{key}");
    }

    let rules = row(data, "sources", "name", "CLAUDE.md");
    assert_eq!(rules["project"], "harbour/api");
    assert_eq!(
        rules["holds"],
        "Project instructions · given to the implementer and reviewer in 1 run"
    );
    assert!(rules["on"].is_null() && rules["stale"].is_null());
    assert_eq!(
        row(data, "sources", "name", "src/lib.rs")["holds"],
        "Project file · given to the implementer in 1 run"
    );
    assert_eq!(
        row(data, "sources", "name", "[withheld]")["project"],
        "orchard/shop"
    );
    assert_eq!(data["sources"]["total"], 3);

    assert_eq!(data["memories"]["total"], 2);
    assert_eq!(data["memories"]["new_this_week"], 2);
    let memory = row(data, "memories", "code", "solution-1");
    assert_eq!(memory["project"], "harbour/api");
    assert_eq!(memory["text"], "Use an inclusive bound");
    assert_eq!(memory["issue"], 11);
    assert_eq!(memory["times_used"], 2);
    assert_eq!(
        memory["used_by"],
        json!([{"who":"Implementer","times":1},{"who":"Reviewer","times":1}])
    );
    assert!(memory["accepted_by"].is_null());
    let other = row(data, "memories", "code", "solution-2");
    assert_eq!(other["project"], "orchard/shop");
    assert_eq!(other["text"], "[withheld]");
    assert_eq!(other["came_from"][0]["detail"], "[withheld]");

    let note = row(data, "handovers", "project", "harbour/api");
    assert_eq!(note["run_id"], 1);
    assert_eq!(note["to"], "tester");
    assert_eq!(note["summary"], "Implementation report submitted.");
    assert_eq!(
        row(data, "handovers", "project", "orchard/shop")["summary"],
        "[withheld]"
    );
    Ok(())
}

#[test]
fn one_project_is_named_and_nothing_recorded_is_not_a_page() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("factory.json");
    fs::write(&file, r#"{"version":1,"state_dir":"state"}"#)?;
    let server = Server::configured(&file, &[])?;
    let cookie = server.cookie()?;
    for (method, path, auth, status, code) in [
        (
            "GET",
            "/api/v1/knowledge",
            cookie.as_str(),
            404,
            "not_found",
        ),
        ("GET", "/api/v1/knowledge", "", 403, "not_signed_in"),
        (
            "POST",
            "/api/v1/knowledge",
            cookie.as_str(),
            405,
            "method_not_allowed",
        ),
        (
            "GET",
            "/api/v1/knowledge?x=1",
            cookie.as_str(),
            400,
            "bad_request",
        ),
    ] {
        let value: Value = read(&server.request(method, path, auth)?, status)?;
        assert_eq!(value["error"]["code"], code);
    }
    assert_eq!(
        terminal(dir.path(), &["knowledge"], false)?["error"]["code"],
        "not_found"
    );
    assert!(!dir.path().join("state").exists());
    cli(
        dir.path(),
        &["workspace", "add", "harbour", "--client", "Example"],
        true,
    )?;
    read(&server.request("GET", "/api/v1/knowledge", &cookie)?, 404)?;
    let db = Connection::open(dir.path().join("state/factory.sqlite3"))?;
    db.execute(
        "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
            VALUES('harbour','app','sample','.',?1,'app',1)",
        [dir.path().join("app").to_str()],
    )?;
    solution(&db, "app", None, "A problem", "A remedy")?;
    let reply = read(&server.request("GET", "/api/v1/knowledge", &cookie)?, 200)?;
    assert_eq!(
        reply["data"]["scope"],
        json!({"workspace":"harbour","project":"app"})
    );
    assert_eq!(reply["data"]["sources"], json!({"items":[],"total":0}));
    assert_eq!(reply["data"]["handovers"], json!({"items":[],"total":0}));
    Ok(())
}

#[test]
fn a_damaged_record_leaves_the_others_listed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    db.execute_batch("PRAGMA foreign_keys=OFF")?;
    solution(&db, "id-api", Some(1), "A problem", "A good remedy")?;
    solution(
        &db,
        "id-api",
        Some(999),
        "A problem",
        "A remedy of a lost run",
    )?;
    db.execute(
        "INSERT INTO solutions(project,revision,draft) VALUES('id-api',?1,'{broken')",
        ["a".repeat(40)],
    )?;
    db.execute_batch(
        "INSERT INTO team_messages(id,run_id,kind,sender,receiver,topic,reason,evidence)
            VALUES(50,1,'handover','implementer','tester','handover','A good note','{}')",
    )?;
    context(
        &root,
        "run-1/implementation-context.json",
        "implement",
        &["CLAUDE.md"],
        &[],
    )?;
    fs::write(
        root.join("state/artifacts/run-1/broken-context.json"),
        "{broken",
    )?;
    // A context over the size limit is not read.
    let large = "x".repeat(1024 * 1024);
    context(
        &root,
        "run-1/large-context.json",
        "implement",
        &[&large],
        &[],
    )?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    let reply = compare(&root, &server, &cookie, "knowledge", &["knowledge"])?;
    let data = &reply["data"];
    assert_eq!(data["sources"]["total"], 1);
    assert_eq!(data["memories"]["total"], 3);
    let good = row(data, "memories", "code", "solution-1");
    assert_eq!(good["text"], "A good remedy");
    assert_eq!(good["status"]["code"], "confirmed");
    let lost = row(data, "memories", "code", "solution-2");
    assert_eq!(lost["text"], "A remedy of a lost run");
    assert_eq!(lost["status"]["code"], "in_doubt");
    assert_eq!(lost["note"], "The run it came from cannot be read.");
    assert!(lost["run_id"].is_null() && lost["issue"].is_null());
    let broken = row(data, "memories", "code", "solution-3");
    assert_eq!(broken["text"], "This record cannot be read.");
    assert_eq!(broken["status"]["code"], "unreadable");
    assert!(!reply.to_string().contains("{broken"));
    assert_eq!(data["handovers"]["items"][0]["summary"], "A good note");
    Ok(())
}

/// Run with `--ignored --nocapture` to see how long one read of a large history takes.
#[test]
#[ignore = "a measurement, not a check"]
fn time_one_read_of_many_saved_contexts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    db.execute_batch(
        "WITH RECURSIVE ids(n) AS (VALUES(9) UNION ALL SELECT n+1 FROM ids WHERE n<200)
            INSERT INTO runs SELECT n,'demo',n+10,'registered' FROM ids",
    )?;
    // Four rounds of two contexts, each naming 20 files and listing 600 more.
    let list: Vec<_> = (0..600)
        .map(|n| json!({"path":format!("src/module/file_{n}.rs"),"reason":"budget"}))
        .collect();
    let mut bytes = 0;
    for run in 1..=200 {
        for round in ["", "round-1/", "round-2/", "round-3/"] {
            let folder = root.join(format!("state/artifacts/run-{run}/{round}"));
            fs::create_dir_all(&folder)?;
            for role in ["implement", "review"] {
                let text = json!({"role":role,"instructions":[{"path":"CLAUDE.md"}],
                    "selected":&list[..20],"listed":list,"decisions":[]})
                .to_string();
                bytes += text.len();
                fs::write(folder.join(format!("{role}-context.json")), text)?;
            }
        }
    }
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    for _ in 0..3 {
        let start = std::time::Instant::now();
        let reply = read(&server.request("GET", "/api/v1/knowledge", &cookie)?, 200)?;
        eprintln!(
            "{} ms, {} bytes of contexts written, {} sources",
            start.elapsed().as_millis(),
            bytes,
            reply["data"]["sources"]["total"]
        );
    }
    Ok(())
}
