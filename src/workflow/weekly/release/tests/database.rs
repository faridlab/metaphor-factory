use super::super::{Refused, Store, digest, read, save};
use super::{
    Action, Operator, Path, ResourceLimits, Result, Settings, Value, fs, git, json, prepare, run,
    script, setup, show,
};

fn migrations(root: &Path, paths: &[&str]) -> Result<()> {
    setup(root)?;
    let repo = root.join("repo");
    fs::create_dir(repo.join("db"))?;
    fs::write(
        repo.join("db/001.up.sql"),
        "CREATE TABLE items(id INTEGER PRIMARY KEY);",
    )?;
    fs::write(repo.join("db/001.down.sql"), "DROP TABLE items;")?;
    git(&repo, &["add", "db"])?;
    git(&repo, &["commit", "--amend", "--no-edit", "-q"])?;
    let policy = root.join("policy.json");
    let mut checks = read(&policy)?;
    let command = json!([
        "/usr/bin/python3",
        "-I",
        "-c",
        "import os,pathlib,sqlite3; db=sqlite3.connect(os.environ['FACTORY_DATABASE']); db.executescript(pathlib.Path(os.environ['FACTORY_MIGRATION']).read_text())"
    ]);
    checks["migrations"] = json!({"paths":paths,"engine":"sqlite","paired":true,
        "apply_all":["/usr/bin/true"],"apply_one":command,"rollback_one":command});
    save(&policy, &checks)?;
    let settings = root.join("factory.json");
    let mut config = read(&settings)?;
    script(
        &root.join("download"),
        r#"cp "$0.files" "$RELEASE_OUTPUT/sample""#,
    )?;
    config["verify"] = json!([root.join("download")]);
    save(&settings, &config)
}

fn folder(record: &Value) -> &Path {
    Path::new(record["directory"].as_str().unwrap())
}

fn prepare_new_record(root: &Path, view: &Value) -> Result<Value> {
    run(
        root,
        &Action::Prepare {
            repository: "demo".into(),
            hotfix: None,
            version: Some(view["record"]["version"].as_str().unwrap().into()),
            reason: Some("Compare migration files".into()),
        },
    )
}

fn approve_and_verify(root: &Path, view: &Value) -> Result<()> {
    let approved = run(
        root,
        &Action::Approve {
            repository: "demo".into(),
            digest: view["digest"].as_str().unwrap().into(),
            operator: "owner".into(),
        },
    )?;
    assert_eq!(approved["approval"]["digest"], view["digest"]);
    assert_eq!(approved["database"], view["database"]);
    git(
        &root.join("repo"),
        &["tag", view["record"]["tag"].as_str().unwrap()],
    )?;
    let verified = run(
        root,
        &Action::Verify {
            repository: "demo".into(),
            folder: Some(folder(&view["record"]).join("files")),
        },
    )?;
    assert_eq!(verified["verified"], true);
    assert_eq!(verified["database"], view["database"]);
    fs::copy(
        folder(&view["record"]).join("files/sample"),
        root.join("download.files"),
    )?;
    Ok(())
}

fn deployment(root: &Path, view: &Value, compare: bool) -> Result<Value> {
    let path = root.join("factory.json");
    let settings: Settings = serde_json::from_value(read(&path)?)?;
    let operator = Operator {
        approval: None,
        config: &path,
        state: &root.join("state"),
        limits: &ResourceLimits::default(),
        worker: None,
        workflows: &[],
        notifications: None,
        retention_days: None,
    };
    settings.for_deployment("demo", view["digest"].as_str(), &operator, compare)
}

#[test]
fn new_migration_is_bound_to_the_digest_before_approval() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    migrations(root, &["db"])?;
    let repo = root.join("repo");
    git(
        &repo,
        &["tag", "-fa", "v1.0.0", "-m", "First release", "HEAD^"],
    )?;
    let view = prepare(root)?;
    assert_eq!(
        view["database"],
        json!({"code":"changed",
        "sentence":"The migration files changed since release 1.0.0."})
    );
    assert_eq!(show(root)?, view);
    assert!(view.get("approval").is_none());
    let record = &view["record"];
    assert_eq!(record["database"], json!({"state":"changed"}));
    let file = folder(record).join("database.json");
    assert_eq!(read(&file)?, record["database"]);
    assert_eq!(record["receipts"]["database"], digest(&fs::read(file)?));
    assert_eq!(view["digest"], digest(&serde_json::to_vec_pretty(record)?));
    approve_and_verify(root, &view)?;
    assert_eq!(deployment(root, &view, true)?["migrations"], "changed");
    Ok(())
}

#[test]
fn same_migrations_require_files_in_every_configured_folder() -> Result<()> {
    for paths in [&["db"][..], &["db", "empty"][..]] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        migrations(root, paths)?;
        let repo = root.join("repo");
        git(&repo, &["tag", "-f", "v1.0.0"])?;
        git(
            &repo,
            &[
                "commit",
                "--allow-empty",
                "-qm",
                "Feature\n\nFactory-Issue: #1",
            ],
        )?;
        let view = prepare(root)?;
        if paths.len() == 1 {
            assert_eq!(view["record"]["database"], json!({"state":"unchanged"}));
            assert_eq!(view["database"]["code"], "unchanged");
        } else {
            assert_eq!(
                view["record"]["database"],
                json!({"state":"unknown","reason":"no_migration_files"})
            );
            assert_eq!(view["database"]["code"], "unknown");
        }
    }
    Ok(())
}

fn first_release(root: &Path) -> Result<Value> {
    migrations(root, &["db"])?;
    let repo = root.join("repo");
    git(&repo, &["tag", "-d", "v1.0.0"])?;
    git(&repo, &["checkout", "--orphan", "first"])?;
    // A first feature release proposes 0.1.0, so plain prepare can select it.
    for file in [
        repo.join("package.json"),
        repo.join("build"),
        repo.join("Cargo.lock"),
        root.join("policy.json"),
        root.join("upgrade"),
    ] {
        fs::write(&file, fs::read_to_string(&file)?.replace("1.1.0", "0.1.0"))?;
    }
    git(
        &repo,
        &["commit", "-aqm", "Initial release\n\nFactory-Issue: #1"],
    )?;
    git(&repo, &["branch", "-M", "main"])?;
    prepare(root)
}

#[test]
fn first_release_has_no_previous_migrations_to_compare() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let repo = root.join("repo");
    let view = first_release(root)?;
    assert_eq!(view["record"]["base"], json!([0, 0, 0]));
    assert_eq!(
        view["record"]["database"],
        json!({"state":"unknown","reason":"no_previous_release"})
    );
    assert_eq!(view["database"]["code"], "unknown");
    approve_and_verify(root, &view)?;
    assert!(deployment(root, &view, true)?.get("migrations").is_none());

    // A tag outside first-parent history changes the comparison while the
    // plan still starts at 0.0.0 with the same list of commits.
    git(&repo, &["tag", "v0.0.0", "feature"])?;
    for compare in [false, true] {
        let error = deployment(root, &view, compare).unwrap_err();
        assert!(
            matches!(error.downcast_ref::<Refused>(), Some(Refused::Evidence(message))
            if message.contains("migration comparison"))
        );
    }
    Ok(())
}

#[test]
fn changed_comparison_requires_a_new_record_or_the_original_tags() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let repo = root.join("repo");
    let first = first_release(root)?;
    let latest = root.join("state/releases/demo/latest.json");
    let selection = fs::read(&latest)?;
    git(&repo, &["tag", "v0.0.0", "feature"])?;
    for result in [prepare(root), show(root)] {
        let error = result.unwrap_err();
        assert!(
            matches!(error.downcast_ref::<Refused>(), Some(Refused::Evidence(message))
            if message.contains("Restore the previous release tag")
                && message.contains("--version") && message.contains("--reason"))
        );
    }
    let fresh = prepare_new_record(root, &first)?;
    assert_ne!(fresh["digest"], first["digest"]);
    assert_eq!(fresh["record"]["database"], json!({"state":"changed"}));
    assert_eq!(show(root)?, fresh);
    git(&repo, &["tag", "-d", "v0.0.0"])?;
    fs::write(latest, selection)?;
    assert_eq!(show(root)?, first);
    Ok(())
}

fn select_record(record: &Value) -> Result<()> {
    let directory = folder(record);
    save(&directory.join("record.json"), record)?;
    let latest = directory.parent().unwrap().join("latest.json");
    let mut selection = read(&latest)?;
    selection["digest"] = json!(digest(&serde_json::to_vec_pretty(record)?));
    save(&latest, &selection)
}

fn remove_comparison(record: &mut Value) -> Result<()> {
    fs::remove_file(folder(record).join("database.json"))?;
    record.as_object_mut().unwrap().remove("database");
    record["receipts"]
        .as_object_mut()
        .unwrap()
        .remove("database");
    select_record(record)
}

fn recorded(root: &Path) -> Result<Value> {
    let settings: Settings = serde_json::from_value(read(&root.join("factory.json"))?)?;
    let store = Store::open_for_read(&root.join("state/factory.sqlite3"))?;
    settings.recorded(
        &root.join("state/releases/demo"),
        "demo",
        Some(&store),
        None,
    )
}

#[test]
fn older_release_keeps_its_bytes_and_deployment_comparison() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    migrations(root, &["db"])?;
    let mut record = prepare(root)?["record"].take();
    remove_comparison(&mut record)?;
    let directory = folder(&record);
    let original = fs::read(directory.join("record.json"))?;
    let view = show(root)?;
    assert_eq!(view["record"], record);
    assert_eq!(view["digest"], digest(&original));
    assert_eq!(view["database"]["code"], "unknown");
    let sentence = view["database"]["sentence"].as_str().unwrap();
    assert!(sentence.contains("prepared before"));
    assert!(sentence.contains("--version and --reason"));
    assert_eq!(prepare(root)?, view);
    let fresh = prepare_new_record(root, &view)?;
    assert_eq!(fresh["record"]["database"], json!({"state":"changed"}));
    assert_ne!(fresh["digest"], view["digest"]);
    assert_eq!(recorded(root)?["past"][0]["digest"], view["digest"]);
    assert_eq!(prepare(root)?, view);
    approve_and_verify(root, &view)?;
    let latest = &recorded(root)?["latest"];
    assert_eq!(latest["record"], record);
    assert_eq!(latest["approval"]["digest"], view["digest"]);
    assert!(deployment(root, &view, false)?.get("migrations").is_none());
    assert_eq!(deployment(root, &view, true)?["migrations"], "changed");
    assert_eq!(fs::read(directory.join("record.json"))?, original);
    assert!(!directory.join("database.json").exists());
    Ok(())
}

#[test]
fn only_older_records_can_deploy_when_git_cannot_read_the_comparison() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let mut record = first_release(root)?["record"].take();
    let repo = root.join("repo");
    // Keep the non-UTF-8 name in Git so the filesystem need not support it.
    let blob = git(&repo, &["rev-parse", "HEAD:db/001.up.sql"])?;
    assert!(
        super::Command::new("git")
            .current_dir(&repo)
            .args(["update-index", "--add", "--cacheinfo", "100644", &blob])
            .arg(std::ffi::OsStr::from_bytes(b"db/bad\xff"))
            .status()?
            .success()
    );
    let tree = git(&repo, &["write-tree"])?;
    git(&repo, &["read-tree", "HEAD"])?;
    let base = git(&repo, &["commit-tree", &tree, "-m", "Previous release"])?;
    git(&repo, &["tag", "v0.0.0", &base])?;
    assert!(show(root).is_err());
    remove_comparison(&mut record)?;
    let view = show(root)?;
    approve_and_verify(root, &view)?;
    let deployed = deployment(root, &view, true)?;
    assert_eq!(deployed["verified"], true);
    assert!(deployed.get("migrations").is_none());
    Ok(())
}

#[test]
fn changed_missing_or_extra_comparison_breaks_saved_evidence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let mut record = prepare(root)?["record"].take();
    let path = folder(&record).join("database.json");
    let bytes = fs::read(&path)?;
    let refused = || -> Result<()> {
        assert!(show(root).is_err());
        assert_eq!(recorded(root)?["latest"]["damaged"], true);
        Ok(())
    };
    save(&path, &json!({"state":"unchanged"}))?;
    refused()?;
    fs::remove_file(&path)?;
    refused()?;
    fs::write(&path, &bytes)?;
    remove_comparison(&mut record)?;
    fs::write(path, bytes)?;
    refused()
}

#[test]
fn fresh_comparison_rejects_matching_but_false_receipts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    migrations(root, &["db"])?;
    let mut record = prepare(root)?["record"].take();
    let path = folder(&record).join("database.json");
    record["database"] = json!({"state":"unchanged"});
    save(&path, &record["database"])?;
    record["receipts"]["database"] = json!(digest(&fs::read(path)?));
    select_record(&record)?;
    assert_eq!(recorded(root)?["latest"]["record"], record);
    let error = show(root).unwrap_err();
    assert!(
        matches!(error.downcast_ref::<Refused>(), Some(Refused::Evidence(message))
        if message.contains("migration") && message.contains("prepare"))
    );
    Ok(())
}
