use super::super::signing::Authority;
use super::*;
use crate::presence::{self, Signed, Signer, tests::software};
use std::sync::{Arc, Mutex};

struct Capture {
    inner: Arc<dyn Signer + Send + Sync>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Signer for Capture {
    fn sign(&self, bytes: &[u8], reason: &str) -> Result<Signed> {
        self.prompts.lock().unwrap().push(reason.to_owned());
        self.inner.sign(bytes, reason)
    }
}

fn setup(root: &Path) -> Result<(Store, Target, PathBuf, String)> {
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let mut config = fake(root, "good")?;
    config.kind = Kind::Production;
    config.way_back = Way::Propose;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    crate::git::text(&repo, &["init", "-qb", "main"])?;
    fs::write(repo.join("answer"), "old")?;
    let base = crate::hotfix::tests::commit(&repo, "base")?;
    fs::write(repo.join("answer"), "new")?;
    let revision = crate::hotfix::tests::commit(&repo, "fix")?;
    crate::hotfix::tests::seed(&store, &repo, &base)?;
    store.connection.execute_batch("UPDATE hotfixes SET running='1.0.0', settings=json_set(settings,'$.approval',300);
        INSERT INTO incidents(target,production,tracker,marker,details,deployment)
        VALUES('other',1,'demo','other','{}','{}');
        INSERT INTO hotfixes(run,incident,target,repository,source,base,running,patch,policy,task,settings)
        SELECT 1,2,'other',repository,source,base,running,patch,policy,task,json_set(settings,'$.approval',90) FROM hotfixes WHERE run=2;")?;
    Ok((store, config, repo, revision))
}

fn approve_run(store: &Store, id: i64, revision: &str) -> Result<()> {
    store.connection.execute(
        "INSERT INTO attempts(run_id,status) VALUES(?1,'completed')",
        [id],
    )?;
    store.connection.execute(
        "INSERT INTO approvals(run_id,attempt_id,revision,policy,operator)
        VALUES(?1,last_insert_rowid(),?2,'policy','owner')",
        (id, revision),
    )?;
    Ok(())
}

fn action(release: &Release) -> Action {
    Action::Approve {
        target: "sample".into(),
        release: release.digest.clone(),
        operator: "owner".into(),
    }
}

fn authority<'a>(config: &'a Target, settings: &'a presence::Settings) -> Authority<'a> {
    Authority {
        settings,
        owner: None,
        config: &config.settings,
    }
}

#[test]
fn one_touch_binds_all_incidents_and_ordinary_approval_needs_no_typing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (store, config, repo, revision) = setup(&root)?;
    let release = proof("1.1.0");
    let mut settings = software(&root, 7)?;
    let prompts = Arc::new(Mutex::new(Vec::new()));
    settings.test_signer = Some(Arc::new(Capture {
        inner: settings.test_signer.take().unwrap(),
        prompts: prompts.clone(),
    }));
    let terminal =
        serde_json::from_value(json!({"presence":"terminal","enrolment":root.join("keys")}))?;
    let mut session = Session::open("sample", &config, &root)?;
    session.authority = Some(authority(&config, &settings));
    let ordinary = action(&release).install(
        &mut session,
        &store,
        &release,
        (&repo, &revision),
        &mut || Ok(()),
    )?;
    assert!(ordinary["approval"].get("hotfixes").is_none());
    assert!(ordinary["approval"].get("expires_at").is_none());
    assert_eq!(prompts.lock().unwrap().len(), 1);
    approve_run(&store, 2, &revision)?;
    assert!(
        session
            .consume(&release, "1.0.0", |_| panic!("changed list"))
            .is_err()
    );
    approve_run(&store, 1, &revision)?;
    let view = action(&release).install(
        &mut session,
        &store,
        &release,
        (&repo, &revision),
        &mut || Ok(()),
    )?;
    let receipt = &view["approval"];
    assert_eq!(receipt["hotfixes"][0]["run"], 1);
    assert_eq!(receipt["hotfixes"][1]["run"], 2);
    assert_eq!(
        receipt["expires_at"],
        view["confirmation"]["signed_at"].as_i64().unwrap() + 90
    );
    {
        let lines = prompts.lock().unwrap();
        assert_eq!(lines.len(), 2);
        for part in ["incident 1", "incident 2", "sample", "1.0.0", "1.1.0"] {
            assert!(lines[1].contains(part), "{lines:?}");
        }
    }
    let path = session.root.join("approval.json");
    let bytes = fs::read(&path)?;
    let saved: Value = serde_json::from_slice(&bytes)?;
    let statement: Value = serde_json::from_str(saved["proof"]["statement"].as_str().unwrap())?;
    for field in ["hotfixes", "expires_at"] {
        assert_eq!(statement[field], receipt[field]);
    }
    store
        .connection
        .execute("UPDATE hotfixes SET cancelled='withdrawn'", [])?;
    for setting in [None, Some(&terminal)] {
        session.authority = setting.map(|s| authority(&config, s));
        assert!(
            session
                .consume(&release, "1.0.0", |_| panic!("presence changed"))
                .is_err()
        );
        assert!(
            session
                .approve(&release, "owner", |_| panic!("weak approval"))
                .is_err()
        );
    }
    session.authority = Some(authority(&config, &settings));
    spend_once(&session, &store, &release, &view, &bytes, &root)
}

fn spend_once(
    session: &Session<'_>,
    store: &Store,
    release: &Release,
    view: &Value,
    bytes: &[u8],
    root: &Path,
) -> Result<()> {
    session.consume(release, "1.0.0", |expected| {
        assert_eq!(expected, release.digest);
        Ok(())
    })?;
    assert_eq!(
        store.connection.query_row(
            "SELECT count(*) FROM hotfix_grants WHERE spent IS NOT NULL",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        2
    );
    fs::write(session.root.join("approval.json"), bytes)?;
    assert!(
        session
            .consume(release, "1.0.0", |_| panic!("used"))
            .is_err()
    );
    // Recreate a crash after the database commit but before the file rename.
    let id = view["digest"].as_str().unwrap();
    fs::remove_file(
        session
            .root
            .join(format!("used-approve-deployment-{id}.json")),
    )?;
    assert!(
        session
            .consume(release, "1.0.0", |_| panic!("spent"))
            .is_err()
    );
    assert_eq!(calls(root, "backup")?, 0);
    Ok(())
}

#[test]
fn crashed_approval_and_changed_facts_fail_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (store, config, repo, revision) = setup(&root)?;
    approve_run(&store, 1, &revision)?;
    let release = proof("1.1.0");
    let settings = software(&root, 7)?;
    let mut session = Session::open("sample", &config, &root)?;
    session.authority = Some(authority(&config, &settings));
    action(&release).install(
        &mut session,
        &store,
        &release,
        (&repo, &revision),
        &mut || Ok(()),
    )?;
    let path = session.root.join("approval.json");
    let old = fs::read(&path)?;
    session.approve(&release, "owner", confirmed)?;
    fs::write(&path, old)?;
    assert!(session.consume(&release, "1.0.0", confirmed).is_err());
    session.approve(&release, "owner", confirmed)?;
    let bytes = fs::read(&path)?;
    let saved: Value = serde_json::from_slice(&bytes)?;
    for field in ["incident", "run", "base", "revision", "expires_at"] {
        let mut changed = saved.clone();
        if field == "expires_at" {
            changed["approval"][field] = json!(1);
        } else {
            changed["approval"]["hotfixes"][0][field] = json!("edited");
        }
        fs::write(&path, changed.to_string())?;
        assert!(
            session
                .consume(&release, "1.0.0", |_| panic!("edited"))
                .is_err()
        );
    }
    fs::write(&path, &bytes)?;
    assert!(
        session
            .consume(&release, "1.0.0", |_| {
                approve_run(&store, 2, &revision)?;
                Ok(())
            })
            .is_err()
    );
    session.approve(&release, "owner", confirmed)?;
    store.connection.execute(
        "UPDATE hotfixes SET repository='other',source='other' WHERE run=1",
        [],
    )?;
    assert!(
        session
            .consume(&release, "1.0.0", |_| panic!("missing hotfix"))
            .is_err()
    );
    assert_eq!(calls(&root, "backup")?, 0);
    Ok(())
}

#[test]
fn hotfix_requires_the_enrolled_signature_and_preserves_its_original_binding() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (store, config, repo, revision) = setup(&root)?;
    approve_run(&store, 2, &revision)?;
    let release = proof("1.1.0");
    let settings = software(&root, 7)?;
    let mut session = Session::open("sample", &config, &root)?;
    session.authority = Some(authority(&config, &settings));
    action(&release).install(
        &mut session,
        &store,
        &release,
        (&repo, &revision),
        &mut || Ok(()),
    )?;
    let path = session.root.join("approval.json");
    let original: Value = serde_json::from_slice(&fs::read(&path)?)?;
    for field in ["unsigned", "terminal", "signature"] {
        let mut changed = original.clone();
        match field {
            "unsigned" => changed["proof"] = Value::Null,
            "terminal" => changed["proof"]["details"]["method"] = json!("terminal"),
            _ => changed["signature"] = json!("invalid"),
        }
        fs::write(&path, changed.to_string())?;
        assert!(
            session
                .consume(&release, "1.0.0", |_| panic!("invalid proof"))
                .is_err()
        );
    }
    fs::write(&path, original.to_string())?;
    let replacement = software(&root, 8)?;
    assert!(
        session
            .consume(&release, "1.0.0", |_| panic!("removed key"))
            .is_err()
    );
    session.authority = Some(authority(&config, &replacement));
    session.approve(&release, "owner", confirmed)?;
    assert_eq!(
        session.start(&release, false, confirmed)?["state"],
        "verified"
    );
    drop(session);

    fs::write(&config.settings, "name: changed")?;
    let mut reopened = Session::open("sample", &config, &root)?;
    reopened.authority = Some(authority(&config, &replacement));
    let shown = reopened.show()?;
    assert_eq!(shown["confirmations"][0]["verified"], true, "{shown}");
    Ok(())
}

#[test]
fn administrator_blocks_hotfix_approval_before_signing() -> Result<()> {
    use crate::presence::tests::{blocked, refused};
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (store, config, repo, revision) = setup(&root)?;
    approve_run(&store, 2, &revision)?;
    let release = proof("1.1.0");
    let denied = blocked(&root)?;
    let mut session = Session::open("sample", &config, &root)?;
    session.authority = Some(authority(&config, &denied));
    refused(action(&release).install(
        &mut session,
        &store,
        &release,
        (&repo, &revision),
        &mut || panic!("unexpected confirmation"),
    ));
    assert!(!session.root.join("approval.json").exists());
    assert_eq!(
        store
            .connection
            .query_row("SELECT count(*) FROM hotfix_grants", [], |r| r
                .get::<_, u32>(0))?,
        0
    );
    Ok(())
}

#[test]
fn production_hotfix_widening_still_requires_touch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (store, mut config, repo, revision) = setup(&root)?;
    config.stages = Some(super::gradual::settings(&config.orcargo)?);
    approve_run(&store, 2, &revision)?;
    let keys = software(&root, 7)?;
    let release = proof("1.1.0");
    let mut session = Session::open("sample", &config, &root)?;
    session.authority = Some(authority(&config, &keys));
    action(&release).install(
        &mut session,
        &store,
        &release,
        (&repo, &revision),
        &mut || Ok(()),
    )?;
    let view = session.start(&release, false, confirmed)?;
    let digest = view["digest"].as_str().unwrap();
    session.authority = None;
    assert!(
        session
            .widen(digest, |_| panic!("missing Touch ID"))
            .is_err()
    );
    session.authority = Some(Authority {
        owner: Some("owner"),
        ..authority(&config, &keys)
    });
    let spent = session.root.join(format!(
        "used-approve-deployment-{}.json",
        view["record"]["production_approval"].as_str().unwrap()
    ));
    let original = fs::read(&spent)?;
    fs::rename(&spent, session.root.join("missing-approval"))?;
    assert!(session.widen(digest, confirmed).is_err());
    fs::write(&spent, b"{}")?;
    assert!(session.widen(digest, confirmed).is_err());
    fs::write(&spent, original)?;
    assert_eq!(session.widen(digest, confirmed)?["state"], "staged");
    Ok(())
}
