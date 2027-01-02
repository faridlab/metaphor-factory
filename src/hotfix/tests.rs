use super::*;
use crate::store::{RECOVERY_VERSION, SCHEMA_VERSION, schema_version};
use crate::workflow::weekly::deploy::tests::{fake, two_releases};

fn policy() -> Value {
    json!({"workflow":"bugfix.v1","bugfix":{"test_paths":["tests"],"gate":"regression"},
        "selection":"affected","change_size":{"limit":{"lines":200,"files":10}},
        "write_paths":["src","Cargo.toml","tests"],"dependency_review":{},
        "integration":{"target":"main"},"migrations":{"paths":["db/steps"]},
        "routing":{"sensitive_paths":["internal"]}})
}

#[test]
fn missing_policy_fields_name_the_refusal() -> Result<()> {
    let mut doc = policy();
    guard::Rules::read(&doc, "main")?;
    for key in [
        "bugfix",
        "selection",
        "change_size",
        "write_paths",
        "dependency_review",
        "integration",
    ] {
        let mut bad = doc.clone();
        bad[key] = Value::Null;
        assert!(
            guard::Rules::read(&bad, "main")
                .err()
                .unwrap()
                .to_string()
                .contains(key)
        );
    }
    for (key, value) in [("lines", 201), ("files", 11)] {
        let mut bad = doc.clone();
        bad["change_size"]["limit"][key] = json!(value);
        assert!(guard::Rules::read(&bad, "main").is_err());
        bad["change_size"]["limit"][key] = Value::Null;
        assert!(guard::Rules::read(&bad, "main").is_err());
    }
    for tier in ["economy", "balanced", "quality"] {
        let mut bad = doc.clone();
        bad["routing"][tier]["providers"]["allow_same_adapter"] = json!(true);
        assert!(guard::Rules::read(&bad, "main").is_err());
    }
    assert!(guard::Rules::read(&doc, "other").is_err());
    doc["write_paths"] = json!(["."]);
    assert!(guard::Rules::read(&doc, "main").is_err());
    Ok(())
}

#[test]
fn only_regular_edits_and_new_regressions() -> Result<()> {
    let rules = guard::Rules::read(&policy(), "main")?;
    for path in [
        "Cargo.lock",
        "package.json",
        "sub/Cargo.toml",
        "db/steps/one",
        "src/migration/x",
        "migrations/a",
        "src/a.SQL",
        "internal/a",
        "src/auth.rs",
        ".env",
        "src/config.rs",
        "Dockerfile",
        "Containerfile",
        ".github/workflows/jobs",
        "Jenkinsfile",
        "build.rs",
    ] {
        assert!(!rules.allowed(path, "100644", "100644", "M"), "{path}");
    }
    for (old, new, status) in [
        ("100644", "100755", "M"),
        ("120000", "120000", "M"),
        ("160000", "160000", "M"),
        ("100644", "000000", "D"),
        ("100644", "100644", "R100"),
        ("000000", "100644", "A"),
    ] {
        assert!(!rules.allowed("src/a", old, new, status));
    }
    assert!(rules.allowed("src/a", "100644", "100644", "M"));
    assert!(rules.allowed("tests/a", "000000", "100644", "A"));
    assert!(!rules.allowed("tests/a", "000000", "120000", "A"));
    assert!(rules.within(200, 10));
    assert!(!rules.within(201, 10));
    assert!(!rules.within(200, 11));
    Ok(())
}

#[test]
fn version_exception_does_not_move_dependencies() -> Result<()> {
    let source = "[package]\nname='app'\nversion='1.0.0'\n[dependencies]\nlib='^1.0.0'\n";
    let lock =
        "[[package]]\nname='lib'\nversion='1.0.0'\n[[package]]\nname='app'\nversion='1.0.0'\n";
    let version = guard::Version {
        file: "Cargo.toml".into(),
        pointer: "/package/version".into(),
        toml: true,
    };
    let before = version.parse(source)?;
    let check = |file, old, new: &str| version.accepts(&before, file, old, new, "1.0.0", "1.0.1");
    assert!(check(
        "Cargo.toml",
        source,
        &source.replacen("1.0.0", "1.0.1", 1)
    ));
    assert!(check(
        "Cargo.lock",
        lock,
        &lock.replace("app'\nversion='1.0.0", "app'\nversion='1.0.1")
    ));
    assert!(!check(
        "Cargo.lock",
        lock,
        &lock.replacen("1.0.0", "1.0.1", 1)
    ));
    assert!(!check("Cargo.lock", lock, &lock.replace("1.0.0", "1.0.1")));
    assert!(!check(
        "Cargo.toml",
        source,
        &source.replace("1.0.0", "1.0.1")
    ));
    assert!(!check(
        "Cargo.toml",
        source,
        &source.replace("^1.0.0", "^1.0.1")
    ));
    Ok(())
}

#[test]
fn upgrade_from_recovery_keeps_incidents() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    store.connection.execute_batch("DROP VIEW hotfix_runs; DROP TABLE hotfix_events; DROP TABLE hotfix_grants; DROP TABLE hotfixes;
        INSERT INTO incidents(target,production,tracker,marker,details,deployment) VALUES('demo',0,'demo','marker','{}','{}');")?;
    store
        .connection
        .pragma_update(None, "user_version", RECOVERY_VERSION)?;
    drop(store);
    let store = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&store.connection)?, SCHEMA_VERSION);
    assert_eq!(
        store
            .connection
            .query_row("SELECT count(*) FROM incidents", [], |r| r.get::<_, u32>(0))?,
        1
    );
    assert_eq!(store.hotfix_queue()?.len(), 0);
    Ok(())
}

#[test]
fn outage_requires_the_last_exact_update() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let target = fake(&root, "good")?;
    let observe = || -> Result<_> {
        let lock = deploy::recovery::Locked::open(&store, "sample", &target)
            .map_err(anyhow::Error::msg)?;
        lock.hotfix_base()
    };
    assert!(
        observe()
            .err()
            .unwrap()
            .to_string()
            .contains("no-deployment")
    );
    two_releases(&root, &target)?;
    let receipt = root.join("deployments/sample/current.json");
    let saved: Value = serde_json::from_slice(&fs::read(&receipt)?)?;
    for (phase, state, reason) in [
        ("started", "needs a decision", "pending"),
        ("restored", "restored", "restored"),
        ("proposed", "needs a decision", ""),
    ] {
        let mut view = saved.clone();
        view["record"]["phase"] = json!(phase);
        view["state"] = json!(state);
        view["digest"] = json!(digest(&serde_json::to_vec(&view["record"])?));
        if phase == "proposed" {
            view["command"] = json!(format!(
                "deploy back sample --digest {}",
                view["digest"].as_str().unwrap()
            ));
        }
        fs::write(&receipt, view.to_string())?;
        if reason.is_empty() {
            assert_eq!(observe()?.0, "1.2.0");
        } else {
            assert!(observe().err().unwrap().to_string().starts_with(reason));
        }
    }
    fs::write(receipt, saved.to_string())?;
    let state = root.join("state.json");
    let mut stack: Value = serde_json::from_slice(&fs::read(&state)?)?;
    stack["mode"] = json!("unhealthy");
    fs::write(&state, stack.to_string())?;
    assert_eq!(observe()?.0, "1.2.0");
    stack["mode"] = json!("mixed");
    fs::write(&state, stack.to_string())?;
    assert!(
        observe()
            .err()
            .unwrap()
            .to_string()
            .contains("different-versions")
    );
    stack["mode"] = json!("good");
    stack["history"]["attempts"][0]["started"] = json!(1);
    fs::write(&state, stack.to_string())?;
    assert!(
        observe()
            .err()
            .unwrap()
            .to_string()
            .contains("changed-outside")
    );
    Ok(())
}

#[test]
fn exit_zero_is_not_measured_recovery() {
    assert_eq!(stage::measurement(100, 100, None, 160, 60), "ineffective");
    assert_eq!(stage::measurement(100, 100, Some(99), 121, 60), "measuring");
    assert_eq!(stage::measurement(100, 100, Some(101), 200, 60), "restored");
}

#[test]
fn conflict_needs_paths_and_a_tree() -> Result<()> {
    assert!(containment::conflicts(1, "").is_err());
    let tree = "a".repeat(40);
    assert!(containment::conflicts(1, &format!("{tree}\0")).is_err());
    assert_eq!(
        containment::conflicts(1, &format!("{tree}\0src/a\0\0text"))?,
        ["src/a"]
    );
    Ok(())
}

pub(crate) fn seed(store: &Store, source: &Path, base: &str) -> Result<()> {
    let db = &store.connection;
    db.execute_batch("INSERT INTO incidents(target,production,tracker,marker,details,deployment)
        VALUES('sample',1,'demo','marker','{}','{}');
        INSERT INTO runs(tracker,issue,status) VALUES('demo',1,'registered'),('demo',2,'registered');
        INSERT INTO queue_entries(run_id,issue_id,request) VALUES(1,'first','{}'),(2,'second','{}');")?;
    let pins = json!({"version":{"file":"version.json","pointer":"/version","toml":false},
        "branch":"main","policy":"policy.json","confirm":60,"approval":60});
    db.execute("INSERT INTO hotfixes(run,incident,target,repository,source,base,running,patch,policy,task,settings)
        VALUES(2,1,'sample','demo',?1,?2,'1.1.0','1.1.1','policy','task',?3)",
        (source.to_str().unwrap(),base,pins.to_string()))?;
    Ok(())
}

#[test]
fn registration_is_atomic_and_replacements_keep_priority() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
    let db = &store.connection;
    let base = "a".repeat(40);
    {
        let _interrupted = history::immediate(db)?;
        seed(&store, dir.path(), &base)?;
    }
    assert_eq!(store.queued_requests()?.len(), 0);
    let tx = history::immediate(db)?;
    seed(&store, dir.path(), &base)?;
    tx.commit()?;
    let order = || -> Result<Vec<i64>> {
        Ok(store
            .queued_requests()?
            .iter()
            .map(|q| q.run.get())
            .collect())
    };
    assert_eq!(order()?, [2, 1]);
    db.execute_batch(
        "INSERT INTO runs(tracker,issue,status) VALUES('demo',2,'registered');
        INSERT INTO queue_entries(run_id,issue_id,request) VALUES(3,'second','{}');
        INSERT INTO run_coordination(run_id,issue_id,predecessor) VALUES(3,'second',2);",
    )?;
    assert_eq!(order()?, [3, 1]);
    assert_eq!(store.hotfix_root(RunId::new(3)?)?, Some(2));
    for (incident, target) in [(1, "another"), (2, "sample")] {
        db.execute("INSERT OR IGNORE INTO incidents(id,target,production,tracker,marker,details,deployment)
            VALUES(?1,'another',1,'demo','another','{}','{}')",[incident])?;
        assert!(db.execute("INSERT INTO hotfixes(run,incident,target,repository,source,base,running,patch,policy,task,settings)
            SELECT 1,?1,?2,repository,source,base,running,patch,policy,task,settings FROM hotfixes WHERE run=2",(incident,target)).is_err());
    }
    db.execute(
        "UPDATE queue_entries SET hold_reason='operator_paused' WHERE run_id=3",
        [],
    )?;
    assert_eq!(order()?, [1]);
    store.stop_queue("owner", false)?;
    assert!(store.queue_stopped()?);
    Ok(())
}

pub(crate) fn commit(root: &Path, message: &str) -> Result<String> {
    git::text(root, &["add", "."])?;
    git::text(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            message,
        ],
    )?;
    Ok(git::text(root, &["rev-parse", "HEAD"])?.trim().to_owned())
}

#[test]
fn ordinary_and_cancelled_releases_still_require_presence() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    git::text(&repo, &["init", "-qb", "main"])?;
    git::text(&repo, &["config", "user.name", "Fixture"])?;
    git::text(&repo, &["config", "user.email", "fixture@example.invalid"])?;
    fs::write(repo.join("answer"), "no")?;
    let base = commit(&repo, "base")?;
    git::text(&repo, &["switch", "-qc", "repair"])?;
    fs::write(repo.join("test"), "regression")?;
    commit(&repo, "regression")?;
    fs::write(repo.join("answer"), "yes")?;
    let revision = commit(&repo, "fix")?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let db = &store.connection;
    seed(&store, &repo, &base)?;
    db.execute(
        "INSERT INTO attempts(run_id,status) VALUES(2,'completed')",
        [],
    )?;
    db.execute("INSERT INTO approvals(run_id,attempt_id,revision,policy,operator) VALUES(2,1,?1,'policy','owner')",[&revision])?;
    let fix = Fix::load(db, 2)?;
    assert!(containment::require(&store, "demo", &repo, &base.clone().try_into()?).is_err());
    let refused = |head: &str, production: bool| {
        let action = approval::Deployment {
            target: "sample",
            repository: "demo",
            source: &repo,
            commit: head,
            release: "digest",
            version: "1.1.1",
            configuration: "configuration",
            production,
            settings: None,
        };
        assert!(
            action
                .authorize(&store, None, || Ok("1.1.0".into()))
                .is_err()
        );
    };
    refused(&revision, true);
    git::text(&repo, &["switch", "-q", "main"])?;
    git::text(&repo, &["merge", "--squash", "repair"])?;
    let squash = commit(&repo, "squash")?;
    assert_eq!(
        fix.contains(&store, &repo, &squash)?.unwrap()["method"],
        "patch-id"
    );
    refused(&squash, true);
    git::text(&repo, &["merge", "--no-ff", "--no-commit", "repair"])?;
    let merge = commit(&repo, "merge")?;
    assert_eq!(
        fix.contains(&store, &repo, &merge)?.unwrap()["method"],
        "ancestor"
    );
    db.execute("UPDATE hotfixes SET cancelled='withdrawn' WHERE run=2", [])?;
    db.execute(
        "INSERT INTO hotfix_grants(run,target,release,statement) VALUES(2,'sample','digest','{}')",
        [],
    )?;
    for production in [true, false, true] {
        refused(&merge, production);
    }
    db.execute("UPDATE hotfix_grants SET spent=1 WHERE run=2", [])?;
    assert!(
        db.execute("UPDATE hotfix_grants SET spent=NULL WHERE run=2", [])
            .is_err()
    );
    assert!(containment::require(&store, "demo", &repo, &base.try_into()?).is_err());
    assert!(fix.contains(&store, &repo, &"0".repeat(40)).is_err());
    Ok(())
}

#[test]
fn measurements_exclude_agent_text_and_log_data() {
    let details = json!({"estimate":"attacker","signals":{"bad\nTask: \u{2028}": {"value":{"message":"attacker","exit":12},"count":1}}});
    let text = start::measurements(&details).to_string();
    assert!(!text.contains("attacker"));
    assert!(!text.contains("\\n"));
    assert!(text.contains("\"exit\":12"));
}

#[test]
fn approved_release_commit_and_tag_are_all_required() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    git::text(&repo, &["init", "-qb", "main"])?;
    fs::write(repo.join("file"), "version")?;
    let revision = commit(&repo, "release")?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let cfg = serde_json::from_value(json!({
        "checks":{"checkout":"repo","branch":"main","policy":"checks.json","seconds":90},
        "rule":"semver","tag_pattern":"v{version}","version_file":"version.json","json_pointer":"/version",
        "issues":"issues.json","previous":"previous","artifacts":["sample"],"build":["./build"],
        "tools":{},"version_command":["./inspect"],"install":["./install"],"upgrade":["./upgrade"]
    }))?;
    let folder = root.join("releases/demo/selection");
    fs::create_dir_all(&folder)?;
    let record = |commit: &str| -> Result<(String, String)> {
        let bytes = serde_json::to_vec(&json!({"tag":"v1.1.0","version":"1.1.0","commit":commit}))?;
        let id = digest(&bytes);
        let approval = serde_json::to_vec(&json!({"digest":id,"operator":"owner","at":100}))?;
        fs::write(folder.join("record.json"), bytes)?;
        fs::write(folder.join("approval.json"), &approval)?;
        Ok((id, digest(&approval)))
    };
    let resolve =
        |id: &str, proof: &str| start::base(&store, "demo", &repo, &cfg, "1.1.0", (id, proof));
    assert!(
        resolve("absent", "unknown")
            .unwrap_err()
            .to_string()
            .starts_with("release-missing")
    );
    let (missing, proof) = record(&"a".repeat(40))?;
    assert!(
        resolve(&missing, &proof)
            .unwrap_err()
            .to_string()
            .starts_with("commit-missing")
    );
    let (id, proof) = record(&revision)?;
    assert!(
        resolve(&id, &proof)
            .unwrap_err()
            .to_string()
            .starts_with("tag-differs")
    );
    git::text(&repo, &["tag", "v1.1.0"])?;
    assert_eq!(resolve(&id, &proof)?, revision);
    assert!(resolve(&id, "different").is_err());
    fs::write(folder.join("record.json"), "{}")?;
    assert!(resolve(&id, &proof).is_err());
    Ok(())
}

#[test]
fn ordinary_releases_do_not_probe_git_or_orcargo_without_a_hotfix() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
    let head = Revision::try_from("a".repeat(40))?;
    containment::require(&store, "demo", dir.path(), &head)?;
    let ordinary = approval::Deployment {
        target: "sample",
        repository: "demo",
        source: dir.path(),
        commit: head.as_str(),
        release: "release",
        version: "1.0.0",
        configuration: "configuration",
        production: true,
        settings: None,
    };
    ordinary.authorize(&store, None, || anyhow::bail!("unexpected version probe"))?;
    for rewrite in [false, true] {
        assert!(
            !crate::prompts::templates(rewrite)
                .iter()
                .any(|p| p.id == crate::prompts::HOTFIX.id)
        );
    }
    assert_eq!(store.active_hotfixes()?.len(), 0);
    Ok(())
}

#[test]
fn modern_npm_locks_require_both_project_versions_only() -> Result<()> {
    let version = guard::Version {
        file: "package.json".into(),
        pointer: "/version".into(),
        toml: false,
    };
    let manifest = json!({"name":"sample","version":"1.0.0"});
    for format in [2, 3] {
        let lock = serde_json::to_string_pretty(&json!({
            "name":"sample","version":"1.0.0","lockfileVersion":format,"requires":true,
            "packages":{"":{"name":"sample","version":"1.0.0","dependencies":{"lib":"^1.0.0"}},
                        "node_modules/lib":{"version":"1.0.0","license":"MIT"}}
        }))?;
        for file in ["package-lock.json", "npm-shrinkwrap.json"] {
            let accepts =
                |new: &str| version.accepts(&manifest, file, &lock, new, "1.0.0", "1.0.1");
            let mut changed: Value = serde_json::from_str(&lock)?;
            changed["version"] = json!("1.0.1");
            assert!(!accepts(&serde_json::to_string_pretty(&changed)?));
            changed["packages"][""]["version"] = json!("1.0.1");
            let good = serde_json::to_string_pretty(&changed)?;
            assert!(accepts(&good));
            assert!(!accepts(&good.replace("^1.0.0", "^1.0.1")));
            changed["packages"]["node_modules/lib"]["version"] = json!("1.0.1");
            assert!(!accepts(&serde_json::to_string_pretty(&changed)?));
            changed["version"] = json!("1.0.0");
            assert!(!accepts(&serde_json::to_string_pretty(&changed)?));
        }
    }
    Ok(())
}

#[test]
fn missing_patch_names_the_required_version() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    git::text(&repo, &["init", "-qb", "main"])?;
    fs::write(repo.join("version.json"), r#"{"version":"1.1.0"}"#)?;
    fs::write(repo.join("answer"), "before")?;
    let base = commit(&repo, "base")?;
    seed(&store, &repo, &base)?;
    let file = root.join("policy.json");
    let bytes = serde_json::to_vec(&policy())?;
    fs::write(&file, &bytes)?;
    store.connection.execute(
        "UPDATE hotfixes SET settings=json_set(settings,'$.policy',?1),policy=?2",
        (file.to_str().unwrap(), digest(&bytes)),
    )?;
    fs::write(repo.join("answer"), "after")?;
    let head = commit(&repo, "fix")?.try_into()?;
    let error = guard_change(&store, RunId::new(2)?, &repo, &head).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("version was not raised to 1.1.1"),
        "{error}"
    );
    Ok(())
}

#[test]
fn replay_needs_both_commits_and_records_a_durable_tip() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    git::text(&repo, &["init", "-qb", "main"])?;
    fs::write(repo.join("answer"), "no")?;
    let base = commit(&repo, "base")?;
    git::text(&repo, &["switch", "-qc", "repair"])?;
    fs::write(repo.join("test"), "regression")?;
    commit(&repo, "test")?;
    fs::write(repo.join("answer"), "yes")?;
    let revision = commit(&repo, "fix")?;
    let file = root.join("factory.sqlite3");
    let store = Store::open_for_write(&file)?;
    seed(&store, &repo, &base)?;
    let db = &store.connection;
    db.execute(
        "INSERT INTO attempts(run_id,status) VALUES(2,'completed')",
        [],
    )?;
    db.execute("INSERT INTO approvals(run_id,attempt_id,revision,policy,operator) VALUES(2,1,?1,'policy','owner')",[&revision])?;
    let fix = Fix::load(db, 2)?;
    git::text(&repo, &["switch", "-q", "main"])?;
    fs::write(repo.join("later"), "unrelated")?;
    commit(&repo, "unrelated")?;
    fs::write(repo.join("test"), "regression")?;
    let partial = commit(&repo, "replay test")?;
    assert!(fix.contains(&store, &repo, &partial)?.is_none());
    fs::write(repo.join("answer"), "yes")?;
    let tip = commit(&repo, "replay fix")?;
    let proof = fix
        .contains(&store, &repo, &tip)?
        .context("missing replay")?;
    assert_eq!(proof["method"], "merge-tree");
    assert_eq!(proof["commit"], tip);
    db.execute("UPDATE hotfixes SET main=?1", [proof.to_string()])?;
    drop(store);
    let store = Store::open_for_write(&file)?;
    fs::write(repo.join("answer"), "no")?;
    let later = commit(&repo, "revert")?;
    assert_eq!(
        Fix::load(&store.connection, 2)?
            .contains(&store, &repo, &later)?
            .unwrap()["commit"],
        tip
    );
    Ok(())
}

#[test]
fn upgrade_from_team_preserves_messages_and_change_sets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&path)?;
    store.connection.execute_batch(
        "DROP VIEW hotfix_runs; DROP TABLE hotfix_events;
        DROP TABLE hotfix_grants; DROP TABLE hotfixes;
        INSERT INTO runs(tracker,issue,status) VALUES('demo',1,'registered');
        INSERT INTO change_sets(name,plan) VALUES('sample','{}');
        INSERT INTO change_set_parts(name,project,run_id) VALUES('sample','demo',1);
        INSERT INTO team_messages(run_id,kind,sender,receiver,topic,reason,evidence)
        VALUES(1,'handover','author','reviewer','handover','Check the regression','[]');",
    )?;
    store
        .connection
        .pragma_update(None, "user_version", crate::store::TEAM_VERSION)?;
    drop(store);
    let store = Store::open_for_write(&path)?;
    assert_eq!(schema_version(&store.connection)?, SCHEMA_VERSION);
    let reason: String = store.connection.query_row(
        "SELECT reason FROM team_messages JOIN change_set_parts USING(run_id)
        WHERE name='sample' AND project='demo'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(reason, "Check the regression");
    assert_eq!(store.hotfix_queue()?.len(), 0);
    Ok(())
}
