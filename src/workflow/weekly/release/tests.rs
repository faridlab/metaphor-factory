use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::{Action, Operator, Settings};
use crate::workflow::ResourceLimits;

mod database;

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let result = Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(root)
        .output()?;
    ensure!(result.status.success(), "{args:?}: {:?}", result.stderr);
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

fn script(path: &Path, body: &str) -> Result<()> {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub(in crate::workflow::weekly) fn setup(root: &Path) -> Result<()> {
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    fs::write(repo.join("package.json"), r#"{"version":"1.0.0"}"#)?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-qm", "initial"])?;
    git(&repo, &["tag", "v1.0.0"])?;
    git(&repo, &["switch", "-qc", "feature"])?;
    fs::write(repo.join("package.json"), r#"{"version":"1.1.0"}"#)?;
    fs::write(
        repo.join("Cargo.lock"),
        "[[package]]\nname='sample'\nversion='1.1.0'\n",
    )?;
    script(
        &repo.join("build"),
        r#"
test -z "$(ls -A "$CARGO_TARGET_DIR")"
test ! -e "$RELEASE_OUTPUT/sample"
printf '1.1.0 %s\n' "$(git rev-parse HEAD)" > "$RELEASE_OUTPUT/sample"
"#,
    )?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-qm", "implementation"])?;
    git(&repo, &["switch", "-q", "main"])?;
    git(
        &repo,
        &[
            "merge",
            "--no-ff",
            "feature",
            "-qm",
            "Merge feature\n\nFactory-Issue: #1",
        ],
    )?;
    fs::write(root.join("previous"), "old")?;
    fs::write(
        root.join("issues.json"),
        r#"{"1":{"title":"Export a report","kind":"feature","pull_request":"Includes filters."}}"#,
    )?;
    script(&root.join("tools"), "echo compiler-1")?;
    script(&root.join("inspect"), r#"cat "$RELEASE_ARTIFACT""#)?;
    script(
        &root.join("install"),
        r#"test -s "$RELEASE_ARTIFACT"; touch "$HOME/installed""#,
    )?;
    script(
        &root.join("upgrade"),
        r#"
test ! -e "$HOME/installed"
test "$(cat "$RELEASE_PREVIOUS")" = old
cp "$RELEASE_PREVIOUS" "$HOME/app"
cp "$RELEASE_ARTIFACT" "$HOME/app"
grep '^1.1.0 ' "$HOME/app"
"#,
    )?;
    fs::write(
        root.join("policy.json"),
        json!({
            "version":1,"attempts":1,"write_paths":["package.json"],"timeout_seconds":120,
            "selection":"affected","gates":[{"name":"suite","inputs":["other"],
            "operation":{"kind":"native","program":"grep","args":["1.1.0","package.json"]}}]
        })
        .to_string(),
    )?;
    fs::write(root.join("factory.json"),json!({
        "checks":{"checkout":"repo","branch":"main","policy":"policy.json","seconds":90},
        "rule":"semver","tag_pattern":"v{version}","version_file":"package.json","json_pointer":"/version",
        "issues":"issues.json","previous":"previous","artifacts":["sample"],"build":["./build"],
        "tools":{"compiler":[root.join("tools")]},"version_command":[root.join("inspect")],
        "install":[root.join("install")],"upgrade":[root.join("upgrade")],"forbidden_words":["restricted"]
    }).to_string())?;
    Ok(())
}

fn run(root: &Path, action: &Action) -> Result<Value> {
    let path = root.join("factory.json");
    let settings: Settings = serde_json::from_slice(&fs::read(&path)?)?;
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
    settings.process(action, &operator, |_| Ok(()))
}

fn prepare(root: &Path) -> Result<Value> {
    run(
        root,
        &Action::Prepare {
            hotfix: None,
            repository: "demo".into(),
            version: None,
            reason: None,
        },
    )
}

fn show(root: &Path) -> Result<Value> {
    run(
        root,
        &Action::Show {
            repository: "demo".into(),
        },
    )
}

fn snapshot(repo: &Path) -> Result<[String; 4]> {
    Ok([
        git(repo, &["show-ref"])?,
        git(repo, &["worktree", "list", "--porcelain"])?,
        git(repo, &["status", "--porcelain", "--ignored"])?,
        fs::read_to_string(repo.join("package.json"))?,
    ])
}

#[test]
fn practice_release_survives_main_advancing_but_rejects_changed_evidence() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let repo = root.join("repo");
    let commit = git(&repo, &["rev-parse", "HEAD"])?;
    fs::write(repo.join("package.json"), "owner edits")?;
    let before = snapshot(&repo)?;
    let prepared = prepare(root)?;
    let record = &prepared["record"];
    assert_eq!(record["state"], "prepared");
    assert_eq!(record["commit"], commit);
    assert_eq!(record["version"], "1.1.0");
    assert!(record["notes"].as_str().unwrap().contains("#1"));
    assert!(
        record["notes"]
            .as_str()
            .unwrap()
            .contains("Includes filters.")
    );
    assert!(record["components"].to_string().contains("sample"));
    assert_eq!(prepared, show(root)?);
    let mut request = Action::Approve {
        repository: "demo".into(),
        digest: "wrong".into(),
        operator: "owner".into(),
    };
    assert!(run(root, &request).is_err());
    if let Action::Approve { digest, .. } = &mut request {
        *digest = prepared["digest"].as_str().unwrap().to_owned();
    }
    git(&repo, &["tag", "v1.1.0"])?;
    assert!(run(root, &request).is_err());
    git(&repo, &["tag", "-d", "v1.1.0"])?;
    let approved = run(root, &request)?;
    assert!(approved["commands"].is_array());
    assert_eq!(approved.as_object().unwrap().len(), 6);
    assert_eq!(
        approved["database"],
        json!({"code":"unknown","sentence":"It is not known whether this release changes the database. The release policy has no migration rules."})
    );
    assert_eq!(
        record["database"],
        json!({"state":"unknown","reason":"no_migration_rules"})
    );
    let legacy =
        json!({"at":approved["approval"]["at"],"operator":"owner","digest":prepared["digest"]});
    assert_eq!(approved["approval"], legacy);
    let file = Path::new(record["directory"].as_str().unwrap()).join("approval.json");
    assert_eq!(fs::read(file)?, serde_json::to_vec_pretty(&legacy)?);
    assert_eq!(snapshot(&repo)?, before);
    git(&repo, &["commit", "--allow-empty", "-qm", "new work"])?;
    assert_eq!(show(root)?, approved);
    let directory = Path::new(record["directory"].as_str().unwrap());
    for path in [
        directory.join("notes.md"),
        directory.join("files/sample"),
        record["checks"]["gates"][0]["receipt"]
            .as_str()
            .unwrap()
            .into(),
        root.join("policy.json"),
    ] {
        let original = fs::read(&path)?;
        fs::write(&path, "changed")?;
        assert!(show(root).is_err());
        fs::write(path, original)?;
    }
    let folder = root.join("download");
    fs::create_dir(&folder)?;
    fs::copy(directory.join("files/sample"), folder.join("sample"))?;
    let verify = Action::Verify {
        repository: "demo".into(),
        folder: Some(folder.clone()),
    };
    git(&repo, &["tag", "v1.1.0"])?;
    assert!(run(root, &verify).is_err());
    assert!(show(root)?.get("commands").is_none());
    git(&repo, &["tag", "-f", "v1.1.0", &commit])?;
    assert_eq!(run(root, &verify)?["verified"], true);
    fs::write(folder.join("sample"), "wrong")?;
    assert!(run(root, &verify).is_err());
    Ok(())
}

#[test]
fn stops_before_build_on_red_gate_existing_tag_or_missing_issue() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let repo = root.join("repo");
    git(&repo, &["tag", "v1.1.0"])?;
    assert!(prepare(root).unwrap_err().to_string().contains("tag"));
    git(&repo, &["tag", "-d", "v1.1.0"])?;
    let policy = root.join("policy.json");
    fs::write(
        &policy,
        fs::read_to_string(&policy)?.replace("1.1.0", "missing"),
    )?;
    assert!(prepare(root).unwrap_err().to_string().contains("check"));
    git(
        &repo,
        &["commit", "--amend", "-qm", "merge without reference"],
    )?;
    let result = prepare(root)?;
    assert_eq!(result["state"], "needs a decision");
    assert!(
        result
            .to_string()
            .contains(&git(&repo, &["rev-parse", "HEAD"])?)
    );
    Ok(())
}

#[test]
fn package_identity_and_private_text_are_mandatory() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let issues = root.join("issues.json");
    let original = fs::read_to_string(&issues)?;
    for text in ["Restricted".to_owned(), format!("ghp_{}", "A7".repeat(16))] {
        fs::write(&issues, original.replace("Includes filters.", &text))?;
        let error = prepare(root).unwrap_err().to_string();
        assert!(!error.contains(&text));
        assert!(error.contains("forbidden") || error.contains("secret"));
    }
    fs::write(issues, original)?;
    for body in [
        r#"sed 's/^1.1.0/1.0.0/' "$RELEASE_ARTIFACT""#,
        "echo '1.1.0 wrong'",
    ] {
        script(&root.join("inspect"), body)?;
        assert!(prepare(root).unwrap_err().to_string().contains("identity"));
    }
    Ok(())
}

#[test]
fn interrupted_build_reuses_checks_but_never_old_output() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let config = root.join("factory.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&config)?)?;
    settings["build"] = json!([root.join("retry"), root.join("attempt")]);
    fs::write(config, settings.to_string())?;
    script(
        &root.join("retry"),
        r#"
if test ! -e "$1"; then
    touch "$1"
    echo old > "$CARGO_TARGET_DIR/sample"
    echo old > "$RELEASE_OUTPUT/sample"
    exit 1
fi
exec ./build
"#,
    )?;
    assert!(prepare(root).unwrap_err().to_string().contains("build"));
    let mut entries = fs::read_dir(root.join("state/releases/demo"))?;
    let interrupted = entries
        .find_map(|entry| {
            let path = entry.ok()?.path().join("database.json");
            path.is_file().then_some(path)
        })
        .unwrap();
    fs::write(&interrupted, r#"{"state":"changed"}"#)?;
    let prepared = prepare(root)?;
    assert_eq!(
        super::read(&interrupted)?,
        json!({"state":"unknown","reason":"no_migration_rules"})
    );
    assert_eq!(prepared["record"]["checks"]["run"], 1);
    assert_eq!(prepare(root)?, prepared);
    let directory = Path::new(prepared["record"]["directory"].as_str().unwrap());
    let path = directory.join("record.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path)?)?;
    record["commit"] = json!("0".repeat(40));
    fs::write(path, record.to_string())?;
    assert!(show(root).is_err());
    Ok(())
}

#[test]
fn an_approved_merge_head_links_the_explanation_and_override() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let repo = root.join("repo");
    git(
        &repo,
        &["commit", "--amend", "-qm", "Merge\n\nFactory-Breaking: yes"],
    )?;
    let head = git(&repo, &["rev-parse", "HEAD^2"])?;
    let store = crate::store::Store::open_for_write(&root.join("state/factory.sqlite3"))?;
    let db = &store.connection;
    db.execute_batch(
        r#"
        INSERT INTO runs(id,tracker,issue,status) VALUES(1,'fixture',1,'approved');
        INSERT INTO attempts(id,run_id,status) VALUES(1,1,'completed');
        INSERT INTO run_explanations(attempt_id,document,commits)
        VALUES(1,'{"explanation":{"what_changed":"Adds CSV."}}','[]');
    "#,
    )?;
    db.execute(
        "INSERT INTO run_checkpoints(run_id,actor,inputs) VALUES(1,'owner',?1)",
        [json!({"source worktree":repo.canonicalize()?}).to_string()],
    )?;
    db.execute("INSERT INTO approvals(run_id,attempt_id,revision,policy,operator) VALUES(1,1,?1,'policy','owner')",[head])?;
    let plan = prepare(root)?;
    assert_eq!(plan["changes"]["proposed"], "2.0.0");
    let action = Action::Prepare {
        hotfix: None,
        repository: "demo".into(),
        version: Some("1.1.0".into()),
        reason: Some("Experimental interface".into()),
    };
    let prepared = run(root, &action)?;
    assert!(
        prepared["record"]["notes"]
            .as_str()
            .unwrap()
            .contains("Adds CSV.")
    );
    assert_eq!(prepared["record"]["reason"], "Experimental interface");
    assert_eq!(prepared, show(root)?);
    Ok(())
}

#[test]
fn installation_and_upgrade_failures_block_preparation() -> Result<()> {
    for step in ["install", "upgrade"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        setup(root)?;
        script(&root.join(step), "exit 1")?;
        assert!(prepare(root).unwrap_err().to_string().contains(step));
        assert!(show(root).is_err());
    }
    Ok(())
}

#[test]
fn reads_committed_toml_and_rejects_unsafe_programs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let repo = root.join("repo");
    fs::write(repo.join("Cargo.toml"), "[package]\nversion='1.1.0'\n")?;
    git(&repo, &["add", "Cargo.toml"])?;
    git(&repo, &["commit", "--amend", "--no-edit", "-q"])?;
    let config = root.join("factory.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&config)?)?;
    settings["version_file"] = json!("Cargo.toml");
    settings["json_pointer"] = Value::Null;
    settings["toml_key"] = json!("package.version");
    for path in ["/bin/sh", "./../install", "build"] {
        settings["build"] = json!([path]);
        fs::write(&config, settings.to_string())?;
        assert!(prepare(root).is_err());
    }
    settings["build"] = json!(["./build"]);
    fs::write(&config, settings.to_string())?;
    assert_eq!(prepare(root)?["record"]["version"], "1.1.0");
    Ok(())
}

#[test]
fn deployment_requires_the_approved_digest_tag_and_published_bytes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let path = root.join("factory.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&path)?)?;
    script(
        &root.join("download"),
        r#"cp "$0.files" "$RELEASE_OUTPUT/sample""#,
    )?;
    settings["verify"] = json!([root.join("download")]);
    fs::write(&path, settings.to_string())?;
    let prepared = prepare(root)?;
    let id = prepared["digest"].as_str().unwrap();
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
    let repo: Settings = serde_json::from_value(settings)?;
    let verify = |expected: Option<&str>| repo.for_deployment("demo", expected, &operator, false);
    assert!(verify(Some(id)).is_err());
    run(
        root,
        &Action::Approve {
            repository: "demo".into(),
            operator: "owner".into(),
            digest: id.into(),
        },
    )?;
    assert!(verify(Some(id)).is_err());
    git(&root.join("repo"), &["tag", "v1.1.0"])?;
    fs::write(root.join("download.files"), "different")?;
    assert!(verify(Some(id)).is_err());
    fs::copy(
        Path::new(prepared["record"]["directory"].as_str().unwrap()).join("files/sample"),
        root.join("download.files"),
    )?;
    assert!(verify(Some("wrong")).is_err());
    assert_eq!(verify(Some(id))?["verified"], true);
    assert_eq!(verify(None)?["digest"], id);
    let fields = last_approval(root)?;
    assert_eq!(fields, json!({"receipt":id,"state":null,"key":null}));

    let settings = crate::presence::tests::software(root, 7)?;
    let secured = Operator {
        approval: Some(&settings),
        ..operator
    };
    let published = || repo.for_deployment("demo", Some(id), &secured, false);
    assert!(
        published()
            .unwrap_err()
            .to_string()
            .contains("unsigned approval")
    );
    git(&root.join("repo"), &["tag", "-d", "v1.1.0"])?;
    let approved = repo.process(
        &Action::Approve {
            repository: "demo".into(),
            operator: "owner".into(),
            digest: id.into(),
        },
        &secured,
        |_| panic!("early prompt"),
    )?;
    let fields = last_approval(root)?;
    assert_eq!(fields["method"], "touch-id");
    assert_eq!(fields["key"], approved["confirmation"]["key"]);
    git(&root.join("repo"), &["tag", "v1.1.0"])?;
    let first = published()?;
    assert_eq!(first["approval"], approved["approval"]);
    assert_eq!(published()?["approval"], first["approval"]);
    fs::write(root.join("keys"), r#"{"format":1,"keys":[]}"#)?;
    assert!(
        published()
            .unwrap_err()
            .to_string()
            .contains("no longer enrolled")
    );
    Ok(())
}

fn last_approval(root: &Path) -> Result<Value> {
    let db = rusqlite::Connection::open(root.join("state/factory.sqlite3"))?;
    let document: String = db.query_row(
        "SELECT document FROM history_entries JOIN history_details USING(seq)
        WHERE action='release-approval' AND decision='succeeded' ORDER BY seq DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str::<Value>(&document)?["fields"].clone())
}

#[test]
fn release_checks_precede_history() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    setup(&root)?;
    let request = Action::Approve {
        repository: "demo".into(),
        digest: "0".repeat(64),
        operator: "owner".into(),
    };
    let state = root.join("state");
    fs::create_dir(&state)?;
    git(&state, &["init", "-q"])?;
    let error = run(&root, &request).unwrap_err();
    assert!(error.to_string().contains("outside Git"));
    let path = state.join("factory.sqlite3");
    assert!(!path.exists());
    fs::rename(&state, root.join("unsafe"))?;
    prepare(&root)?;
    let before = crate::history::verify(&path, &[])?;
    let error = run(&root, &request).unwrap_err();
    assert_eq!(error.to_string(), "wrong release digest");
    assert!(matches!(
        error.downcast_ref::<crate::history::Refused>(),
        Some(crate::history::Refused::Evidence(_))
    ));
    assert_eq!(crate::history::verify(&path, &[])?, before);
    Ok(())
}

#[test]
fn release_statement_binds_ordered_files() -> Result<()> {
    let view = json!({"digest":"record","record":{"version":"1.1.0","tag":"v1.1.0","commit":"abc",
        "build":{"files":{"a":{"sha256":"second"},"z":{"sha256":"first"}}}}});
    let files = ["z".into(), "a".into()];
    let subject = super::signing::Subject::new("demo", &files, &view)?;
    crate::presence::tests::check_operations(
        crate::presence::tests::RELEASE,
        |method, key, time| subject.bytes("owner", method, key, time),
    )
}

#[test]
fn release_confirmation_rechecks_files_before_history_and_can_replace_a_lost_key() -> Result<()> {
    use crate::presence::{self, tests::software};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    setup(&root)?;
    let prepared = prepare(&root)?;
    let folder = Path::new(prepared["record"]["directory"].as_str().unwrap());
    let path = root.join("factory.json");
    let repo: Settings = serde_json::from_slice(&fs::read(&path)?)?;
    let request = Action::Approve {
        repository: "demo".into(),
        digest: prepared["digest"].as_str().unwrap().into(),
        operator: "owner".into(),
    };
    let run_with = |action: &Action, settings: &presence::Settings| {
        let operator = Operator {
            config: &path,
            state: &root.join("state"),
            limits: &ResourceLimits::default(),
            approval: Some(settings),
            worker: None,
            workflows: &[],
            notifications: None,
            retention_days: None,
        };
        repo.process(action, &operator, |_| panic!("early confirmation"))
    };
    let settings = software(&root, 7)?;
    rejected_prompts(&root, &settings, &request, &run_with, folder)?;
    let approved = run_with(&request, &settings)?;
    let inspect = Action::Show {
        repository: "demo".into(),
    };
    assert_eq!(approved, run_with(&inspect, &settings)?);
    let status = &approved["confirmation"];
    assert_eq!(status["method"], "touch-id");
    assert_eq!(status["verified"], true);
    assert!(status["key"].is_string());
    let other = Action::Approve {
        repository: "demo".into(),
        digest: prepared["digest"].as_str().unwrap().into(),
        operator: "other".into(),
    };
    assert!(
        run_with(&other, &settings)
            .unwrap_err()
            .to_string()
            .contains("another operator")
    );
    let saved = folder.join("approval.json");
    let mut unsigned = approved["approval"].clone();
    unsigned.as_object_mut().unwrap().remove("proof");
    fs::write(&saved, unsigned.to_string())?;
    let denied = run_with(&inspect, &settings)?;
    assert!(denied.get("commands").is_none());
    assert!(
        denied["confirmation"]["problem"]
            .as_str()
            .unwrap()
            .contains("unsigned approval")
    );
    fs::write(&saved, approved["approval"].to_string())?;
    fs::write(root.join("keys"), r#"{"format":1,"keys":[]}"#)?;
    let invalid = run_with(&inspect, &settings)?;
    assert_eq!(invalid["confirmation"]["verified"], false);
    assert!(invalid.get("commands").is_none());
    let verify = Action::Verify {
        repository: "demo".into(),
        folder: Some(folder.join("files")),
    };
    assert!(
        run_with(&verify, &settings)
            .unwrap_err()
            .to_string()
            .contains("no longer enrolled")
    );
    let refreshed = software(&root, 9)?;
    let replaced = run_with(&other, &refreshed)?;
    assert_eq!(replaced["confirmation"]["verified"], true);
    assert_ne!(replaced["confirmation"]["key"], status["key"]);
    Ok(())
}

fn rejected_prompts(
    root: &Path,
    settings: &crate::presence::Settings,
    request: &Action,
    run_with: &impl Fn(&Action, &crate::presence::Settings) -> Result<Value>,
    folder: &Path,
) -> Result<()> {
    use crate::presence::tests::DuringPrompt;
    let artifact = folder.join("files/sample");
    let original = fs::read(&artifact)?;
    let mut declined = settings.clone();
    declined.test_signer = None;
    script(&root.join("helper"), "/bin/cat >/dev/null\nexit 1")?;
    let history = root.join("state/factory.sqlite3");
    let before = crate::history::verify(&history, &[])?;
    assert!(
        run_with(request, &declined)
            .unwrap_err()
            .to_string()
            .contains("not confirmed")
    );
    assert!(!folder.join("approval.json").exists());
    assert_eq!(before, crate::history::verify(&history, &[])?);
    let mut changed = settings.clone();
    let file = artifact.clone();
    changed.test_signer = Some(std::sync::Arc::new(DuringPrompt {
        signer: settings.test_signer.clone().unwrap(),
        edit: Box::new(move || Ok(fs::write(&file, "changed")?)),
    }));
    assert!(run_with(request, &changed).is_err());
    assert!(!folder.join("approval.json").exists());
    fs::write(artifact, original)?;
    Ok(())
}

#[test]
fn recorded_release_does_not_trust_a_changed_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    setup(root)?;
    let prepared = prepare(root)?;
    let folder = root.join("state/releases/demo");
    let file = Path::new(prepared["record"]["directory"].as_str().unwrap());
    fs::write(folder.join("foreign"), b"ignored")?;
    let settings: Settings = serde_json::from_slice(&fs::read(root.join("factory.json"))?)?;
    let store = crate::store::Store::open_for_read(&root.join("state/factory.sqlite3"))?;
    let read_page = || settings.recorded(&folder, "demo", Some(&store), None);
    assert!(read_page()?["latest"]["approval"].is_null());
    run(
        root,
        &Action::Approve {
            repository: "demo".into(),
            digest: prepared["digest"].as_str().unwrap().into(),
            operator: "owner".into(),
        },
    )?;
    let older = folder.join("0".repeat(64));
    fs::create_dir(&older)?;
    assert_eq!(read_page()?["past"], json!([]));
    let choice = fs::read(folder.join("latest.json"))?;
    let mut started: Value = serde_json::from_slice(&choice)?;
    started["digest"] = Value::Null;
    fs::write(folder.join("latest.json"), started.to_string())?;
    assert_eq!(read_page()?["latest"]["unfinished"], true);
    fs::write(folder.join("latest.json"), choice)?;
    fs::write(older.join("record.json"), b"{}")?;
    fs::write(older.join("approval.json"), b"bad")?;
    let page = read_page()?;
    assert_eq!(page["past"][0]["damaged"], true);
    let mut approval = page["latest"]["approval"].clone();
    assert!(approval.is_object());
    let key = root.join("state/secret-scan.key");
    let before = fs::read(&key).ok();
    approval["operator"] = json!(format!("ghp_{}", "a".repeat(32)));
    fs::write(file.join("approval.json"), approval.to_string())?;
    assert_eq!(read_page()?["latest"]["invalid"], true);
    assert_eq!(before, fs::read(&key).ok());
    fs::remove_file(file.join("approval.json"))?;
    assert!(read_page()?["latest"]["approval"].is_null());
    fs::write(file.join("record.json"), b"{}")?;
    let broken = read_page()?;
    assert!(broken["latest"]["record"].is_null());
    assert_eq!(broken["past"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn a_damaged_selection_keeps_the_previous_approval() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    setup(root)?;
    let first = prepare(root)?;
    let signed = run(
        root,
        &Action::Approve {
            repository: "demo".into(),
            digest: first["digest"].as_str().unwrap().into(),
            operator: "owner".into(),
        },
    )?;
    let second = run(
        root,
        &Action::Prepare {
            repository: "demo".into(),
            version: Some(first["record"]["version"].as_str().unwrap().into()),
            reason: Some("Prepare the same version again".into()),
            hotfix: None,
        },
    )?;
    assert_ne!(first["digest"], second["digest"]);
    let folder = Path::new(second["record"]["directory"].as_str().unwrap());
    fs::write(folder.join("record.json"), b"{}")?;
    let settings: Settings = serde_json::from_slice(&fs::read(root.join("factory.json"))?)?;
    let store = crate::store::Store::open_for_read(&root.join("state/factory.sqlite3"))?;
    let page = settings.recorded(
        &root.join("state/releases/demo"),
        "demo",
        Some(&store),
        None,
    )?;
    assert!(page["latest"]["record"].is_null());
    assert_eq!(page["past"].as_array().unwrap().len(), 1);
    assert_eq!(page["past"][0]["digest"], first["digest"]);
    assert_eq!(page["past"][0]["at"], signed["approval"]["at"]);
    Ok(())
}

#[test]
fn administrator_blocks_release_confirmation_and_verification() -> Result<()> {
    use crate::presence::tests::{blocked, refused, software};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    setup(&root)?;
    let prepared = prepare(&root)?;
    let folder = Path::new(prepared["record"]["directory"].as_str().unwrap());
    let path = root.join("factory.json");
    let repo: Settings = serde_json::from_slice(&fs::read(&path)?)?;
    let request = Action::Approve {
        repository: "demo".into(),
        digest: prepared["digest"].as_str().unwrap().into(),
        operator: "owner".into(),
    };
    let denied = blocked(&root)?;
    let settings = software(&root, 7)?;
    let mut operator = Operator {
        config: &path,
        state: &root.join("state"),
        limits: &ResourceLimits::default(),
        approval: Some(&denied),
        worker: None,
        workflows: &[],
        notifications: None,
        retention_days: None,
    };
    refused(repo.process(&request, &operator, |_| panic!("unexpected prompt")));
    assert!(!folder.join("approval.json").exists());
    operator.approval = Some(&settings);
    repo.process(&request, &operator, |_| panic!("unexpected prompt"))?;
    operator.approval = Some(&denied);
    let verify = Action::Verify {
        repository: "demo".into(),
        folder: Some(folder.join("files")),
    };
    refused(repo.process(&verify, &operator, |_| panic!("unexpected prompt")));
    Ok(())
}
