#![cfg(unix)]

use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

struct Registry(tempfile::TempDir);

impl Registry {
    fn new() -> Result<Self> {
        let fixture = Self(tempfile::tempdir()?);
        let root = fixture.0.path();
        fs::write(
            root.join("factory.json"),
            r#"{"version":1,"state_dir":"state"}"#,
        )?;
        for (name, script) in [("dit", "cat trackers"), ("metaphor", "cat projects.json")] {
            let file = root.join(name);
            fs::write(&file, format!("#!/bin/sh\n{script}\n"))?;
            fs::set_permissions(file, fs::Permissions::from_mode(0o755))?;
        }
        fs::write(root.join("trackers"), "")?;
        fixture.checkout("one")?;
        Ok(fixture)
    }
    fn git(&self, dir: &str, args: &[&str]) -> Result<()> {
        ensure!(
            Command::new("git")
                .current_dir(self.0.path().join(dir))
                .env("HOME", self.0.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(args)
                .status()?
                .success(),
            "git {args:?}"
        );
        Ok(())
    }
    fn checkout(&self, name: &str) -> Result<()> {
        fs::create_dir_all(self.0.path().join(name))?;
        self.git(name, &["init", "-q"])?;
        self.git(
            name,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                name,
            ],
        )
    }
    fn invoke(&self, args: &[&str], error: Option<&str>) -> Result<Value> {
        let root = self.0.path();
        let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("USER", "operator")
            .env(
                "PATH",
                std::env::join_paths([root, Path::new("/usr/bin"), Path::new("/bin")])?,
            )
            .args(args)
            .output()?;
        let message = String::from_utf8_lossy(&output.stderr);
        if let Some(expected) = error {
            ensure!(
                !output.status.success() && message.contains(expected),
                "{args:?}: {message}"
            );
            return Ok(Value::Null);
        }
        ensure!(output.status.success(), "{args:?}: {message}");
        Ok(serde_json::from_slice(&output.stdout)?)
    }
    fn run(&self, args: &[&str]) -> Result<Value> {
        self.invoke(args, None)
    }
    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(
            self.0.path().join("state/factory.sqlite3"),
        )?)
    }
    fn spaces(&self) -> Result<()> {
        self.run(&["workspace", "add", "a", "--own"])?;
        self.run(&["workspace", "add", "b", "--client", "Sample"])?;
        self.run(&["space", "add", "one", "--workspace", "a", "--no-tracker"])?;
        Ok(())
    }
}

#[test]
fn detection_and_listing_are_read_only_even_before_migration() -> Result<()> {
    let f = Registry::new()?;
    assert_eq!(f.run(&["space", "warnings"])?, json!([]));
    let empty = f.run(&["workspace", "list"])?;
    assert_eq!(empty["workspaces"], json!([]));
    assert_eq!(empty["unassigned"]["spend_today"]["cost_usd"], json!(0.0));
    assert_eq!(empty["unassigned"]["spend_today"]["calls"], 0);
    let detected = f.run(&["space", "detect", "one"])?;
    assert_eq!(detected["source"], "git");
    assert!(
        detected["missing"]
            .as_array()
            .unwrap()
            .contains(&json!("--tracker"))
    );
    assert!(!f.0.path().join("state").exists());
    f.run(&["workspace", "add", "a", "--own"])?;
    f.invoke(
        &["space", "add", "one", "--workspace", "a"],
        Some("--tracker"),
    )?;
    assert_eq!(f.run(&["workspace", "show", "a"])?["spaces"], json!([]));
    let db = f.db()?;
    db.execute_batch("DROP TABLE space_connections; DROP TABLE spaces; DROP TABLE client_workspaces; PRAGMA user_version=56;")?;
    let previous = db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?;
    assert_eq!(f.run(&["space", "warnings", "--all"])?, json!([]));
    assert_eq!(f.run(&["workspace", "list"])?["workspaces"], json!([]));
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
        previous
    );
    f.run(&["workspace", "add", "b", "--own"])?;
    assert_eq!(f.run(&["audit", "verify"])?["state"], "intact");
    Ok(())
}

#[test]
fn spaces_refuse_overlaps_shared_git_and_cross_client_links() -> Result<()> {
    let f = Registry::new()?;
    f.spaces()?;
    f.checkout("one/nested")?;
    f.git("one", &["worktree", "add", "-q", "--detach", "../linked"])?;
    for (path, reason) in [
        ("one", "already"),
        ("one/nested", "overlap"),
        ("linked", "Git storage"),
    ] {
        f.invoke(
            &["space", "add", path, "--workspace", "b", "--no-tracker"],
            Some(reason),
        )?;
    }
    f.checkout("two")?;
    assert_eq!(f.run(&["space", "detect", "two"])?["workspace"], "a");
    f.run(&["space", "add", "two", "--workspace", "b", "--no-tracker"])?;
    f.invoke(
        &["space", "connect", "a/one", "b/two", "--reason", "uses API"],
        Some("different workspaces"),
    )?;
    let db = f.db()?;
    db.pragma_update(None, "foreign_keys", true)?;
    assert!(
        db.execute(
            "INSERT INTO space_connections(workspace,user_space,used_space,reason,share_memory,added_at) VALUES ('a','one','two','uses API',0,0)",
            []
        )
        .is_err()
    );
    f.invoke(&["workspace", "remove", "a"], Some("one"))?;
    f.checkout("two/inside")?;
    f.invoke(&["space", "move", "a/one", "two/inside"], Some("overlap"))?;
    Ok(())
}

#[test]
fn manifest_lists_uncloned_projects_and_tracker_paths_with_spaces() -> Result<()> {
    let f = Registry::new()?;
    let root = f.0.path().canonicalize()?;
    f.checkout("one/service")?;
    fs::create_dir(root.join("one/task files"))?;
    fs::write(root.join("one/metaphor.yaml"), "")?;
    fs::write(root.join("one/projects.json"),json!({"version":1,"data":{"projects":[{"name":"api","path":"service"},{"name":"shop","path":"shop"}]}}).to_string())?;
    fs::write(
        root.join("trackers"),
        format!(
            "* first   {}/one/task files\n  second   {}/one\n",
            root.display(),
            root.display()
        ),
    )?;
    f.run(&["workspace", "add", "a", "--own"])?;
    f.invoke(&["space", "add", "one", "--workspace", "a"], Some("shop"))?;
    let detected = f.run(&["space", "detect", "one/service"])?;
    assert_eq!(detected["project"], "api");
    assert_eq!(detected["source"], "metaphor");
    assert_eq!(detected["trackers"], json!(["first", "second"]));
    f.run(&[
        "space",
        "add",
        "one/service",
        "--workspace",
        "a",
        "--tracker",
        "first",
    ])?;
    let selected = f.run(&[
        "resolve",
        "--workspace",
        "a",
        "--project",
        "service",
        "--environment",
        "local",
    ])?;
    assert_eq!(selected["project_root"], json!(root.join("one/service")));
    f.run(&["space", "add", "one", "--workspace", "a", "--project", "."])?;
    assert_eq!(f.run(&["space", "show", "a/one"])?["tracker"], "second");
    Ok(())
}

#[test]
fn rename_and_replacement_cannot_take_over_project_history() -> Result<()> {
    let f = Registry::new()?;
    f.spaces()?;
    let root = f.0.path();
    let db = f.db()?;
    let key = || {
        db.query_row("SELECT identity FROM spaces WHERE name='one'", [], |r| {
            r.get::<_, String>(0)
        })
    };
    let original = key()?;
    f.git(".", &["clone", "-q", "one", "copy"])?;
    let move_to = |path, error| f.invoke(&["space", "move", "a/one", path], error);
    move_to("copy", Some("copy"))?;
    fs::rename(root.join("one"), root.join("new"))?;
    let show = || f.run(&["space", "show", "a/one"]);
    assert_eq!(show()?["folder_state"], "missing");
    assert!(show()?["message"].as_str().unwrap().contains("space move"));
    let resolve = [
        "resolve",
        "--workspace",
        "a",
        "--project",
        "one",
        "--environment",
        "local",
    ];
    f.invoke(&resolve, Some("space move"))?;
    let alias = [
        "resolve",
        "--workspace",
        "alias",
        "--project",
        ".",
        "--environment",
        "local",
    ];
    let point_alias = |folder: &str| {
        fs::write(root.join("factory.json"),json!({
        "version":1,"state_dir":"state","workspaces":{"alias":{"root":folder,"source":"git","environments":{"local":{}}}}
    }).to_string())
    };
    point_alias("new")?;
    f.invoke(&alias, Some("space move a/one"))?;
    f.invoke(
        &["solution", "--root", "new", "list"],
        Some("space move a/one"),
    )?;
    f.checkout("replacement")?;
    fs::rename(root.join("replacement"), root.join("one"))?;
    assert_eq!(show()?["folder_state"], "other_repository");
    f.invoke(&resolve, Some("another repository"))?;
    f.invoke(
        &["solution", "--root", "one", "list"],
        Some("another repository"),
    )?;
    f.checkout("different")?;
    move_to("different", Some("repository"))?;
    move_to("new", None)?;
    assert_eq!(key()?, original);
    point_alias("one")?;
    f.invoke(&alias, Some("add this folder as its own space"))?;
    f.invoke(
        &["solution", "--root", "one", "list"],
        Some("add this folder as its own space"),
    )?;
    point_alias("new")?;
    assert_eq!(
        f.run(&resolve)?["project_root"],
        json!(root.join("new").canonicalize()?)
    );
    f.run(&[
        "space",
        "add",
        "one",
        "--workspace",
        "a",
        "--name",
        "replacement",
        "--no-tracker",
    ])?;
    assert_ne!(
        db.query_row(
            "SELECT identity FROM spaces WHERE name='replacement'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        original
    );
    f.invoke(
        &["space", "remove", "a/one"],
        Some("--forget-moved-history"),
    )?;
    f.run(&["space", "remove", "a/one", "--forget-moved-history"])?;
    assert!(root.join("new/.git").exists());
    assert_eq!(f.run(&["audit", "verify"])?["state"], "intact");
    Ok(())
}

#[test]
fn configured_targets_are_linked_once_and_checked_after_config_changes() -> Result<()> {
    let f = Registry::new()?;
    let root = f.0.path();
    f.checkout("one/left")?;
    f.checkout("one/right")?;
    f.checkout("other")?;
    let configure = |path: &str| {
        fs::write(
            root.join("factory.json"),
            json!({"version":1,"state_dir":"state",
        "workspaces":{"configured":{"root":path,"source":"git","environments":{"test":{}}}}})
            .to_string(),
        )
    };
    configure("one")?;
    f.run(&["workspace", "add", "configured", "--own"])?;
    f.invoke(
        &[
            "space",
            "add",
            "other",
            "--workspace",
            "configured",
            "--no-tracker",
        ],
        Some("Choose another workspace name"),
    )?;
    for name in ["a", "b"] {
        f.run(&["workspace", "add", name, "--own"])?;
    }
    for (folder, group) in [("one/left", "a"), ("one/right", "b")] {
        f.run(&["space", "add", folder, "--workspace", group, "--no-tracker"])?;
    }
    assert_eq!(
        f.run(&["space", "show", "a/left"])?["target"],
        json!({"workspace":"configured","project":"left"})
    );
    assert_eq!(
        f.run(&["space", "show", "b/right"])?["target"],
        json!({"workspace":"b","project":"right"})
    );
    let resolve = [
        "resolve",
        "--workspace",
        "configured",
        "--project",
        "left",
        "--environment",
        "test",
    ];
    assert_eq!(
        f.run(&resolve)?["project_root"],
        json!(root.join("one/left").canonicalize()?)
    );
    configure("other")?;
    f.checkout("other/left")?;
    f.invoke(&resolve, Some("space move"))?;
    Ok(())
}

#[test]
fn links_are_replaceable_and_registry_changes_require_protected_history() -> Result<()> {
    let f = Registry::new()?;
    f.spaces()?;
    f.checkout("two")?;
    f.run(&["space", "add", "two", "--workspace", "a", "--no-tracker"])?;
    let connect = [
        "space",
        "connect",
        "a/one",
        "a/two",
        "--reason",
        "calls service",
        "--share-memory",
    ];
    assert_eq!(f.run(&connect)?, f.run(&["workspace", "show", "a"])?);
    let links =
        || -> Result<Value> { Ok(f.run(&["workspace", "show", "a"])?["connections"].clone()) };
    assert_eq!(links()?[0]["shares_memory"], true);
    f.run(&[
        "space",
        "connect",
        "a/one",
        "a/two",
        "--reason",
        "reads schema",
    ])?;
    assert_eq!(links()?[0]["shares_memory"], false);
    assert_eq!(links()?[0]["reason"], "reads schema");
    f.invoke(
        &[
            "space",
            "connect",
            "a/one",
            "a/two",
            "--reason",
            "two\nlines",
        ],
        Some("one nonempty line"),
    )?;
    let db = f.db()?;
    db.execute_batch("CREATE TRIGGER reject_change BEFORE INSERT ON history_entries WHEN new.action='space-disconnect'
        BEGIN SELECT RAISE(ABORT,'history unavailable'); END;")?;
    let disconnect = ["space", "disconnect", "a/one", "a/two"];
    f.invoke(&disconnect, Some("history unavailable"))?;
    assert_eq!(links()?[0]["reason"], "reads schema");
    db.execute_batch("DROP TRIGGER reject_change")?;
    f.run(&disconnect)?;
    assert_eq!(links()?, json!([]));
    assert_eq!(f.run(&["audit", "verify"])?["state"], "intact");
    Ok(())
}

#[test]
fn a_tracker_cannot_be_reused_across_clients_even_by_alias() -> Result<()> {
    let f = Registry::new()?;
    f.checkout("two")?;
    let root = f.0.path().canonicalize()?;
    fs::create_dir(root.join("issues"))?;
    fs::write(
        root.join("trackers"),
        format!(
            "* first   {}/issues\n  alias   {}/issues\n",
            root.display(),
            root.display()
        ),
    )?;
    for name in ["a", "b"] {
        f.run(&["workspace", "add", name, "--own"])?;
    }
    f.run(&[
        "space",
        "add",
        "one",
        "--workspace",
        "a",
        "--tracker",
        "first",
    ])?;
    f.invoke(
        &[
            "space",
            "add",
            "two",
            "--workspace",
            "b",
            "--tracker",
            "alias",
        ],
        Some("tracker belongs"),
    )?;
    f.invoke(
        &[
            "space",
            "add",
            "two",
            "--workspace",
            "b",
            "--tracker",
            "unknown",
        ],
        Some("--tracker"),
    )?;
    Ok(())
}

#[test]
fn changes_return_the_registered_objects_and_name_conflicts() -> Result<()> {
    let f = Registry::new()?;
    let add = ["workspace", "add", "a", "--own"];
    assert_eq!(f.run(&add)?, f.run(&["workspace", "show", "a"])?);
    f.invoke(&add, Some("Workspace a already exists"))?;
    f.invoke(
        &["workspace", "add", "b", "--client", &"é".repeat(151)],
        Some("300 bytes"),
    )?;
    let space = ["space", "add", "one", "--workspace", "a", "--no-tracker"];
    let show = ["space", "show", "a/one"];
    assert_eq!(f.run(&space)?, f.run(&show)?);
    f.checkout("two")?;
    f.invoke(
        &[
            "space",
            "add",
            "two",
            "--workspace",
            "a",
            "--name",
            "one",
            "--no-tracker",
        ],
        Some("Space a/one already exists"),
    )?;
    f.invoke(
        &[
            "space",
            "connect",
            "a/one",
            "a/missing",
            "--reason",
            "uses data",
        ],
        Some("Space a/missing does not exist"),
    )?;
    let root = f.0.path();
    fs::rename(root.join("one"), root.join("renamed"))?;
    assert_eq!(
        f.run(&["space", "move", "a/one", "renamed"])?,
        f.run(&show)?
    );
    fs::rename(root.join("renamed/.git"), root.join("saved"))?;
    assert!(
        f.run(&show)?["message"]
            .as_str()
            .unwrap()
            .contains("no longer a Git checkout")
    );
    let resolve = [
        "resolve",
        "--workspace",
        "a",
        "--project",
        "one",
        "--environment",
        "local",
    ];
    f.invoke(&resolve, Some("no longer a Git checkout"))?;
    fs::create_dir(root.join("renamed/.git"))?;
    assert_eq!(f.run(&show)?["folder_state"], "unchecked");
    f.invoke(&resolve, Some("Git could not check"))?;
    Ok(())
}

#[test]
fn a_renamed_parent_moves_both_projects_and_their_shared_tracker() -> Result<()> {
    let f = Registry::new()?;
    let root = f.0.path().canonicalize()?;
    f.checkout("group/left")?;
    f.checkout("group/right")?;
    fs::create_dir(root.join("group/issues"))?;
    fs::write(root.join("group/metaphor.yaml"), "")?;
    fs::write(
        root.join("group/projects.json"),
        json!({"version":1,"data":{"projects":[
        {"name":"left","path":"left"},{"name":"right","path":"right"}]}})
        .to_string(),
    )?;
    let point = |name: &str| {
        fs::write(
            root.join("trackers"),
            format!("* shared  {}/{name}/issues\n", root.display()),
        )
    };
    point("group")?;
    f.run(&["workspace", "add", "a", "--own"])?;
    for name in ["left", "right"] {
        assert_eq!(
            f.run(&["space", "add", &format!("group/{name}"), "--workspace", "a"])?["tracker"],
            "shared"
        );
    }
    fs::rename(root.join("group"), root.join("renamed"))?;
    point("renamed")?;
    for name in ["left", "right"] {
        f.run(&[
            "space",
            "move",
            &format!("a/{name}"),
            &format!("renamed/{name}"),
        ])?;
    }
    assert_eq!(
        f.db()?.query_row(
            "SELECT count(*) FROM spaces WHERE tracker='shared' AND tracker_path=?1",
            [root.join("renamed/issues").to_str().unwrap()],
            |r| r.get::<_, u32>(0)
        )?,
        2
    );
    Ok(())
}

#[test]
fn sign_ins_are_explicit_and_removal_leaves_files_alone() -> Result<()> {
    let f = Registry::new()?;
    f.spaces()?;
    for (name, group) in [("two", "a"), ("three", "a"), ("four", "b")] {
        f.checkout(name)?;
        f.run(&["space", "add", name, "--workspace", group, "--no-tracker"])?;
    }
    let show = |key| f.run(&["space", "show", key]);
    assert_eq!(show("b/four")?["sign_in"]["source"], "refused");
    let set = |key, arg| f.run(&["space", "sign-in", key, arg]);
    set("b/four", "--machine")?;
    f.invoke(
        &["space", "sign-in", "a/two", "--machine"],
        Some("workspace"),
    )?;
    let dir = private_folder()?;
    let path = dir.path().canonicalize()?;
    let name = path.to_str().unwrap();
    let marker = path.join("marker");
    fs::write(&marker, "keep")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    f.invoke(&["space", "sign-in", "a/two", name], Some("private"))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    let link = f.0.path().join("alias");
    std::os::unix::fs::symlink(&path, &link)?;
    f.invoke(
        &["space", "sign-in", "a/two", link.to_str().unwrap()],
        Some("private"),
    )?;
    let missing = path.join("missing");
    f.invoke(
        &["space", "sign-in", "a/two", missing.to_str().unwrap()],
        Some("Missing"),
    )?;
    let machine = f.0.path().canonicalize()?.join(".codex");
    fs::create_dir(&machine)?;
    fs::set_permissions(&machine, fs::Permissions::from_mode(0o700))?;
    let unsafe_home = if machine.starts_with(Path::new("/tmp").canonicalize()?) {
        "/tmp"
    } else {
        "machine"
    };
    f.invoke(
        &["space", "sign-in", "a/two", machine.to_str().unwrap()],
        Some(unsafe_home),
    )?;
    set("a/two", name)?;
    assert_eq!(show("a/two")?["sign_in"]["source"], "own");
    f.invoke(&["space", "sign-in", "a/one", name], Some("overlap"))?;
    let child = tempfile::tempdir_in(&path)?;
    fs::set_permissions(child.path(), fs::Permissions::from_mode(0o700))?;
    f.invoke(
        &["space", "sign-in", "a/one", child.path().to_str().unwrap()],
        Some("overlap"),
    )?;
    let share = |from, to, error| {
        f.invoke(
            &[
                "space",
                "connect",
                from,
                to,
                "--reason",
                "uses API",
                "--share-sign-in",
            ],
            error,
        )
    };
    let link_details = share("a/one", "a/two", None)?;
    assert!(
        link_details["sign_in_setup"]["commands"][1]
            .as_str()
            .unwrap()
            .contains(name)
    );
    assert!(
        link_details["sign_in_setup"]["warning"]
            .as_str()
            .unwrap()
            .contains("less")
    );
    assert_eq!(show("a/one")?["sign_in"]["source"], "shared");
    assert_eq!(show("a/two")?["sign_in"]["also_used_by"], json!(["a/one"]));
    share("a/three", "a/one", Some("own"))?;
    share("a/one", "a/three", Some("sharing"))?;
    f.invoke(&["space", "remove", "a/two"], Some("a/one"))?;
    let cleared = set("a/two", "--clear")?;
    let current = show("a/two")?;
    assert_eq!(cleared["source"], "refused");
    assert_eq!(cleared["message"], current["sign_in"]["message"]);
    assert!(marker.exists());
    assert_eq!(show("a/one")?["sign_in"]["source"], "refused");
    set("a/two", name)?;
    f.run(&["space", "disconnect", "a/one", "a/two"])?;
    let removed = f.run(&["space", "remove", "a/two"])?;
    let retained = removed["retained"].as_str().unwrap();
    assert!(retained.contains(name) && retained.contains("machine sign-in"));
    assert!(marker.exists());
    Ok(())
}

fn private_folder() -> Result<tempfile::TempDir> {
    let dir = if cfg!(target_os = "macos") {
        tempfile::tempdir()?
    } else {
        tempfile::tempdir_in("/var/tmp")?
    };
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

#[test]
fn a_disconnected_space_needs_a_choice_until_the_last_selection_is_cleared() -> Result<()> {
    let f = Registry::new()?;
    f.spaces()?;
    f.checkout("two")?;
    f.run(&["space", "add", "two", "--workspace", "a", "--no-tracker"])?;
    let source = || f.run(&["space", "show", "a/one"]);
    assert_eq!(source()?["sign_in"]["source"], "machine");
    f.run(&["space", "sign-in", "a/two", "--machine"])?;
    assert_eq!(source()?["sign_in"]["source"], "refused");
    f.run(&[
        "space",
        "connect",
        "a/one",
        "a/two",
        "--reason",
        "uses API",
        "--share-sign-in",
    ])?;
    assert_eq!(source()?["sign_in"]["source"], "shared");
    f.invoke(&["space", "remove", "a/two"], Some("disconnect"))?;
    f.run(&["space", "disconnect", "a/one", "a/two"])?;
    assert_eq!(source()?["sign_in"]["source"], "refused");
    let cleared = f.run(&["space", "sign-in", "a/two", "--clear"])?;
    assert_eq!(cleared["source"], "machine");
    assert_eq!(cleared["message"], source()?["sign_in"]["message"]);
    f.run(&["space", "sign-in", "a/two", "--machine"])?;
    let removed = f.run(&["space", "remove", "a/two"])?;
    assert!(
        removed["retained"]
            .as_str()
            .unwrap()
            .contains("machine sign-in")
    );
    Ok(())
}
