use super::*;
use crate::hotfix::{
    Controls, containment,
    tests::{commit, seed},
};
use crate::workflow::weekly::deploy::tests::{fake, two_releases};
use std::{collections::BTreeMap, fs};

fn approved(store: &Store, repo: &Path) -> Result<String> {
    fs::create_dir(repo)?;
    crate::git::text(repo, &["init", "-qb", "main"])?;
    fs::write(repo.join("file"), "before")?;
    let base = commit(repo, "base")?;
    fs::write(repo.join("file"), "after")?;
    let revision = commit(repo, "fix")?;
    seed(store, repo, &base)?;
    let db = &store.connection;
    db.execute(
        "INSERT INTO attempts(run_id,status) VALUES(2,'completed')",
        [],
    )?;
    db.execute("INSERT INTO approvals(run_id,attempt_id,revision,policy,operator) VALUES(2,1,?1,'policy','owner')",[&revision])?;
    Ok(revision)
}

#[test]
fn moved_production_and_other_targets_still_require_their_own_decision() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let repo = root.join("repo");
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let revision = approved(&store, &repo)?;
    fs::write(repo.join("another"), "later")?;
    let later = commit(&repo, "later")?;
    let settings = serde_json::from_value(
        json!({"presence":"touch-id","enrolment":root.join("keys"),"key_file":root.join("unused")}),
    )?;
    let mut action = Deployment {
        target: "sample",
        repository: "demo",
        source: &repo,
        commit: &revision,
        release: "digest",
        version: "1.2.0",
        configuration: "config",
        production: true,
        settings: Some(&settings),
    };
    let terminal =
        serde_json::from_value(json!({"presence":"terminal","enrolment":root.join("keys")}))?;
    let moved = || Ok("1.0.0".to_owned());
    assert!(action.preflight(&store, moved).is_err());
    action.production = false;
    assert!(action.preflight(&store, moved).is_err());
    action.target = "staging";
    action.authorize(&store, None, moved)?;
    action.target = "second";
    action.production = true;
    assert_eq!(action.plans(&store, moved)?[0].1.from, "1.0.0");
    assert!(action.authorize(&store, None, moved).is_err());
    action.target = "sample";
    action.commit = &later;
    for sql in [
        "SELECT 1",
        "UPDATE hotfixes SET cancelled='withdrawn'",
        "UPDATE incidents SET production=0",
    ] {
        store.connection.execute_batch(sql)?;
        for current in ["1.0.0", "1.1.1"] {
            let real = || Ok(current.to_owned());
            action.settings = Some(&settings);
            assert_eq!(action.plans(&store, real)?[0].1.from, current);
            assert!(action.authorize(&store, None, real).is_err());
            action.settings = Some(&terminal);
            assert!(action.preflight(&store, real).is_err());
            action.settings = None;
            assert!(action.preflight(&store, real).is_err());
        }
    }
    Ok(())
}

fn receipt(root: &Path) -> Result<Value> {
    let config = fake(root, "good")?;
    two_releases(root, &config)?;
    Ok(serde_json::from_slice(&fs::read(
        root.join("deployments/sample/current.json"),
    )?)?)
}

fn save(root: &Path, view: &mut Value) -> Result<()> {
    view["digest"] = json!(crate::prompts::digest(&serde_json::to_vec(
        &view["record"]
    )?));
    fs::write(
        root.join("deployments/sample/current.json"),
        view.to_string(),
    )?;
    Ok(())
}

#[test]
fn reapproval_after_removing_a_key_verifies_the_actual_running_version() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let repo = root.join("repo");
    let db = root.join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    let revision = approved(&store, &repo)?;
    fs::write(repo.join("later"), "later")?;
    let later = commit(&repo, "later")?;
    let mut view = receipt(&root)?;
    view["record"]["production_approval"] = json!("owner");
    view["record"]["release"]["version"] = json!("1.1.1");
    view["record"]["update"]["to"] = json!("1.1.1");
    save(&root, &mut view)?;
    let enrolment = root.join("keys");
    let settings = serde_json::from_value(
        json!({"presence":"touch-id","enrolment":enrolment,"key_file":root.join("unused")}),
    )?;
    let action = Deployment {
        target: "sample",
        repository: "demo",
        source: &repo,
        commit: &later,
        release: view["record"]["release"]["digest"].as_str().unwrap(),
        version: "1.1.1",
        configuration: view["record"]["configuration"].as_str().unwrap(),
        production: true,
        settings: Some(&settings),
    };
    store.connection.execute(
        "UPDATE hotfixes SET running='1.0.0', main=json_object('state','included','revision',?1)",
        [revision],
    )?;
    drop(store);
    for byte in [7, 8] {
        let key = Key(SigningKey::from_slice(&[byte; 32]).unwrap());
        fs::write(&enrolment,json!({"format":1,"keys":[{"public_key":key.public(),"method":"touch-id","added":"2026-01-01"}]}).to_string())?;
        let store = Store::open_for_write(&db)?;
        let conn = &store.connection;
        let current = || Ok("1.1.0".to_owned());
        let (fix, plan) = action
            .plans(&store, current)?
            .pop()
            .context("new approval required")?;
        assert!(!fix.production_verified(&store, Some(&settings))?);
        let saved = fixture(&plan, &settings, key, clock(conn)?)?;
        let mut verified = view.clone();
        verified["record"]["production_approval"] =
            json!(digest(&serde_json::to_vec(&saved["approval"])?));
        save(&root, &mut verified)?;
        conn.execute(
            "INSERT INTO hotfix_events(run,stage,reason) VALUES(2,'production-approval','waiting')",
            [],
        )?;
        conn.execute("UPDATE hotfixes SET release=?1", [action.release])?;
        action.record_approval(&store, &saved, "1.1.0")?;
        assert_eq!(
            conn.query_row(
                "SELECT stage FROM hotfix_events ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "deploying"
        );
        drop(store);
        let store = Store::open_for_write(&db)?;
        store.connection.execute_batch(
            "CREATE TRIGGER interrupt_spend AFTER UPDATE OF spent ON hotfix_grants
            BEGIN SELECT RAISE(ABORT,'interrupted spend'); END;",
        )?;
        assert!(action.authorize(&store, Some(&saved), current).is_err());
        drop(store);
        let store = Store::open_for_write(&db)?;
        store
            .connection
            .execute_batch("DROP TRIGGER interrupt_spend")?;
        action.authorize(&store, Some(&saved), current)?;
        drop(store);
        let store = Store::open_for_write(&db)?;
        assert!(fix.production_verified(&store, Some(&settings))?);
        assert_eq!(fix.statement(&store, Some(&settings))?["verified"], true);
    }
    Ok(())
}

#[test]
fn cancellation_respects_pending_and_rolled_back_attempts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let repo = root.join("repo");
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    approved(&store, &repo)?;
    let db = &store.connection;
    let base = Fix::load(db, 2)?.base.try_into()?;
    let mut view = receipt(&root)?;
    db.execute("INSERT INTO hotfix_grants(run,target,release,statement,spent) VALUES(2,'sample',?1,'{}',1)",
        [view["record"]["release"]["digest"].as_str().unwrap()])?;
    let controls = Controls {
        deployments: &BTreeMap::new(),
        releases: &BTreeMap::new(),
        watch: None,
        approval: None,
        parent: &root,
    };
    view["record"]["production_approval"] = json!("first");
    view["record"]["phase"] = json!("started");
    view["state"] = json!("needs a decision");
    save(&root, &mut view)?;
    let error = controls.cancel(&store, 1, "owner", "withdraw").unwrap_err();
    assert!(error.to_string().contains("pending deployment"), "{error}");
    assert!(Fix::load(db, 2)?.cancelled.is_none());
    view["record"]["phase"] = json!("verified");
    view["state"] = json!("verified");
    save(&root, &mut view)?;
    db.execute("UPDATE hotfixes SET cancelled='withdrawn'", [])?;
    let require = || containment::require(&store, "demo", &repo, &base);
    assert!(require().is_err());
    view["record"]["phase"] = json!("restored");
    view["state"] = json!("restored");
    save(&root, &mut view)?;
    require()?;
    // A rollback on one attempt cannot clear another use of the same release.
    let mut prior = view.clone();
    prior["record"]["production_approval"] = json!("other");
    prior["record"]["phase"] = json!("verified");
    prior["state"] = json!("verified");
    let id = crate::prompts::digest(&serde_json::to_vec(&prior["record"])?);
    prior["digest"] = json!(id);
    let path = root.join("deployments/sample").join(format!("{id}.json"));
    fs::write(&path, prior.to_string())?;
    assert!(require().is_err());
    fs::remove_file(path)?;
    db.execute("INSERT INTO hotfix_grants(run,target,release,statement,spent) VALUES(2,'second','digest','[]',1)",[])?;
    assert!(require().is_err());
    Ok(())
}
