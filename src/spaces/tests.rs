use super::*;
use crate::store::{HOTFIX_VERSION, SCHEMA_VERSION, schema_version};

fn view_for(store: &Store) -> Result<Overview> {
    overview(
        Some(store),
        Sources {
            settings: None,
            limits: &store.limits,
            providers: &crate::registry::Registry::default(),
        },
    )
}

#[test]
fn migration_keeps_runs_and_assignment_requires_unanimous_evidence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("factory.sqlite3");
    {
        let store = Store::open_for_write(&path)?;
        store.connection.execute_batch(
            "DROP TABLE space_connections; DROP TABLE spaces; DROP TABLE client_workspaces;
            INSERT INTO runs VALUES(1,'test',1,'registered');",
        )?;
        store
            .connection
            .pragma_update(None, "user_version", HOTFIX_VERSION)?;
    }
    let store = Store::open_for_write(&path)?;
    let db = &store.connection;
    assert_eq!(schema_version(db)?, SCHEMA_VERSION);
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0),('b',NULL,0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('a','one','w','p','/one','first',0),('b','two','w2','p','/two','second',0);
        INSERT INTO queue_entries(run_id,issue_id,request,dispatched) VALUES(1,'test','{}',1);",
    )?;
    let id = crate::run::RunId::new(1)?;
    let owner = || -> Result<Option<String>> { Ok(overview::assignments(db)?[0].identity.clone()) };
    assert_eq!(owner()?, None);
    db.execute("UPDATE queue_entries SET request=json_object('spec',json_object('target',json_object('workspace','w','project','p')))",[])?;
    assert_eq!(owner()?.as_deref(), Some("first"));
    db.execute_batch(
        "INSERT INTO attempts(id,run_id,status) VALUES(1,1,'failed'),(2,1,'failed');
        INSERT INTO attempt_usage(attempt_id,project) VALUES(1,'first'),(2,'first');",
    )?;
    assert_eq!(owner()?.as_deref(), Some("first"));
    db.execute(
        "UPDATE attempt_usage SET project='second' WHERE attempt_id=1",
        [],
    )?;
    assert_eq!(owner()?, None);
    assert!(Account::for_run(&store, id).is_err());
    db.execute("UPDATE attempt_usage SET project='second'", [])?;
    assert_eq!(owner()?, None);
    assert!(Account::for_run(&store, id).is_err());
    db.execute("UPDATE queue_entries SET request='{}'", [])?;
    assert_eq!(owner()?.as_deref(), Some("second"));
    db.execute("UPDATE attempt_usage SET project='unknown'", [])?;
    assert!(Account::for_run(&store, id)?.folder().is_none());
    assert_eq!(owner()?, None);
    Ok(())
}

#[test]
fn dispatched_runs_need_a_live_lease() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
    store.connection.execute_batch(
        "INSERT INTO runs VALUES(1,'test',1,'registered');
        INSERT INTO queue_entries(run_id,issue_id,request,dispatched) VALUES(1,'test','{}',1);",
    )?;
    let count = || -> Result<_> { Ok(view_for(&store)?.unassigned.runs_moving) };
    let lease = store.lock_workflow(crate::run::RunId::new(1)?)?;
    assert_eq!(count()?, Some(1));
    drop(lease);
    assert_eq!(count()?, Some(0));
    Ok(())
}

#[test]
fn decisions_follow_spaces_and_held_runs_block_removal() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
    store.connection.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0),('b','Example',0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('a','one','w','one','/one','first',0),('a','two','w','two','/two','second',0),
              ('b','three','w','three','/three','third',0);
        INSERT INTO runs VALUES(1,'test',1,'awaiting_approval'),(2,'test',2,'awaiting_approval'),
        (3,'test',3,'awaiting_approval'),(4,'test',4,'awaiting_approval'),(5,'test',5,'checking');
        INSERT INTO run_controls(run_id,workspace,project) VALUES(1,'w','one'),(2,'w','two'),
            (3,'w','three'),(5,'w','one');",
    )?;
    let lease = store.lock_workflow(crate::run::RunId::new(5)?)?;
    let view = view_for(&store)?;
    assert_eq!(view.workspaces[0].counts.runs_moving, Some(1));
    assert_eq!(view.workspaces[0].counts.decisions_waiting, Some(2));
    assert_eq!(view.workspaces[1].counts.decisions_waiting, Some(1));
    assert_eq!(view.unassigned.decisions_waiting, Some(1));
    assert!(
        remove(&store, "a/one", true, "operator")
            .unwrap_err()
            .to_string()
            .contains('5')
    );
    drop(lease);
    let _waiting = store.lock_workflow(crate::run::RunId::new(1)?)?;
    assert!(
        remove(&store, "a/one", true, "operator")
            .unwrap_err()
            .to_string()
            .contains('1')
    );
    assert_eq!(view_for(&store)?.workspaces[0].counts.runs_moving, Some(0));
    Ok(())
}

#[test]
fn spend_follows_whole_runs_and_reconciles_with_the_local_day() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0),('b',NULL,0);
        INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
        VALUES('a','one','w','one','/one','first',0),('a','two','w','two','/two','second',0),
              ('b','three','w','three','/three','third',0);
        INSERT INTO runs VALUES(1,'test',1,'failed'),(2,'test',2,'failed'),(3,'test',3,'failed'),(4,'test',4,'failed');
        INSERT INTO run_controls(run_id,workspace,project) VALUES(4,'w','two');
        INSERT INTO attempts(id,run_id,status) VALUES(1,1,'failed'),(2,2,'running'),(3,3,'failed'),
             (4,4,'failed'),(5,1,'not_started'),(6,4,'failed');
        INSERT INTO attempts(id,run_id,status,started_at) VALUES(7,1,'failed',datetime('now','-2 days'));
        UPDATE attempts SET finished_at=datetime(started_at,'+10 seconds') WHERE status='failed';
        INSERT INTO attempt_usage(attempt_id,project,cost_usd) VALUES
            (1,'first',0.25),(2,'second',NULL),(3,'third',0.5),(4,'first',1.0),(7,'first',2.0);
        INSERT INTO attempt_models VALUES(1,'writer','v','unknown','unknown','unknown','v');
        INSERT INTO provider_waits(provider,since,selection,next_check,seconds) VALUES('claude',0,'{}',0,1);
        INSERT INTO provider_wait_checks(provider,started_at,finished_at,cost_usd)
            VALUES('claude',unixepoch(),unixepoch(),5.0);"
    )?;
    let providers = serde_json::from_value(
        json!([{"id":"writer","adapter":"codex","roles":["implement"],
        "limits":{"project":{"attempts":2,"tokens":100,"wall_seconds":30}}}]),
    )?;
    let limits = serde_json::from_value(json!({"project":{"cost_usd":10.0,"sessions":2}}))?;
    let sources = Sources {
        settings: None,
        limits: &limits,
        providers: &providers,
    };
    let view = serde_json::to_value(overview(Some(&store), sources)?)?;
    let report = crate::spend::report(Some(&store), None, None, &limits, &providers)?;
    let first = &view["workspaces"][0];
    assert!(first.get("workspace_limits").is_none());
    assert_eq!(
        view["separation"]["cost"],
        "counted_per_space_account_shared"
    );
    assert_eq!(
        first["spend_today"],
        json!({"day":report["period"]["value"],"calls":2,"calls_without_cost":1,"cost_usd":0.25})
    );
    assert_eq!(first["spaces"][1]["spend_today"]["cost_usd"], Value::Null);
    assert_eq!(view["unassigned"]["spend_today"]["calls"], 2);
    let totals = || {
        view["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .chain([&view["unassigned"]])
            .map(|group| &group["spend_today"])
    };
    for (field, key) in [
        ("calls", "attempts"),
        ("calls_without_cost", "without_cost"),
    ] {
        assert_eq!(
            totals()
                .map(|row| row[field].as_u64().unwrap())
                .sum::<u64>(),
            report["total"][key]
        );
    }
    assert_eq!(
        json!(
            totals()
                .filter_map(|row| row["cost_usd"].as_f64())
                .sum::<f64>()
        ),
        report["total"]["cost_usd"]
    );
    let caps = &first["limits"];
    assert_eq!(caps["cost_usd"]["used"], json!(3.25));
    assert_eq!(caps["cost_usd"]["limit"], json!(20.0));
    assert_eq!(caps["cost_usd"]["complete"], false);
    assert!(caps["attempts"].is_null());
    assert_eq!(caps["sessions"]["limit"], 4);
    assert_eq!(caps["sessions"]["used"], 1);
    let writer = &caps["providers"][0];
    assert_eq!(writer["provider"], "writer");
    assert_eq!(writer["attempts"]["limit"], 4);
    assert_eq!(writer["attempts"]["used"], 1);
    assert_eq!(writer["wall_seconds"]["limit"], 60);
    assert_eq!(writer["wall_seconds"]["used"], 10);
    assert_eq!(writer["tokens"]["complete"], false);
    assert_eq!(writer["tokens"]["used"], Value::Null);
    Ok(())
}

#[test]
fn sign_in_upgrade_preserves_spaces_and_memory_links() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("factory.sqlite3");
    let columns = |db: &Connection| -> rusqlite::Result<Vec<String>> {
        db.prepare("SELECT name FROM pragma_table_info('spaces') UNION ALL SELECT name FROM pragma_table_info('space_connections')")?
            .query_map([], |row| row.get(0))?.collect()
    };
    let fresh = {
        let store = Store::open_for_write(&path)?;
        let db = &store.connection;
        let names = columns(db)?;
        db.execute_batch(
            "DROP TABLE space_connections; DROP TABLE spaces; DROP TABLE client_workspaces;",
        )?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.execute_batch(
            "INSERT INTO client_workspaces VALUES('a',NULL,0);
          INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
          VALUES('a','one','a','one','/one','first',0),('a','two','a','two','/two','second',0);
          INSERT INTO space_connections VALUES('a','one','two','uses API',1,0);",
        )?;
        db.pragma_update(None, "user_version", SPACES_VERSION)?;
        names
    };
    {
        let store = read(&path)?.unwrap();
        assert_eq!(
            view_for(&store)?.workspaces[0].spaces[0].sign_in.source,
            "machine"
        );
        assert_eq!(registrations(Some(&store))?.len(), 2);
        assert_eq!(private_files(root.path(), None)?, Vec::<PathBuf>::new());
        assert!(Account::for_space(&store, "a/one")?.folder().is_none());
        assert_eq!(schema_version(&store.connection)?, SPACES_VERSION);
    }
    let store = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&store.connection)?, SCHEMA_VERSION);
    assert_eq!(columns(&store.connection)?, fresh);
    let group = &view_for(&store)?.workspaces[0];
    assert_eq!(group.spaces.len(), 2);
    assert!(group.connections[0].shares_memory);
    assert!(!group.connections[0].shares_sign_in);
    assert!(group.spaces.iter().all(|s| s.sign_in.folder.is_none()));
    Ok(())
}

#[test]
fn only_active_runs_block_sign_in_repair() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
    store.connection.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0);
      INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
      VALUES('a','one','w','one','/one','first',0);
      INSERT INTO runs VALUES(1,'test',1,'registered');
      INSERT INTO queue_entries(run_id,issue_id,request,dispatched)
      VALUES(1,'test','{\"spec\":{\"target\":{\"workspace\":\"w\",\"project\":\"one\"}}}',0);",
    )?;
    set_sign_in(&store, "a/one", Some("machine"), "operator")?;
    set_sign_in(&store, "a/one", None, "operator")?;
    store
        .connection
        .execute("UPDATE queue_entries SET dispatched=1", [])?;
    let _lease = store.lock_workflow(crate::run::RunId::new(1)?)?;
    assert!(set_sign_in(&store, "a/one", Some("machine"), "operator").is_err());
    Ok(())
}

// Run metadata checks with no inherited provider homes, even under a parallel test harness.
fn temporary_home(check: fn() -> Result<()>) -> Result<()> {
    let thread = std::thread::current();
    let name = thread.name().context("expected a named test")?;
    if std::env::var("FACTORY_HOME_TEST").as_deref() == Ok(name) {
        return check();
    }
    let home = tempfile::tempdir()?;
    let result = std::process::Command::new(std::env::current_exe()?)
        .env_clear()
        .env("FACTORY_HOME_TEST", name)
        .env("HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", home.path())
        .args(["--exact", name])
        .output()?;
    let log = String::from_utf8_lossy(&result.stdout);
    ensure!(
        result.status.success() && log.contains("1 passed"),
        "{log} {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

#[test]
fn github_requires_a_private_regular_file_before_invoking_gh() -> Result<()> {
    temporary_home(check_github_files)
}

fn check_github_files() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("factory.sqlite3"))?;
    store.connection.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0);
      INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
      VALUES('a','one','w','one','/one','first',0);",
    )?;
    let dir = if cfg!(target_os = "macos") {
        tempfile::tempdir()?
    } else {
        tempfile::tempdir_in("/var/tmp")?
    };
    let path = dir.path().canonicalize()?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    set_sign_in(&store, "a/one", path.to_str(), "operator")?;
    let account = Account::for_space(&store, "a/one")?;
    assert!(account.github_home().is_err());
    let git_dir = root.path().join(".git");
    std::fs::create_dir_all(git_dir.join("refs"))?;
    std::fs::create_dir(git_dir.join("objects"))?;
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n")?;
    account.git_remote(root.path(), "/local/repo")?;
    std::fs::write(
        git_dir.join("config"),
        "[url \"ssh://example.invalid/\"]\n insteadOf = /local/\n",
    )?;
    assert!(account.git_remote(root.path(), "/local/repo").is_err());
    let gh = path.join("gh");
    std::fs::create_dir(&gh)?;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700))?;
    let file = gh.join("hosts.yml");
    symlink(root.path(), &file)?;
    assert!(account.github_home().is_err());
    std::fs::remove_file(&file)?;
    std::fs::write(&file, "synthetic")?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;
    assert!(account.github_home().is_err());
    Ok(())
}

#[test]
fn pauses_follow_the_folder_and_clearing_releases_held_runs() -> Result<()> {
    temporary_home(check_folder_waits)
}

fn check_folder_waits() -> Result<()> {
    use crate::{
        provider::Adapter,
        run::{RunStatus, TaskRef},
    };
    use std::os::unix::fs::PermissionsExt;
    let dir = if cfg!(target_os = "macos") {
        tempfile::tempdir()?
    } else {
        tempfile::tempdir_in("/var/tmp")?
    };
    let root = dir.path().canonicalize()?;
    let store = Store::open_for_write(&root.join("state/factory.sqlite3"))?;
    let db = &store.connection;
    db.execute_batch(
        "INSERT INTO client_workspaces VALUES('a',NULL,0);
      INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
      VALUES('a','one','w','one','/one','first',0),('a','two','w','two','/two','second',0),
            ('a','three','w','three','/three','third',0);",
    )?;
    let registry = crate::registry::Registry::default();
    let entry = &registry.entries()[0];
    let resolve = |key| Account::for_space(&store, key);
    assert_eq!(entry.install(&resolve("a/one")?).account(), "codex");
    for name in ["one", "two"] {
        let path = root.join(name);
        std::fs::create_dir(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        set_sign_in(&store, &format!("a/{name}"), path.to_str(), "operator")?;
    }
    connect(
        &store,
        "a/three",
        "a/one",
        Terms {
            reason: Some("uses API"),
            share_sign_in: true,
            ..Terms::default()
        },
        "operator",
    )?;
    let mut definition: Value = serde_json::from_str(include_str!("../../docs/opencode.json"))?;
    definition["executable"] = json!(root.join("absent-cli"));
    let generic: crate::registry::Entry = serde_json::from_value(definition)?;
    let account = resolve("a/one")?;
    assert!(
        account
            .check_pair(
                [&generic, &generic],
                false,
                &std::sync::atomic::AtomicBool::new(false)
            )
            .is_err()
    );
    let first = entry.install(&account);
    let second = entry.install(&resolve("a/two")?);
    let third = entry.install(&resolve("a/three")?);
    let key = first.account();
    assert_eq!(key, third.account());
    assert_ne!(key, second.account());
    assert_eq!(
        Account::from_key(&store, key)?.folder(),
        Some(root.join("one").as_path())
    );
    assert!(Account::from_key(&store, "codex")?.folder().is_none());
    let id = store
        .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
        .id;
    store.enqueue_run(
        id,
        "sample",
        r#"{"spec":{"target":{"workspace":"w","project":"one"}}}"#,
    )?;
    store.dispatch_queued(id)?;
    db.execute(
        "INSERT INTO provider_waits(provider,since,selection,next_check,seconds)
        VALUES(?1,10,'{}',0,60)",
        [key],
    )?;
    store.hold_for_provider(id, key, "limited")?;
    assert!(store.check_pause(third.account(), 0).is_err());
    store.check_pause(second.account(), 0)?;
    set_sign_in(&store, "a/one", None, "operator")?;
    store.release_waits()?;
    assert!(matches!(store.run(id)?.status, RunStatus::Registered));
    assert!(Account::from_key(&store, key).is_err());
    Ok(())
}

#[test]
fn login_prepares_only_the_requested_private_directories() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};
    let temp = tempfile::tempdir()?;
    for (program, expected) in [
        ("codex", &["codex"][..]),
        ("claude", &["claude", "anthropic"][..]),
        ("gh", &["gh"][..]),
    ] {
        let root = temp.path().join(format!("owner's files {program}"));
        fs::create_dir(&root)?;
        let command = sign_in::login(root.to_str().unwrap(), program);
        let (mkdir, _) = command
            .split_once(" && env ")
            .context("missing setup step")?;
        assert!(
            Command::new("/bin/sh")
                .env_clear()
                .env("HOME", temp.path())
                .env("PATH", "/bin:/usr/bin")
                .args(["-c", mkdir])
                .status()?
                .success()
        );
        for name in ["codex", "claude", "anthropic", "gh"] {
            let path = root.join(name);
            if expected.contains(&name) {
                let meta = path.symlink_metadata()?;
                assert!(meta.is_dir());
                assert_eq!(meta.permissions().mode() & 0o777, 0o700);
            } else {
                assert!(!path.try_exists()?);
            }
        }
    }
    Ok(())
}

#[test]
fn contract_upgrade_keeps_existing_connections_and_reads_do_not_migrate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    assert!(read(&path)?.is_none());
    assert_eq!(warnings(None, false)?.len(), 0);
    assert!(!path.exists());
    {
        let store = Store::open_for_write(&path)?;
        store.connection.execute_batch(
            "DROP TABLE contract_warnings; DROP TABLE contract_checks;
             ALTER TABLE space_connections DROP COLUMN contracts;
             INSERT INTO client_workspaces VALUES('a',NULL,0);
             INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
             VALUES('a','one','a','one','/one','first',0),('a','two','a','two','/two','second',0);
             INSERT INTO space_connections VALUES('a','one','two','reads data',1,0,0);")?;
        store
            .connection
            .pragma_update(None, "user_version", crate::store::SIGN_INS_VERSION)?;
    }
    {
        let store = read(&path)?.unwrap();
        assert_eq!(warnings(Some(&store), true)?.len(), 0);
        let group = &view_for(&store)?.workspaces[0];
        assert_eq!(group.contract_warnings.len(), 0);
        assert_eq!(group.connections[0].contracts.len(), 0);
        assert_eq!(
            schema_version(&store.connection)?,
            crate::store::SIGN_INS_VERSION
        );
    }
    let store = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&store.connection)?, SCHEMA_VERSION);
    let link = &view_for(&store)?.workspaces[0].connections[0];
    assert!(link.shares_memory);
    assert_eq!(link.reason, "reads data");
    assert_eq!(link.contracts.len(), 0);
    Ok(())
}

#[test]
fn contracts_parse_git_names_before_cleaning_and_match_whole_components() -> Result<()> {
    // git diff-tree -r -M --name-status -z BASE REVISION
    let raw = b"M\0api-old/x\0D\0api/gone\0R100\0outside\0api/in\0T\0api/link\0A\0api/new\nline\0R100\0api/out\0elsewhere\0";
    let paths = ["API".to_owned()];
    let (files, total) = contracts::matches(&contracts::parse(raw)?, &paths);
    assert_eq!(total, 5);
    assert_eq!(
        json!(files),
        json!([
            {"change":"deleted","old_path":null,"path":"api/gone"},
            {"change":"renamed","old_path":"outside","path":"api/in"},
            {"change":"changed","old_path":null,"path":"api/link"},
            {"change":"added","old_path":null,"path":"api/newline"},
            {"change":"renamed","old_path":"api/out","path":"elsewhere"}
        ])
    );
    let bytes = contracts::parse(b"M\0api/\xff\0")?;
    assert_eq!(
        json!(contracts::matches(&bytes, &paths).0)[0]["path"],
        "api/\u{fffd}"
    );
    assert_eq!(contracts::parse(b"")?.len(), 0);
    assert!(contracts::parse(b"R100\0only\0").is_err());
    let many = b"M\0api/x\0".repeat(105);
    let (files, total) = contracts::matches(&contracts::parse(&many)?, &paths);
    assert_eq!(total, 105);
    assert_eq!(files.len(), 100);
    Ok(())
}

#[test]
fn contracts_reject_unsafe_names_and_excess_entries() {
    for path in [
        "/file",
        "..",
        "a/../b",
        ".",
        "a/./b",
        "",
        "a//b",
        "a/",
        "a\nb",
        "a\tb",
        &"a".repeat(301),
        &format!("sk-proj-{}", "Z".repeat(32)),
    ] {
        assert!(contracts::validate(&[path.to_owned()]).is_err());
    }
    let paths: Vec<_> = (0..51).map(|i| format!("file{i}")).collect();
    assert!(contracts::validate(&paths).is_err());
    assert_eq!(contracts::validate(&paths[..50]).unwrap().len(), 50);
}
