use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

use super::{BIN, cli, compare, decide, read, records, shape, terminal};
use crate::Server;

/// Two clients. The first owns runs 1 and 2 of the shared records, through the
/// project hash `sample` that their usage rows carry. Returns a token that the
/// records hold and no answer may repeat.
fn registry(root: &Path, db: &Connection) -> Result<String> {
    let token = format!("ghp_{}", "a".repeat(32));
    for folder in ["api", "web", "shop", "sign-in", "sign-in/codex"] {
        fs::create_dir(root.join(folder))?;
        fs::set_permissions(root.join(folder), fs::Permissions::from_mode(0o700))?;
    }
    fs::write(root.join("sign-in/codex/auth.json"), &token)?;
    for folder in ["api", "web", "shop"] {
        decide::git(&root.join(folder), &["init", "-q"])?;
    }
    db.execute(
        "INSERT INTO client_workspaces VALUES('harbour','Example freight',1),('orchard',?1,1)",
        [&token],
    )?;
    let own = root.join("sign-in");
    for (workspace, space, project, identity, tracker, sign_in) in [
        (
            "harbour",
            "api",
            ".",
            "sample",
            Some("billing"),
            own.to_str(),
        ),
        ("harbour", "web", "web", "web-hash", None, Some("machine")),
        ("orchard", "shop", "shop", "shop-hash", None, None),
    ] {
        db.execute(
            "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,
                tracker,added_at,sign_in) VALUES(?1,?2,'sample',?3,?4,?5,?6,1,?7)",
            rusqlite::params![
                workspace,
                space,
                project,
                root.join(space).to_str(),
                identity,
                tracker,
                sign_in,
            ],
        )?;
    }
    db.execute_batch(
        "INSERT INTO space_connections(workspace,user_space,used_space,reason,share_memory,added_at)
            VALUES('harbour','web','api','Web calls the API',0,1);
        INSERT INTO provider_pauses VALUES('codex',60,unixepoch()+600);
        UPDATE review_findings SET summary='harbour-run-text';
        UPDATE run_stops SET reason='harbour-run-text';",
    )?;
    Ok(token)
}

/// A folder a sign-in may live in: sign-ins are refused under `/tmp`, which is
/// where Linux keeps temporary folders.
pub(super) fn private_folder() -> Result<tempfile::TempDir> {
    let dir = if cfg!(target_os = "macos") {
        tempfile::tempdir()?
    } else {
        tempfile::tempdir_in("/var/tmp")?
    };
    Ok(dir)
}

#[test]
fn registry_counts_match_the_other_views_and_private_text_stays_out() -> Result<()> {
    let dir = private_folder()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    let token = registry(&root, &db)?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    let reply = compare(&root, &server, &cookie, "workspaces", &["workspaces"])?;
    let data = &reply["data"];
    shape::populated("workspaces", data);
    shape::check("workspaces", &reply)?;

    let raw = reply.to_string();
    for hidden in [
        "harbour-run-text",
        "private-",
        // A team message of run 1.
        "Add a test",
        token.as_str(),
        "ghp_",
        "auth.json",
        root.join("sign-in").to_str().unwrap(),
        root.join("state").to_str().unwrap(),
    ] {
        assert!(!raw.contains(hidden), "{hidden}");
    }

    let harbour = &data["workspaces"]["items"][0];
    let orchard = &data["workspaces"]["items"][1];
    assert!(!orchard.to_string().contains("harbour"));
    assert!(!orchard.to_string().contains("billing"));
    assert_eq!(orchard["client"], "[withheld]");
    assert_eq!(orchard["runs_moving"], 0);
    assert_eq!(orchard["decisions_waiting"], 0);
    assert_eq!(
        orchard["spaces"]["items"][0]["sign_in"]["source"],
        "refused"
    );
    let api = &harbour["spaces"]["items"][0];
    assert_eq!(api["folder"], root.join("api").to_str().unwrap());
    assert_eq!(api["folder_state"]["code"], "unchecked");
    assert_eq!(api["sign_in"]["source"], "own");
    assert_eq!(api["runs_moving"], 1);
    assert_eq!(api["decisions_waiting"], 1);
    assert_eq!(
        api["spend_today"],
        json!({"usd":1.25,"calls_with_cost":1,"calls_without_cost":1})
    );
    assert_eq!(data["paused"]["items"][0]["name"], "codex");
    assert!(data["reaches"].is_null());

    let now = terminal(&root, &["now"], true)?;
    let inbox = terminal(&root, &["decisions"], true)?;
    let total = |key: &str| {
        let listed = data["workspaces"]["items"].as_array().unwrap();
        let parts = listed.iter().chain([&data["unassigned"]]);
        parts.filter_map(|part| part[key].as_u64()).sum::<u64>()
    };
    assert_eq!(json!(total("runs_moving")), now["data"]["moving"]["total"]);
    assert_eq!(
        json!(total("decisions_waiting")),
        inbox["data"]["groups"]["blocking"]["total"]
    );

    // Each offered command names a subcommand this program has.
    let rows = data["add"].as_array().unwrap().iter();
    for row in rows.chain(data["change"].as_array().unwrap()) {
        let words: Vec<_> = row["command"].as_str().unwrap().split(' ').collect();
        let start = words.iter().position(|w| *w == "--config").unwrap() + 2;
        let output = Command::new(BIN)
            .args(&words[start..start + 2])
            .arg("--help")
            .output()?;
        ensure!(output.status.success(), "{words:?}");
    }
    let command = harbour["connections"]["items"][0]["disconnect"]["command"]
        .as_str()
        .unwrap();
    assert!(command.ends_with(" space disconnect harbour/web harbour/api"));
    cli(
        &root,
        &["space", "disconnect", "harbour/web", "harbour/api"],
        true,
    )?;
    Ok(())
}

#[test]
fn an_empty_registry_answers_empty_lists_without_creating_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("factory.json");
    fs::write(&file, r#"{"version":1,"state_dir":"state"}"#)?;
    let server = Server::configured(&file, &[])?;
    let cookie = server.cookie()?;
    let reply: Value = read(&server.request("GET", "/api/v1/workspaces", &cookie)?, 200)?;
    let data = &reply["data"];
    assert_eq!(data["workspaces"], json!({"items":[],"total":0}));
    assert_eq!(data["paused"], json!({"items":[],"total":0}));
    assert_eq!(
        data["unassigned"],
        json!({"runs_moving":0,"decisions_waiting":0,
            "spend_today":{"usd":0.0,"calls_with_cost":0,"calls_without_cost":0}})
    );
    assert!(data["reaches"].is_null());
    for (method, path, auth, status) in [
        ("GET", "/api/v1/workspaces", "", 403),
        ("POST", "/api/v1/workspaces", cookie.as_str(), 405),
        ("GET", "/api/v1/workspaces?x=1", cookie.as_str(), 400),
    ] {
        read(&server.request(method, path, auth)?, status)?;
    }
    assert!(!dir.path().join("state").exists());
    Ok(())
}
