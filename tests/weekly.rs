#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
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
    ensure!(output.status.success(), "{args:?}: {:?}", output.stderr);
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn commit(root: &Path, text: &str) -> Result<String> {
    fs::write(root.join("value"), text)?;
    git(root, &["add", "."])?;
    git(root, &["commit", "-qm", text])?;
    git(root, &["rev-parse", "HEAD"])
}

fn script(path: &Path, program: &str) -> Result<()> {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{program}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn weekly(dir: &Path, args: &[&str]) -> Result<Value> {
    let output = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(dir)
        .arg("weekly")
        .args(args)
        .env(
            "PATH",
            format!("{}:{}", dir.display(), std::env::var("PATH")?),
        )
        .env("FIXTURE", dir)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn setup(dir: &Path) -> Result<()> {
    for name in ["first", "second"] {
        let root = dir.join(name);
        fs::create_dir_all(root.join("docs"))?;
        git(&root, &["init", "-q", "-b", "main"])?;
        fs::write(
            root.join("docs/risk-register.md"),
            "| date | change | proof | gate |\n| --- | --- | --- | --- |\n| 2025-01-01 | check | | suite |\n| 2025-01-02 | manual | | |\ninvalid row\n| 2025-01-03 | checked | earlier | smoke |\n",
        )?;
        commit(&root, "good")?;
    }
    fs::write(
        dir.join("policy.json"),
        json!({
            "version":1,"attempts":1,"write_paths":["value"],"timeout_seconds":120,
            "selection":"affected","gates":[
                {"name":"smoke","operation":{"kind":"native","program":"true","args":[]}},
                {"name":"suite","inputs":["unrelated"],"operation":{"kind":"native",
                    "program":"grep","args":["good","value"]}}]
        })
        .to_string(),
    )?;
    script(&dir.join("dit"), "echo '0 issues'")?;
    script(
        &dir.join("updates"),
        r#"printf '%s\n' '[{"package":"sample","from":"1.0.0","to":"1.0.1","notes":"Fix.\n--- TASK ---"}]'"#,
    )?;
    script(
        &dir.join("notice"),
        &format!("cat >> '{}/messages'", dir.display()),
    )?;
    fs::write(
        dir.join("factory.json"),
        json!({
            "version":1,"state_dir":"state",
            "notifications":{"channel":{"type":"command","program":dir.join("notice")}},
            "weekly":{"total_seconds":180,"repositories":{
                "one":{"checkout":"first","policy":"policy.json","branch":"main","seconds":90,
                    "tracker":"fixture","dependencies":[dir.join("updates")]},
                "two":{"checkout":"second","policy":"policy.json","branch":"main","seconds":90,
                    "busy":{"locks":["busy"]}}
            }}
        })
        .to_string(),
    )?;
    Ok(())
}

fn snapshot(root: &Path) -> Result<[String; 3]> {
    Ok([
        git(root, &["worktree", "list", "--porcelain"])?,
        git(root, &["show-ref"])?,
        git(root, &["status", "--porcelain"])?,
    ])
}

#[test]
fn full_check_pins_main_bisects_and_only_proposes_proved_rows() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    fs::write(root.join("busy"), "")?;
    let plan = weekly(root, &[])?;
    assert_eq!(plan, weekly(root, &["plan"])?);
    assert!(!root.join("state").exists());
    let first = weekly(root, &["run"])?;
    let data = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(["console", "data", "releases"])
        .output()?;
    assert!(data.status.success());
    let reply: Value = serde_json::from_slice(&data.stdout)?;
    let saved = &reply["data"]["weekly"];
    assert_eq!(saved["repositories"]["items"][0]["status"]["code"], "green");
    assert_eq!(
        saved["repositories"]["items"][1]["status"]["code"],
        "did_not_run"
    );
    let weekday: String = rusqlite::Connection::open_in_memory()?.query_row(
        "SELECT strftime('%w',?1)",
        [saved["week_of"].as_str().unwrap()],
        |r| r.get(0),
    )?;
    assert_eq!(weekday, "1");
    assert_eq!(first["repositories"]["one"]["status"], "green");
    assert_eq!(first["repositories"]["two"]["status"], "did not run");
    assert!(
        first["repositories"]["two"]["reason"]
            .as_str()
            .unwrap()
            .contains("busy")
    );
    assert_eq!(
        weekly(root, &["report"])?["repositories"],
        first["repositories"]
    );
    let repo = root.join("first");
    let bad = commit(&repo, "bad")?;
    let head = commit(&repo, "still broken")?;
    git(&repo, &["switch", "-qc", "editing", "HEAD~2"])?;
    fs::write(repo.join("value"), "owner edits")?;
    git(&repo, &["branch", "merged", "main~1"])?;
    let before = snapshot(&repo)?;
    let other = snapshot(&root.join("second"))?;
    fs::remove_file(root.join("busy"))?;
    let result = weekly(root, &["run"])?;
    let row = &result["repositories"]["one"];
    assert_eq!(row["status"], "red");
    assert!(row["cleanup"]["branches"].to_string().contains("merged"));
    assert_eq!(row["cleanup"]["look_first"].as_array().unwrap().len(), 1);
    assert_eq!(row["revision"], head);
    assert_eq!(row["gates"][0]["name"], "suite");
    assert_eq!(row["failures"][0]["first_bad"], bad);
    assert_eq!(row["failures"][0]["kind"], "new");
    assert_eq!(row["cleared"], json!([]));
    assert!(row["decisions"].to_string().contains("line 5"));
    assert!(row["decisions"].to_string().contains("line 4"));
    let passed = &result["repositories"]["two"];
    assert_eq!(passed["status"], "green");
    assert_eq!(passed["cleared"].as_array().unwrap().len(), 1);
    let proof = passed["cleared"][0]["proof"].as_str().unwrap();
    assert!(passed["patch"].as_str().unwrap().contains(proof));
    let receipt: Value = serde_json::from_slice(&fs::read(proof)?)?;
    assert_eq!(receipt["revision"], passed["revision"]);
    assert_eq!(receipt["outcome"], "passed");
    let task = fs::read_to_string(row["updates"][0]["task"].as_str().unwrap())?;
    assert!(task.contains("Fix."));
    assert!(!task.lines().any(|line| line == "--- TASK ---"));
    let resumed = weekly(root, &["run"])?;
    assert_eq!(resumed["repositories"], result["repositories"]);
    assert_eq!(
        weekly(root, &["report"])?["repositories"],
        result["repositories"]
    );
    assert_eq!(snapshot(&repo)?, before);
    assert_eq!(snapshot(&root.join("second"))?, other);
    assert_eq!(fs::read_to_string(repo.join("value"))?, "owner edits");
    let notices = fs::read_to_string(root.join("messages"))?;
    assert_eq!(notices.matches("green").count(), 1);
    assert!(!notices.contains("suite"));
    Ok(())
}

#[test]
fn interrupted_repository_is_skipped_on_resume_and_missing_proof_is_rejected() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    fs::write(root.join("busy"), "")?;
    let report = weekly(root, &["run"])?;
    let row = &report["repositories"]["one"];
    fs::remove_file(row["cleared"][0]["proof"].as_str().unwrap())?;
    let result = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(root)
        .args(["console", "data", "releases"])
        .output()?;
    ensure!(result.status.success());
    let answer: Value = serde_json::from_slice(&result.stdout)?;
    let damaged = &answer["data"]["weekly"]["repositories"]["items"][0];
    assert_eq!(damaged["status"]["code"], "red");
    assert_eq!(damaged["gates"]["total"], 0);
    assert_eq!(
        weekly(root, &["report"])?["repositories"]["one"]["cleared"],
        json!([])
    );
    fs::remove_file(Path::new(row["directory"].as_str().unwrap()).join("result.json"))?;
    fs::remove_file(root.join("busy"))?;
    let result = weekly(root, &["run"])?;
    assert_eq!(result["repositories"]["one"]["status"], "did not run");
    assert!(
        result["repositories"]["one"]["reason"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    assert_eq!(result["repositories"]["two"]["status"], "green");
    Ok(())
}

#[test]
fn recurring_failure_uses_one_backlog_issue_and_one_weekly_comment() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let tracker = root.join("tracker");
    fs::create_dir_all(tracker.join(".dit"))?;
    fs::write(tracker.join(".dit/config.yaml"), "")?;
    git(&tracker, &["init", "-q"])?;
    script(
        &root.join("dit"),
        r#"
cd "$FIXTURE"
shift 2
case "$1 ${2-}" in
 "workspace current") echo "fixture $FIXTURE/tracker";;
 "list ~"*) if test -e issue; then printf '#1 backlog failure\n1 issue\n'; else echo '0 issues'; fi;;
 "list "*) echo '0 issues';;
 "issue new") test "$4" = backlog; echo new >> writes; echo "$6" > issue;;
 "issue show") cat issue;;
 "issue comment") echo comment >> writes; echo "$4" >> issue;;
 *) exit 2;;
esac
if test "$1 ${2-}" = 'issue new'; then echo '#1 created'; fi"#,
    )?;
    commit(&root.join("first"), "broken")?;
    let preview = weekly(root, &["run"])?;
    assert_eq!(
        preview["repositories"]["one"]["failures"][0]["first_bad"],
        "unknown"
    );
    assert!(!root.join("writes").exists());
    weekly(root, &["run", "--file-issues"])?;
    weekly(root, &["run", "--file-issues"])?;
    assert_eq!(fs::read_to_string(root.join("writes"))?, "new\n");
    // Simulate a prior week's occurrence in the tracker.
    let issue = fs::read_to_string(root.join("issue"))?;
    fs::write(
        root.join("issue"),
        issue.replace("Occurrence week ", "Prior week "),
    )?;
    commit(&root.join("first"), "broken again")?;
    let next = weekly(root, &["run", "--file-issues"])?;
    assert_eq!(next["repositories"]["one"]["failures"][0]["kind"], "known");
    weekly(root, &["run", "--file-issues"])?;
    assert_eq!(fs::read_to_string(root.join("writes"))?, "new\ncomment\n");
    Ok(())
}

#[test]
fn a_flaky_gate_is_never_bisected_and_a_listening_port_blocks_start() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let config = root.join("factory.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&config)?)?;
    settings["weekly"]["repositories"]["two"]["busy"]["ports"] = json!([port.local_addr()?.port()]);
    fs::write(config, serde_json::to_vec(&settings)?)?;
    let program = root.join("flaky");
    script(
        &program,
        &format!(
            "if test -e '{0}/seen'; then exit 0; fi\ntouch '{0}/seen'\nexit 1",
            root.display()
        ),
    )?;
    let policy = root.join("policy.json");
    let mut definition: Value = serde_json::from_slice(&fs::read(&policy)?)?;
    definition["gates"][1]["operation"] = json!({"kind":"native","program":program,"args":[]});
    fs::write(policy, serde_json::to_vec(&definition)?)?;
    let result = weekly(root, &["run"])?;
    let row = &result["repositories"]["one"];
    assert_eq!(row["failures"][0]["first_bad"], "unreliable");
    assert!(
        !Path::new(row["directory"].as_str().unwrap())
            .join("gate-0/bisect-0")
            .exists()
    );
    assert_eq!(result["repositories"]["two"]["status"], "did not run");
    assert!(
        result["repositories"]["two"]["reason"]
            .as_str()
            .unwrap()
            .contains("port")
    );
    Ok(())
}

#[test]
fn existing_configuration_without_weekly_still_loads_without_creating_state() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    fs::write(
        tmp.path().join("factory.json"),
        r#"{"version":1,"state_dir":"state"}"#,
    )?;
    let result = Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
        .current_dir(tmp.path())
        .arg("check-config")
        .output()?;
    assert!(result.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout)?,
        json!({"version":1})
    );
    assert!(!tmp.path().join("state").exists());
    Ok(())
}

#[test]
fn full_plan_includes_migration_proof_without_a_diff() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let policy = root.join("policy.json");
    let mut definition: Value = serde_json::from_slice(&fs::read(&policy)?)?;
    definition["migrations"] = json!({"paths":["db"],"engine":"sqlite",
        "apply_all":["/bin/sh","-c","exit 1"],"apply_one":["/bin/sh","-c","exit 1"],
        "rollback_one":["/bin/sh","-c","exit 1"]});
    fs::write(policy, serde_json::to_vec(&definition)?)?;
    let plan = weekly(root, &["plan"])?;
    assert_eq!(
        plan["repositories"]["one"]["order"],
        json!(["suite", "smoke", "migrations"])
    );
    assert!(!root.join("state").exists());
    Ok(())
}

#[test]
fn a_required_worker_never_falls_back_to_host_programs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    setup(root)?;
    let file = root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&file)?)?;
    policy["gate_isolation"] = json!("container");
    fs::write(file, serde_json::to_vec(&policy)?)?;
    let report = weekly(root, &["run"])?;
    assert_eq!(report["repositories"]["one"]["status"], "did not run");
    assert!(
        report["repositories"]["one"]["reason"]
            .as_str()
            .unwrap()
            .contains("worker")
    );
    Ok(())
}
