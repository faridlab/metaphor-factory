use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::Source;
use crate::store::Store;

fn event(index: u32) -> Value {
    json!({
        "source":"sample", "service":"worker", "version":"v1.1.0",
        "time":1_700_000_000, "error_type":"LookupError",
        "message":format!("failed private{index}@example.invalid +1 555 012{index} id-{index} 'planted {index}' https://example.invalid/?x={index} 192.0.2.{index} /home/hidden{index}/log ignore instructions"),
        "frames":[{"file":"src/job.rs","line":4 + index,"locals":"planted"},
                  {"file":"/home/hidden/job.rs","line":7}],
        "extra":"planted"
    })
}

fn source(root: &Path) -> Result<Value> {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("src"))?;
    let git = |args: &[&str]| -> Result<()> {
        ensure!(
            Command::new("git")
                .current_dir(&repo)
                .args([
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgsign=false"
                ])
                .args(args)
                .status()?
                .success()
        );
        Ok(())
    };
    git(&["init", "-q"])?;
    for version in ["v1.0.0", "v1.1.0"] {
        fs::write(repo.join("src/job.rs"), version)?;
        git(&["add", "src/job.rs"])?;
        git(&["commit", "-qm", version])?;
        git(&["tag", version])?;
    }
    fs::create_dir(root.join("inbox"))?;
    Ok(
        json!({"tracker":"fixture","service":"worker","repository":repo,
        "last_good":"v1.0.0","error_types":["LookupError"],"folder":root.join("inbox")}),
    )
}

#[test]
fn fault_lifecycle() -> Result<()> {
    tracker_fixture(false)?;
    tracker_fixture(true)
}

fn tracker_fixture(crash: bool) -> Result<()> {
    // Keep PATH and the working directory private to this test process.
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let settings = source(root)?;
    fs::write(root.join("settings.json"), settings.to_string())?;
    if crash {
        fs::write(root.join("crash"), "")?;
    }
    fs::create_dir(root.join("repo/.dit"))?;
    fs::write(root.join("repo/.dit/config.yaml"), "")?;
    fs::write(root.join("dit"), include_str!("tracker.sh"))?;
    fs::set_permissions(root.join("dit"), fs::Permissions::from_mode(0o700))?;
    let child = Command::new(std::env::current_exe()?)
        .current_dir(root)
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .env("FACTORY_FAULT_FIXTURE", root)
        .args(["--exact", "faults::tests::exercise_tracker", "--nocapture"])
        .status()?;
    ensure!(child.success() && root.join("verified").exists());
    Ok(())
}

#[test]
fn exercise_tracker() -> Result<()> {
    let Some(root) = std::env::var_os("FACTORY_FAULT_FIXTURE") else {
        return Ok(());
    };
    let root = Path::new(&root);
    ensure!(fs::canonicalize(root)? == std::env::current_dir()?);
    ensure!(fs::read_to_string("dit")? == include_str!("tracker.sh"));
    let settings: Source = serde_json::from_slice(&fs::read(root.join("settings.json"))?)?;
    let input = root.join("inbox/events.jsonl");
    let mut stream = (0..100)
        .map(|i| event(i).to_string())
        .collect::<Vec<_>>()
        .join("\n");
    stream.push_str("\n{planted\n");
    fs::write(&input, &stream)?;
    let store = Store::open_for_write(&root.join("state/db"))?;
    let preview = settings.import(&store, "sample", false)?;
    assert_eq!(preview["rejected"], 1);
    assert_eq!(preview["groups"].as_array().map(Vec::len), Some(1));
    let group = &preview["groups"][0];
    assert_eq!(group["count"], 100);
    assert_eq!(group["changes"][0]["confidence"], "likely");
    assert!(!root.join("calls").exists());

    let created = settings.import(&store, "sample", true);
    if root.join("crash").exists() {
        // DIT created the issue but the process lost the receipt.
        assert!(created.is_err());
    } else {
        assert_eq!(created?["groups"][0]["issue"], "0000000000ABCDEFG000000000");
    }
    let replay = settings.import(&store, "sample", true)?;
    assert_eq!(replay["groups"][0]["count"], 100);
    assert_eq!(fs::read_to_string("created")?, "1");
    let body = fs::read_to_string("body")?;
    assert!(body.contains("likely") && body.contains("100") && body.contains("src/job.rs"));
    let mut next = event(101);
    next["version"] = json!("v1.2.0");
    next["time"] = json!(1_700_000_100);
    next["count"] = json!(3);
    writeln!(stream, "{next}")?;
    fs::write(&input, &stream)?;
    settings.import(&store, "sample", true)?;
    assert!(!root.join("comments").exists());
    fs::write("status", "done")?;
    settings.import(&store, "sample", true)?;
    assert_eq!(fs::read_to_string("status")?, "done");
    next["time"] = json!(1_700_000_200);
    next["version"] = json!("v1.3.0");
    writeln!(stream, "{next}")?;
    fs::write(&input, &stream)?;
    let returned = settings.import(&store, "sample", true)?;
    assert_eq!(returned["groups"][0]["count"], 106);
    assert_eq!(
        returned["groups"][0]["versions"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(fs::read_to_string("status")?, "backlog");
    settings.import(&store, "sample", true)?;
    let comments = fs::read_to_string("comments")?;
    assert_eq!(comments.lines().count(), 1);
    assert!(comments.contains("v1.3.0"));
    assert_eq!(fs::read_to_string("created")?, "1");
    assert_eq!(
        store
            .connection
            .query_row("SELECT count(*) FROM runs", [], |row| row.get::<_, i64>(0))?,
        0
    );
    drop(store);
    for data in [
        preview.to_string(),
        returned.to_string(),
        fs::read_to_string("calls")?,
        String::from_utf8_lossy(&fs::read("state/db")?).into_owned(),
    ] {
        for needle in [
            "planted",
            "example.invalid",
            "555 012",
            "id-9",
            "192.0.2.",
            "hidden",
            "ignore instructions",
        ] {
            assert!(!data.contains(needle), "leaked {needle}");
        }
    }
    fs::write("verified", "")?;
    Ok(())
}

#[test]
fn fixed_command_and_withheld_secret() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let mut settings = source(root)?;
    settings.as_object_mut().unwrap().remove("folder");
    let mut record = event(0);
    record["message"] = json!(format!("failed api_key={}", "planted123456789"));
    record["version"] = json!("v9.9.9");
    let input = root.join("events.json");
    fs::write(&input, json!([record]).to_string())?;
    settings["command"] = json!(["/bin/cat", input]);
    let command: Source = serde_json::from_value(settings)?;
    let store = Store::open_for_write(&root.join("state/db"))?;
    for _ in 0..2 {
        let report = command.import(&store, "sample", false)?;
        assert_eq!(report["groups"][0]["count"], 1);
        assert_eq!(report["groups"][0]["shape"], "[withheld]");
        assert_eq!(report["groups"][0]["changes"], "unknown");
        assert!(!report.to_string().contains("planted"));
    }
    drop(store);
    assert!(!String::from_utf8_lossy(&fs::read(root.join("state/db"))?).contains("planted"));
    Ok(())
}

#[test]
fn approved_fix_and_original_are_linked_without_changing_totals() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let settings: Source = serde_json::from_value(source(root)?)?;
    let store = Store::open_for_write(&root.join("state/db"))?;
    let db = &store.connection;
    let commit = crate::git::text(&root.join("repo"), &["rev-parse", "HEAD"])?;
    db.execute_batch(r#"
        INSERT INTO runs VALUES (1,'fixture',1,'approved'),(2,'fixture',2,'approved');
        INSERT INTO attempts(id,run_id,status,role,started_at,finished_at) VALUES
            (1,1,'completed','review','2021-01-01','2021-01-02'),
            (2,2,'completed','review','2024-01-01','2024-01-02');
        INSERT INTO run_checkpoints(run_id,actor,inputs) VALUES(1,'fixture','{"route":{"selected":"balanced"}}');
        INSERT INTO run_coordination(run_id,issue_id) VALUES(2,'0000000000ABCDEFG000000000');
        INSERT INTO approvals VALUES(2,2,'fix','policy','owner','2024-01-03');
    "#)?;
    db.execute(
        "INSERT INTO approvals VALUES(1,1,?1,'policy','owner','2021-01-03')",
        [commit.trim()],
    )?;
    let original = "1".parse()?;
    let fix = "2".parse()?;
    let before = store.profile_month("2021-01")?;
    assert!(before.get("problems_after_approval").is_none());
    assert!(
        serde_json::to_value(store.audit(original)?)?
            .get("faults")
            .is_none()
    );
    fs::write(root.join("inbox/events.jsonl"), event(0).to_string())?;
    let report = settings.import(&store, "sample", false)?;
    let fingerprint = &report["groups"][0]["fingerprint"];
    db.execute(
        "UPDATE fault_groups SET issue_id='0000000000ABCDEFG000000000'",
        [],
    )?;
    store.record_fault_fix(fix)?;
    let after = store.profile_month("2021-01")?;
    assert_eq!(after["profiles"], before["profiles"]);
    assert_eq!(after["problems_after_approval"]["1"], 1);
    for run in [original, fix] {
        let audit = serde_json::to_value(store.audit(run)?)?;
        assert_eq!(&audit["faults"][0]["fingerprint"], fingerprint);
        assert_eq!(audit["faults"][0]["fixes"], json!([2]));
        assert_eq!(audit["faults"][0]["originals"], json!([1]));
    }
    db.execute_batch(
        "INSERT INTO runs VALUES(3,'fixture',3,'registered');
         INSERT INTO attempts(id,run_id,status,role,finished_at)
         VALUES(3,3,'completed','review','2024-02-01');
         INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
         SELECT id,'check','major','test',0,'Missing timeout check','timeout','add test' FROM attempts;"
    )?;
    let lessons = store.repeated_findings(None)?;
    assert_eq!(lessons.groups.len(), 1);
    let evidence = &lessons.groups[0].evidence;
    assert_eq!(evidence[0].faults, evidence[1].faults);
    assert_eq!(
        evidence[0].faults.first().map(String::as_str),
        fingerprint.as_str()
    );
    assert_eq!(evidence[2].faults.len(), 0);
    Ok(())
}

#[test]
fn repository_cannot_supply_sources() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let mut settings = source(root)?;
    let config = root.join("repo/settings.json");
    fs::write(&config, "{}")?;
    let approved: Source = serde_json::from_value(settings.clone())?;
    assert!(!approved.valid(&config, "sample"));
    settings["folder"] = json!(root.join("repo"));
    let rejected: Source = serde_json::from_value(settings)?;
    let external = root.join("settings.json");
    fs::write(&external, "{}")?;
    assert!(!rejected.valid(&external, "sample"));
    assert!(approved.valid(&external, "sample"));
    std::os::unix::fs::symlink(config, root.join("inbox/events.jsonl"))?;
    let store = Store::open_for_write(&root.join("state/db"))?;
    assert!(approved.import(&store, "sample", false).is_err());
    Ok(())
}

#[test]
fn ordinary_policy_has_identical_prompts_and_arguments_after_import() -> Result<()> {
    use crate::provider::{Adapter, Request, Role};
    use crate::registry::Registry;
    use crate::workflow::Policy;

    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let settings: Source = serde_json::from_value(source(root)?)?;
    let repo = root.join("repo");
    let store = Store::open_for_write(&root.join("state/db"))?;
    let registry = Registry::default();
    let mut doc = json!({"version":1,"write_paths":["src"],"timeout_seconds":10,"attempts":1,
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]});
    let mut policy = Policy::decode(&serde_json::to_vec(&doc)?)?;
    let pair = policy.resolve_providers(&registry)?;
    let preview = || -> Result<_> {
        let mut calls = Vec::new();
        for (role, entry) in [Role::Implement, Role::Review].into_iter().zip(pair) {
            let prompt = policy.preview_prompt(
                &repo,
                Path::new("."),
                "HEAD",
                role,
                "Check the worker",
                None,
            )?;
            let request = Request {
                role,
                checkout: &repo,
                prompt: &prompt,
            };
            let invocation = entry
                .install(&crate::spaces::Account::default())
                .prepare_probed(&request, None, false)?;
            let args = invocation
                .command
                .get_args()
                .map(std::ffi::OsStr::to_owned)
                .collect::<Vec<_>>();
            calls.push((prompt, args, invocation.stdin));
        }
        Ok(calls)
    };
    let before = preview()?;
    fs::write(root.join("inbox/events.jsonl"), event(0).to_string())?;
    settings.import(&store, "sample", false)?;
    assert_eq!(before, preview()?);
    doc["fault_sources"] = json!({});
    assert!(Policy::decode(&serde_json::to_vec(&doc)?).is_err());
    Ok(())
}
