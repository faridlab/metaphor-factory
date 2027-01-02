use anyhow::Result;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use super::{cli, compare, decide, read, records, shape, terminal};
use crate::Server;

/// What a sign-in folder holds and no answer may repeat.
const PRIVATE: [&str; 5] = [
    "person@example.org",
    "Example Person",
    "user-5f0c",
    "org-9a21",
    "account-77",
];

/// Two spaces with their own and a borrowed sign-in, one with the machine
/// sign-in, one with none recorded, a paused account, a tool server and a
/// policy that a queued run uses. Returns the token held by the sign-in folder.
fn access(root: &Path, db: &Connection) -> Result<String> {
    let token = format!("ghp_{}", "a".repeat(32));
    let own = root.join("sign-in");
    for folder in ["api", "web", "shop", "docs", "sign-in", "sign-in/codex"] {
        fs::create_dir(root.join(folder))?;
        fs::set_permissions(root.join(folder), fs::Permissions::from_mode(0o700))?;
    }
    fs::write(
        own.join("codex/auth.json"),
        json!({"token":token,"email":PRIVATE[0],"name":PRIVATE[1],"user_id":PRIVATE[2],
            "organization_id":PRIVATE[3],"account_id":PRIVATE[4]})
        .to_string(),
    )?;
    for folder in ["api", "web", "shop", "docs"] {
        decide::git(&root.join(folder), &["init", "-q"])?;
    }
    db.execute_batch("INSERT INTO client_workspaces VALUES('harbour',NULL,1),('orchard',NULL,1)")?;
    for (workspace, space, tracker, sign_in) in [
        ("harbour", "api", Some("billing"), own.to_str()),
        ("harbour", "web", Some("billing"), None),
        ("orchard", "shop", None, Some("machine")),
        ("orchard", "docs", None, None),
    ] {
        db.execute(
            "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,
                tracker,added_at,sign_in) VALUES(?1,?2,'sample',?2,?3,?2,?4,1,?5)",
            rusqlite::params![
                workspace,
                space,
                root.join(space).to_str(),
                tracker,
                sign_in
            ],
        )?;
    }
    let account = format!(
        "codex@{}",
        &decide::digest(own.to_str().unwrap().as_bytes())[..12]
    );
    db.execute_batch(
        "INSERT INTO space_connections(workspace,user_space,used_space,reason,share_memory,added_at,
            share_sign_in) VALUES('harbour','web','api','Web calls the API',0,1,1)",
    )?;
    db.execute(
        "INSERT INTO provider_pauses VALUES(?1,60,unixepoch()+600)",
        [account],
    )?;
    fs::write(
        root.join("policy.json"),
        r#"{"version":1,"write_paths":["src"],"attempts":1,"timeout_seconds":20,
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]}"#,
    )?;
    db.execute(
        "UPDATE queue_entries SET request=json_set(request,'$.spec.policy',?1) WHERE run_id=3",
        [root.join("policy.json").to_str().unwrap()],
    )?;
    db.execute(
        "INSERT OR REPLACE INTO run_retention(run_id,changed_at) VALUES(3,unixepoch())",
        [],
    )?;
    fs::write(root.join("graph-server"), "")?;
    fs::write(
        root.join("factory.json"),
        json!({"version":1,"state_dir":"state","extensions":{"servers":[{
            "name":"code-graph","command":"graph-server","args":["mcp"],"project":"api",
            "tools":["query","trace"],"tools_sha256":"a".repeat(64),"response_bytes":1000,
            "timeout_ms":1000,"max_calls":4}]}})
        .to_string(),
    )?;
    Ok(token)
}

#[test]
fn recorded_access_is_listed_without_folders_or_account_identities() -> Result<()> {
    let dir = super::workspaces::private_folder()?;
    let root = dir.path().canonicalize()?;
    let db = records(&root)?;
    let token = access(&root, &db)?;
    let server = Server::configured(&root.join("factory.json"), &[])?;
    let cookie = server.cookie()?;
    let reply = compare(&root, &server, &cookie, "tools", &["tools"])?;
    let data = &reply["data"];
    shape::populated("tools", data);
    shape::check("tools", &reply)?;

    let raw = reply.to_string();
    let folder = root.join("sign-in");
    let hash = decide::digest(folder.to_str().unwrap().as_bytes());
    let hidden = [
        token.as_str(),
        "ghp_",
        "auth.json",
        "sign-in/",
        "codex@",
        &hash[..12],
        root.to_str().unwrap(),
        "graph-server",
    ];
    for value in hidden.into_iter().chain(PRIVATE) {
        assert!(!raw.contains(value), "{value}");
    }

    let rows = data["sign_ins"]["items"].as_array().unwrap();
    let find = |space: &str, service: &str| {
        rows.iter()
            .find(|row| row["project"] == space && row["service"] == service)
            .unwrap()
    };
    // Nothing is listed for the space whose sign-in was never recorded.
    assert!(rows.iter().all(|row| row["project"] != "docs"));
    assert_eq!(find("api", "Codex")["source"]["code"], "own");
    assert_eq!(find("web", "Codex")["source"]["code"], "shared");
    assert_eq!(
        find("web", "Codex")["source"]["sentence"],
        "Uses the sign-in of harbour/api."
    );
    assert_eq!(find("shop", "Claude")["source"]["code"], "machine");
    for space in ["api", "web"] {
        assert!(find(space, "Codex")["paused"]["until"].is_string());
        assert!(find(space, "Claude")["paused"].is_null());
    }
    assert!(find("shop", "Codex")["paused"].is_null());
    for key in ["looks", "access_mode", "held", "requests"] {
        assert!(data[key].is_null(), "{key}");
    }
    assert_eq!(data["role_access"], json!({"items":[],"total":0}));
    assert_eq!(
        data["connections"]["items"][0]["sentence"],
        "Ticket tracker recorded for harbour/api, harbour/web."
    );
    assert_eq!(data["tool_servers"]["items"][0]["tools"], 2);
    let role = &data["role_tools"]["items"][0];
    assert!(
        role["role"]["code"]
            .as_str()
            .unwrap()
            .starts_with("implement:")
    );
    assert_eq!(
        role["groups"][0]["tools"][1]["sentence"],
        "Changes are accepted only in: src."
    );
    Ok(())
}

#[test]
fn nothing_recorded_answers_as_a_page_that_is_not_sent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("factory.json");
    fs::write(&file, r#"{"version":1,"state_dir":"state"}"#)?;
    let server = Server::configured(&file, &[])?;
    let cookie = server.cookie()?;
    for (method, path, auth, status, code) in [
        ("GET", "/api/v1/tools", cookie.as_str(), 404, "not_found"),
        ("GET", "/api/v1/tools", "", 403, "not_signed_in"),
        (
            "POST",
            "/api/v1/tools",
            cookie.as_str(),
            405,
            "method_not_allowed",
        ),
        (
            "GET",
            "/api/v1/tools?x=1",
            cookie.as_str(),
            400,
            "bad_request",
        ),
    ] {
        let value: Value = read(&server.request(method, path, auth)?, status)?;
        assert_eq!(value["error"]["code"], code);
    }
    assert_eq!(
        terminal(dir.path(), &["tools"], false)?["error"]["code"],
        "not_found"
    );
    assert!(!dir.path().join("state").exists());
    // A registered space without a recorded sign-in or tracker changes nothing.
    fs::create_dir(dir.path().join("app"))?;
    decide::git(&dir.path().join("app"), &["init", "-q"])?;
    cli(
        dir.path(),
        &["workspace", "add", "harbour", "--client", "Example"],
        true,
    )?;
    let db = Connection::open(dir.path().join("state/factory.sqlite3"))?;
    db.execute(
        "INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
            VALUES('harbour','app','sample','.',?1,'app',1)",
        [dir.path().join("app").to_str()],
    )?;
    read(&server.request("GET", "/api/v1/tools", &cookie)?, 404)?;
    Ok(())
}
