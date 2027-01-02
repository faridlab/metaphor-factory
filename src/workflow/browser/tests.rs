use super::*;
use crate::workflow::Policy;
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU16, Ordering};
use std::{fs, net::TcpListener};

fn config(exe: &Path, page: &str) -> Value {
    json!({"executable":exe, "address":"http://127.0.0.1:{port}",
        "start":["/usr/bin/python3","-I",concat!(env!("CARGO_MANIFEST_DIR"),"/tests/fixtures/browser_app.py")],
        "ready_path":"/ready","ready_timeout_seconds":60, "paths":["web"],
        "pages":[{"steps":[{"open":page}]}],
        "allow":[{"path":"/broken/optional","status":404}]})
}

#[test]
fn only_trusted_short_local_walks() -> Result<()> {
    let mut policy = json!({"version":1,"attempts":1,"timeout_seconds":10,
        "write_paths":["web"], "slot":{"first_port":24000,"count":1,"ports_per_slot":1},
        "gates":[{"name":"unit","operation":{"kind":"native","program":"true","args":[]}}],
        "browser":config(Path::new("/bin/true"),"/")});
    let decode = |p: &Value| Policy::decode(p.to_string().as_bytes());
    let plan = serde_json::to_value(decode(&policy)?.plan())?;
    assert!(
        plan["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "browser")
    );
    for address in [
        "http://outside.invalid:{port}",
        "http://127.0.0.1:{port}@outside.invalid",
        "http://127.1:{port}",
        "http://127.0.0.1:80",
        "file:///tmp",
    ] {
        policy["browser"]["address"] = json!(address);
        assert!(decode(&policy).is_err());
    }
    policy["browser"]["address"] = json!("http://app.test:{port}");
    assert!(decode(&policy).is_err());
    policy["browser"]["test_hosts"] = json!(["app.test"]);
    let mut valid = decode(&policy)?;
    let root = tempfile::tempdir()?;
    let file = root.path().join("policy");
    fs::write(&file, policy.to_string())?;
    assert!(valid.bind_path(root.path(), &file).is_err());
    for step in [
        json!({"open":"//outside.invalid"}),
        json!({"script":"alert(1)"}),
        json!({"open":"/\\outside.invalid"}),
    ] {
        policy["browser"]["pages"][0]["steps"] = json!([step]);
        assert!(decode(&policy).is_err());
    }
    policy["browser"]["pages"][0]["steps"] = json!(vec![json!({"open":"/"}); 30]);
    assert!(decode(&policy).is_err());
    Ok(())
}

fn fake(dir: &Path, path: &str) -> Result<Settings> {
    let exe = dir.join("chrome");
    fs::write(
        &exe,
        include_str!("../../../tests/fixtures/browser_pipe.py"),
    )?;
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700))?;
    Ok(serde_json::from_value(config(&exe, path))?)
}

// The system hands out ports above this range to any program, so a port that was
// free a moment ago can be taken before the app starts.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // Test processes that start together have neighbouring IDs, so each gets a block.
    let start = u16::try_from(std::process::id() % 250 * 32).unwrap_or_default();
    loop {
        let port = 20000 + (start + NEXT.fetch_add(1, Ordering::Relaxed)) % 8000;
        let address = ("127.0.0.1", port);
        // On macOS a bind succeeds next to a listener on all addresses.
        if TcpStream::connect(address).is_err() && TcpListener::bind(address).is_ok() {
            return port;
        }
    }
}

fn exercise(settings: &Settings, dir: &Path, cancel: &AtomicBool) -> Result<Report> {
    let port = free_port();
    let mut report = Report::default();
    settings.walk(
        dir,
        dir,
        port,
        cancel,
        Duration::from_secs(120),
        &mut report,
    )?;
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    Ok(report)
}

#[test]
fn backend_change_needs_no_browser_evidence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let settings = fake(dir, "/")?;
    assert!(!settings.needed(&[PathBuf::from("webservice/lib.rs")]));
    assert!(settings.needed(&[PathBuf::from("web/view.html")]));
    assert!(!dir.join("chrome.profile").exists());
    Ok(())
}

#[test]
fn scripted_pipe_records_private_screenshots_and_scoped_failures() -> Result<()> {
    for path in ["/", "/broken"] {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let report = exercise(&fake(dir, path)?, dir, &AtomicBool::new(false))?;
        assert!(!Path::new(&fs::read_to_string(dir.join("chrome.profile"))?).exists());
        assert_eq!(report.shots.len(), 2);
        for (shot, width) in report.shots.iter().zip([390, 1440]) {
            let image = dir.join(&shot.file);
            assert_eq!(shot.width, width);
            assert_eq!(fs::metadata(&image)?.permissions().mode() & 0o777, 0o600);
            assert_eq!(shot.sha256.len(), 64);
            for (i, byte) in Sha256::digest(fs::read(image)?).iter().enumerate() {
                assert_eq!(
                    u8::from_str_radix(&shot.sha256[i * 2..i * 2 + 2], 16)?,
                    *byte
                );
            }
        }
        let log = report.failures.join("\n");
        if path == "/" {
            assert_eq!(log, "");
            continue;
        }
        for fault in [
            "console error",
            "exception",
            "503",
            "request failed",
            "wider",
            "outside.invalid/r",
            "popup.invalid",
            "worker.invalid",
            "non-HTTP address",
        ] {
            assert!(log.contains(fault), "{fault}: {log}");
        }
        assert!(!log.contains("private") && !log.contains("404"));
        assert!(log.lines().all(|line| line.contains("/broken")
            && line.contains("step 1")
            && (line.contains("390") || line.contains("1440"))));
    }
    Ok(())
}

#[test]
fn refused_navigation_is_a_finding_without_a_picture() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let report = exercise(&fake(dir, "/refused")?, dir, &AtomicBool::new(false))?;
    assert_eq!(report.shots.len(), 0);
    let failed = |line: &&String| line.ends_with("navigation failed");
    assert_eq!(report.failures.iter().filter(failed).count(), 2);
    Ok(())
}

#[test]
fn stop_removes_private_profile() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let settings = fake(dir, "/hang")?;
    let cancel = AtomicBool::new(false);
    let marker = dir.join("chrome.profile");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..6_000 {
                if marker.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Relaxed);
        });
        assert!(exercise(&settings, dir, &cancel).is_err());
    });
    assert!(!Path::new(&fs::read_to_string(marker)?).exists());
    Ok(())
}

#[test]
#[ignore = "requires an installed Chromium browser named by FACTORY_CHROME"]
fn real_chrome() -> Result<()> {
    let exe = PathBuf::from(std::env::var_os("FACTORY_CHROME").expect("absolute browser path"));
    for path in ["/", "/broken", "/redirect"] {
        let root = tempfile::tempdir()?;
        let mut config = config(&exe, path);
        if path != "/redirect" {
            config["pages"][0]["steps"] = json!([{"open":path},
                {"type":{"role":"textbox","name":"Alias","value":"synthetic"}},
                {"click":{"role":"button","name":"Save"}},
                {"wait_text":"Saved"},{"expect_text":"Saved"},{"expect_no_text":"Error"}]);
        }
        let settings: Settings = serde_json::from_value(config)?;
        let report = exercise(&settings, root.path(), &AtomicBool::new(false))?;
        let log = report.failures.join("\n");
        match path {
            "/" => assert!(log.is_empty(), "{log}"),
            "/broken" => {
                for reason in ["clickable", "console error", "wider", "without a name"] {
                    assert!(log.contains(reason), "{log}");
                }
                assert!(
                    !log.lines()
                        .any(|line| line.contains("1440") && line.contains("wider"))
                );
            }
            _ => assert!(
                log.contains("outside.invalid/blocked") && !log.contains("private"),
                "{log}"
            ),
        }
    }
    Ok(())
}

#[test]
fn comparison_uses_a_separate_base_copy_and_paired_images() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    crate::git::output(dir, &["init", "-q"])?;
    fs::write(dir.join("view"), "old")?;
    crate::git::output(dir, &["add", "view"])?;
    crate::git::output(
        dir,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "base",
        ],
    )?;
    let revision = crate::git::text(dir, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    fs::write(dir.join("view"), "new")?;
    let cancel = AtomicBool::new(false);
    let timeout = Duration::from_secs(120);
    let base = pictures::checkout(dir, &revision, &cancel, timeout)?;
    assert_eq!(fs::read_to_string(base.path().join("view"))?, "old");
    assert_eq!(fs::read_to_string(dir.join("view"))?, "new");
    let mut settings = fake(dir, "/")?;
    settings.compare_base = true;
    let mut report = Report {
        base: true,
        ..Report::default()
    };
    let port = free_port();
    settings.walk(base.path(), dir, port, &cancel, timeout, &mut report)?;
    report.base = false;
    settings.walk(dir, dir, port, &cancel, timeout, &mut report)?;
    report.gallery(dir)?;
    assert_eq!(report.shots.len(), 4);
    assert_eq!(report.shots[2].difference_ratio, Some(0.0));
    let html = fs::read_to_string(dir.join("browser.html"))?;
    assert!(html.contains("browser-after-0-390.png") && html.contains("browser-base-0-390.png"));
    Ok(())
}

#[test]
fn workflow_skips_or_repairs_from_text_receipts() -> Result<()> {
    use crate::{
        git,
        handoff::GateOutcome,
        run::{RunStatus, TaskRef},
        store::Store,
        workflow::{Inputs, repair, review_repair, slots},
        worktree::Worktree,
    };
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let source = root.join("source");
    fs::create_dir(&source)?;
    git::output(&source, &["init", "-q"])?;
    git::output(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "base",
        ],
    )?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let task = TaskRef::new("fixture".into(), 1.try_into()?)?;
    let run = store.register(task)?.id;
    store.set_status(run, RunStatus::Checking)?;
    let checkout = Worktree::allocate(&source, &root.join("trees"), run)?;
    let settings = fake(root, "/broken")?;
    let policy_file = root.join("policy.json");
    let bytes = serde_json::to_vec(&json!({"version":1,"attempts":1,"timeout_seconds":120,
        "write_paths":["web"],"slot":{"first_port":free_port(),"count":1,"ports_per_slot":1},
        "gates":[{"name":"unit","operation":{"kind":"native","program":"true","args":[]}}],
        "browser":config(&settings.executable,"/broken"),"remediation":{"gate_attempts":1}}))?;
    fs::write(&policy_file, &bytes)?;
    let mut policy = Policy::decode(&bytes)?;
    policy.bind_path(&source, &policy_file)?;
    let input = Inputs {
        run,
        source: &source,
        workspace_root: root,
        expected_base: checkout.base(),
        scope: Path::new("."),
        state_dir: root,
        environment: "fixture",
        task: "fixture",
        brief: None,
        policy: &policy,
        orcargo: None,
        worker: None,
    };
    let cancel = AtomicBool::new(false);
    let dir = root.join("artifacts/run-1");
    fs::create_dir_all(&dir)?;
    slots::with_slot(&store, &input, &cancel, |slot| {
        let round = Round {
            proposal: None,
            slot,
            store: &store,
            input: &input,
            checkout: &checkout,
            cancel: &cancel,
            verify_claim: &|| Ok(()),
            number: Some(1),
            history: review_repair::History::default(),
            artifacts: &dir,
        };
        let receipt = dir.join("gate-1.json");
        let mut changes = checkout.capture()?;
        changes.files = vec!["server/lib.rs".into()];
        assert!(settings.verify(&round, &changes, &receipt)?.is_none());
        assert!(!receipt.exists() && !root.join("chrome.profile").exists());
        let skip: Value = serde_json::from_slice(&fs::read(dir.join("browser-skipped.json"))?)?;
        assert_eq!(skip["outcome"], "not needed");
        changes.files = vec!["web/index.html".into()];
        let failure = settings.verify(&round, &changes, &receipt)?.unwrap();
        assert!(failure.outcome == GateOutcome::Failed);
        let prompt = repair::prompt_suffix(
            &input,
            2,
            "patch",
            &failure.revision,
            &repair::feedback(&failure)?,
            crate::prompts::ADDED_TESTS,
        )?;
        assert!(prompt.contains("untrusted") && prompt.contains("console error"));
        assert!(!prompt.contains(".png") && !prompt.contains("private=1"));
        let saved: GateRecord = serde_json::from_slice(&fs::read(receipt)?)?;
        let pictures = saved.browser.unwrap().screenshots;
        assert_eq!(pictures.len(), 2);
        assert!(pictures.iter().all(|shot| dir.join(&shot.file).is_file()));
        assert!(dir.join("browser.html").is_file());
        assert!(saved.diagnostics.unwrap().failure_reason == Some(GateFailure::Browser));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn scripted_controls_must_exist_and_pass_hit_testing() -> Result<()> {
    for (path, reason) in [
        ("/missing", "missing element"),
        ("/disabled", "not clickable"),
        ("/working", ""),
    ] {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let mut settings = fake(dir, path)?;
        settings.pages = serde_json::from_value(json!([{"steps":[{"open":path},
            {"click":{"role":"button","name":"Save"}},{"expect_text":"Saved"}]}]))?;
        let report = exercise(&settings, dir, &AtomicBool::new(false))?;
        if reason.is_empty() {
            assert_eq!(report.failures, Vec::<String>::new());
        } else {
            assert_eq!(report.failures.len(), 2);
            assert!(
                report
                    .failures
                    .iter()
                    .all(|f| f.contains("step 2") && f.contains(reason))
            );
        }
    }
    Ok(())
}
