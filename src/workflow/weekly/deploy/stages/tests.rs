use super::super::{
    signing::{Authority, Choice, Subject},
    stages::{Measurement, Settings, Verdict, verdict},
};
use super::*;
use crate::presence::tests::software;

pub(super) fn settings(program: &Path) -> Result<Settings> {
    Ok(serde_json::from_value(json!({
        "shares":[5,50],"share":[program,"traffic"],"measure":[program,"measure"],
        "minimum_requests":200,"maximum_errors":0.02,"observe_seconds":1,
        "switch":"new-checkout"
    }))?)
}

fn staged(root: &Path, mode: &str) -> Result<Target> {
    let mut config = fake(root, mode)?;
    config.stages = Some(settings(&config.orcargo)?);
    Ok(config)
}

fn id(view: &Value) -> &str {
    view["digest"].as_str().unwrap()
}

#[test]
fn traffic_thresholds() -> Result<()> {
    let rules = settings(Path::new("sample"))?;
    for (requests, errors, expected) in [
        (0, 0, Verdict::Unknown),
        (4, 4, Verdict::Unknown),
        (5, 5, Verdict::Harm),
        (199, 4, Verdict::Unknown),
        (200, 4, Verdict::Healthy),
        (200, 5, Verdict::Harm),
        (400, 8, Verdict::Healthy),
        (400, 9, Verdict::Harm),
        (5_000_000_000, 100_000_001, Verdict::Harm),
    ] {
        assert_eq!(verdict(&rules, Measurement { requests, errors }), expected);
    }
    Ok(())
}

#[test]
fn invalid_rules() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "good")?;
    for (field, value) in [
        ("shares", json!([])),
        ("shares", json!([0])),
        ("shares", json!([5, 5])),
        ("shares", json!([50, 5])),
        ("shares", json!([100])),
        ("shares", json!([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])),
        ("minimum_requests", json!(0)),
        ("maximum_errors", json!(1)),
        ("observe_seconds", json!(901)),
        ("switch", json!("../path")),
        ("share", json!([])),
        ("measure", json!(["/bin/sh"])),
        ("other", json!(true)),
    ] {
        let mut value_of_target = serde_json::to_value(&config)?;
        value_of_target["stages"][field] = value;
        if let Ok(target) = serde_json::from_value::<Target>(value_of_target) {
            assert!(target.binding().is_err(), "{field}");
        }
    }
    Ok(())
}

#[test]
fn plain_target_plan_stays_out_of_receipts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    release::tests::setup(&root)?;
    let config = fake(&root, "good")?;
    assert!(serde_json::to_value(&config)?.get("stages").is_none());
    let session = Session::open("sample", &config, &root)?;
    let view = session.start(&proof("1.1.0"), false, confirmed)?;
    assert!(view["record"].get("rollout").is_none());
    let path = session.root.join("current.json");
    drop(session);
    let shown = execute(
        &root,
        config,
        &Action::Show {
            target: "sample".into(),
        },
    )?;
    assert_eq!(
        shown["plan"],
        "Everyone gets the release at once. This target has no stages."
    );
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(path)?)?, view);
    let state: Value = serde_json::from_slice(&fs::read(root.join("state.json"))?)?;
    assert_eq!(
        state["calls"],
        json!([
            "status", "check", "hold", "history", "backup", "history", "status", "hold", "update",
            "history", "status"
        ])
    );
    Ok(())
}

#[test]
fn each_step_binds_its_own_decision() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = staged(&root, "good")?;
    config.way_back = Way::Propose;
    config.kind = Kind::Production;
    let keys = software(&root, 7)?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let mut session = Session::open("sample", &config, &root)?;
    session.authority = Some(Authority {
        settings: &keys,
        owner: Some("owner"),
        config: &config.settings,
    });
    let release = proof("1.1.0");
    assert_eq!(
        session.approve(&release, "owner", confirmed)?["approval"]["first_share"],
        5
    );
    let first = session.start(&release, false, confirmed)?;
    assert_eq!(first["state"], "staged");
    assert_eq!(first["record"]["rollout"]["stages"][0]["share"], 5);
    let action = Action::Widen {
        target: "sample".into(),
        digest: id(&first).into(),
        operator: Some("owner".into()),
    };
    let middle = history::deploy(&store, &action, "sample", |start| {
        session.widen(id(&first), |_| {
            change_stack(&root, |s| s["mode"] = json!("sparse"))?;
            start()
        })
    })?;
    assert_eq!(middle["state"], "staged");
    assert_eq!(
        middle["record"]["rollout"]["stages"][1]["signed"]["evidence"],
        "Healthy. 3 of 400 requests failed."
    );
    change_stack(&root, |s| s["mode"] = json!("good"))?;
    let method: String = store.connection.query_row(
        "SELECT json_extract(document,'$.fields.method') FROM history_entries
         JOIN history_details USING(seq) WHERE action='deployment-widen' AND decision='succeeded'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(method, "touch-id");
    assert!(session.widen(id(&first), confirmed).is_err());
    let last = session.widen(id(&middle), confirmed)?;
    assert_eq!(last["state"], "verified");
    assert_eq!(last["record"]["rollout"]["stages"][2]["share"], 100);
    let shown = session.show()?;
    let proofs = shown["confirmations"].as_array().unwrap();
    assert_eq!(proofs.len(), 3);
    assert!(
        proofs.iter().all(|item| item["verified"] == true),
        "{shown}"
    );
    assert!(
        shown["cleanup"]["title"]
            .as_str()
            .unwrap()
            .contains("new-checkout")
    );
    assert!(session.current()?.unwrap().view()?.get("cleanup").is_none());
    let path = session
        .root
        .join(format!("widen-deployment-{}.json", id(&first)));
    let raw = fs::read_to_string(&path)?;
    fs::write(&path, raw.replace("share\\\":50", "share\\\":51"))?;
    assert_eq!(session.show()?["confirmations"][1]["verified"], false);
    let next = proof("1.2.0");
    session.approve(&next, "owner", confirmed)?;
    session.start(&next, false, confirmed)?;
    assert_eq!(calls(&root, "traffic set 1.1.0 1.2.0 0")?, 1);
    Ok(())
}

#[test]
fn harm_and_failed_updates_keep_the_shared_database() -> Result<()> {
    for mode in ["harm", "failed", "health"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let config = staged(&root, mode)?;
        let session = Session::open("sample", &config, &root)?;
        let view = session.start(&proof("1.1.0"), false, confirmed)?;
        assert_eq!(view["state"], "restored");
        assert_eq!(view["record"]["database"], "keep");
        let state: Value = serde_json::from_slice(&fs::read(root.join("state.json"))?)?;
        assert_eq!(state["share"], 0);
        assert_eq!(state["database"], "keep");
        let log = state["calls"].as_array().unwrap();
        assert!(log.windows(3).any(|w| w[0] == "traffic set 1.0.0 1.1.0 0"
            && w[1] == "traffic show"
            && w[2] == "rollback"));
        if mode == "harm" {
            assert_eq!(view["record"]["rollout"]["stages"][0]["verdict"], "harm");
            assert_eq!(calls(&root, "measure")?, 1);
        }
    }
    Ok(())
}

#[test]
fn proposed_harm_waits_for_the_owner() -> Result<()> {
    for production in [false, true] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let mut config = staged(&root, "harm")?;
        config.way_back = Way::Propose;
        if production {
            config.kind = Kind::Production;
        }
        let session = Session::open("sample", &config, &root)?;
        let release = proof("1.1.0");
        if production {
            session.approve(&release, "owner", confirmed)?;
        }
        let view = session.start(&release, false, confirmed)?;
        assert_eq!(view["record"]["phase"], "proposed");
        assert_eq!(calls(&root, "rollback")?, 0);
        assert_eq!(
            session.back(id(&view), confirmed)?["record"]["database"],
            "keep"
        );
    }
    Ok(())
}

#[test]
fn missing_or_sparse_measurements_never_pass() -> Result<()> {
    for mode in ["sparse", "invalid", "unavailable"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let config = staged(&root, mode)?;
        let session = Session::open("sample", &config, &root)?;
        let view = session.start(&proof("1.1.0"), false, confirmed)?;
        assert_eq!(view["record"]["rollout"]["stages"][0]["verdict"], "unknown");
        assert_eq!(view["state"], "staged");
        assert_eq!(calls(&root, "rollback")?, 0);
        if mode == "sparse" {
            let middle = session.widen(id(&view), confirmed)?;
            assert_eq!(
                middle["record"]["rollout"]["stages"][1]["signed"]["evidence"],
                "UNKNOWN. Only 12 of at least 200 requests arrived."
            );
            let end = session.widen(id(&middle), confirmed)?;
            assert_eq!(end["state"], "staged");
            assert!(end.get("command").is_none());
            change_stack(&root, |s| s["mode"] = json!("good"))?;
            assert_eq!(session.show()?["state"], "verified");
        }
    }
    Ok(())
}

#[test]
fn unreadable_history_keeps_the_staged_decision() -> Result<()> {
    for (mode, phase) in [("good", "staged"), ("harm", "proposed")] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let mut config = staged(&root, mode)?;
        config.way_back = Way::Propose;
        let session = Session::open("sample", &config, &root)?;
        let start = session.start(&proof("1.1.0"), false, confirmed)?;
        assert_eq!(start["record"]["phase"], phase);
        change_stack(&root, |s| s["fail_history_once"] = json!(true))?;
        let failed = session.show()?;
        assert_eq!(id(&failed), id(&start));
        assert_eq!(failed["record"], start["record"]);
        assert!(failed.get("command").is_none());
        assert!(failed["problem"].as_str().unwrap().contains("deploy show"));
        assert_eq!(session.current()?.unwrap().view()?, start);
        let retry = session.show()?;
        assert_eq!(id(&retry), id(&start));
        assert_eq!(retry["command"], start["command"]);
        assert!(retry.get("problem").is_none());
        assert_eq!(session.back(id(&start), confirmed)?["state"], "restored");
    }
    Ok(())
}

#[test]
fn harm_during_confirmation_stops_widening() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    let start = session.start(&proof("1.1.0"), false, confirmed)?;
    let result = session.widen(id(&start), |_| {
        change_stack(&root, |s| s["mode"] = json!("harm"))
    });
    assert_eq!(calls(&root, "traffic set 1.0.0 1.1.0 50")?, 0);
    assert_eq!(session.host.traffic()?.share, 5);
    assert_eq!(session.current()?.unwrap().view()?, start);
    assert_eq!(
        result.unwrap_err().to_string(),
        "the new version does harm now. Run deploy show sample"
    );
    Ok(())
}

#[test]
fn check_again_before_and_after_the_question() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = staged(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    let start = session.start(&proof("1.1.0"), false, confirmed)?;
    let digest = id(&start);
    let refuse = |_: &str| -> Result<()> { panic!("no question expected") };
    assert!(session.widen("old", refuse).is_err());
    for mode in ["held", "harm"] {
        change_stack(&root, |s| s["mode"] = json!(mode))?;
        let error = session.widen(digest, refuse).unwrap_err();
        if mode == "harm" {
            assert!(error.to_string().contains("does harm now"));
        }
    }
    change_stack(&root, |s| s["mode"] = json!("good"))?;
    assert!(
        session
            .widen(digest, |_| change_stack(&root, |s| s["share"] = json!(40)))
            .is_err()
    );
    assert!(session.widen(digest, refuse).is_err());
    assert!(session.show()?.get("command").is_none());
    change_stack(&root, |s| s["share"] = json!(5))?;
    let view = session.show()?;
    drop(session);
    config.seconds += 1;
    assert!(
        Session::open("sample", &config, &root)?
            .widen(id(&view), refuse)
            .is_err()
    );
    config.seconds -= 1;
    let session = Session::open("sample", &config, &root)?;
    assert!(session.host.run(&["update", "1.2.0", "-y"])?.success());
    let changed = session.show()?;
    assert_eq!(id(&changed), id(&view));
    assert!(changed.get("command").is_none());
    assert!(changed["problem"].is_string());
    assert!(session.widen(id(&view), refuse).is_err());
    let back = session.back(id(&view), confirmed)?;
    assert_eq!(back, changed);
    assert!(session.pending()?);
    assert_eq!(session.current()?.unwrap().view()?, view);
    assert_eq!(calls(&root, "update")?, 2);
    assert_eq!(calls(&root, "rollback")?, 0);
    assert_eq!(session.host.traffic()?.share, 5);
    assert_eq!(calls(&root, "traffic set 1.0.0 1.1.0 50")?, 0);
    Ok(())
}

#[test]
fn divided_traffic_blocks_start_and_settlement() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    change_stack(&root, |s| {
        s["previous"] = json!("0.9.0");
        s["share"] = json!(5);
    })?;
    assert!(session.start(&proof("1.1.0"), false, confirmed).is_err());
    assert_eq!(calls(&root, "backup")?, 0);
    change_stack(&root, |s| s["share"] = json!(100))?;
    let view = session.start(&proof("1.1.0"), false, confirmed)?;
    assert!(session.settle(id(&view), "Checked", confirmed).is_err());
    change_stack(&root, |s| s["share"] = json!(100))?;
    assert_eq!(
        session.settle(id(&view), "Checked", confirmed)?["state"],
        "settled"
    );
    Ok(())
}

#[test]
fn practice_keeps_all_traffic_on_the_old_side() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    let view = session.start(&proof("1.1.0"), true, confirmed)?;
    assert_eq!(view["state"], "practised");
    assert_eq!(view["record"]["rollout"]["stages"], json!([]));
    assert_eq!(calls(&root, "traffic set 1.0.0 1.1.0 5")?, 0);
    assert_eq!(calls(&root, "restore-drill")?, 1);
    Ok(())
}

#[test]
fn interruptions_never_repeat_a_change_on_show() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    session.prepare(&proof("1.1.0"), false, confirmed)?;
    assert_eq!(session.show()?["record"]["phase"], "started");
    assert!(session.host.run(&["update", "1.1.0", "-y"])?.success());
    let empty = session.show()?;
    assert_eq!(empty["state"], "staged");
    assert_eq!(empty["record"]["rollout"]["stages"], json!([]));
    let first = session.widen(id(&empty), confirmed)?;
    let mut record = session.current()?.unwrap();
    let last = record.rollout.as_mut().unwrap().stages.last_mut().unwrap();
    last.set_ms = None;
    last.measured_ms = None;
    last.verdict = None;
    session.save(&record)?;
    let measured = session.show()?;
    assert_eq!(
        measured["record"]["rollout"]["stages"][0]["verdict"],
        "healthy"
    );
    record = session.current()?.unwrap();
    record.rollout.as_mut().unwrap().stages[0].measured_ms = None;
    session.save(&record)?;
    assert!(session.show()?["record"]["rollout"]["stages"][0]["measured_ms"].is_number());
    change_stack(&root, |s| s["share"] = json!(0))?;
    record.rollout.as_mut().unwrap().stages[0].set_ms = None;
    session.save(&record)?;
    let retry = session.show()?;
    assert_eq!(retry["record"]["rollout"]["stages"], json!([]));
    assert_ne!(retry["digest"], first["digest"]);
    record.phase = Phase::Returning;
    record.database = Some("keep".into());
    record.incident = Some(1);
    session.save(&record)?;
    let proposed = session.show()?;
    assert_eq!(proposed["record"]["phase"], "proposed");
    assert!(proposed["record"].get("incident").is_none());
    assert!(proposed["record"].get("database").is_none());
    session.save(&record)?;
    assert!(
        session
            .host
            .run(&["rollback", "--database", "keep", "-y"])?
            .success()
    );
    assert_eq!(session.show()?["state"], "restored");
    assert_eq!(calls(&root, "rollback")?, 1);
    assert_eq!(calls(&root, "traffic set 1.0.0 1.1.0 5")?, 1);
    Ok(())
}

#[test]
fn staged_statements() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = staged(&root, "good")?;
    config.kind = Kind::Production;
    config.way_back = Way::Propose;
    let mut session = Session::open("sample", &config, &root)?;
    "host".clone_into(&mut session.host.binding);
    let mut release = proof("1.1.0");
    "package".clone_into(&mut release.digest);
    for (choice, expected) in [
        (
            Choice::Approve,
            r#"{"purpose":"metaphor-factory approval","version":1,"operation":"approve-deployment","target":"sample","kind":"production","environment":"demo","configuration":"host","release":"package","release_version":"1.1.0","previous":"1.0.0","digest":"record","database":null,"observed":null,"reason":null,"share":5,"operator":"owner","method":"terminal","key":null,"signed_at":123}"#,
        ),
        (
            Choice::Keep,
            r#"{"purpose":"metaphor-factory approval","version":1,"operation":"approve-way-back","target":"sample","kind":"production","environment":"demo","configuration":"host","release":"package","release_version":"1.1.0","previous":"1.0.0","digest":"record","database":"keep","observed":null,"reason":null,"operator":"owner","method":"terminal","key":null,"signed_at":123}"#,
        ),
        (
            Choice::Widen(5, 50, "Healthy. 3 of 400 requests failed."),
            r#"{"purpose":"metaphor-factory approval","version":1,"operation":"widen-deployment","target":"sample","kind":"production","environment":"demo","configuration":"host","release":"package","release_version":"1.1.0","previous":"1.0.0","digest":"record","database":null,"observed":null,"reason":null,"from_share":5,"share":50,"evidence":"Healthy. 3 of 400 requests failed.","operator":"owner","method":"terminal","key":null,"signed_at":123}"#,
        ),
    ] {
        let subject = Subject {
            session: &session,
            release: &release,
            previous: "1.0.0",
            id: "record",
            choice,
        };
        assert_eq!(subject.bytes("owner", "terminal", None, 123)?, expected);
    }
    Ok(())
}

#[test]
fn recovery_stops_at_a_stage() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let config = staged(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    session.start(&proof("1.1.0"), false, confirmed)?;
    assert!(matches!(
        recovery::Locked::open(&store, "sample", &config),
        Err("rollout-stage")
    ));
    drop(session);
    let lock = recovery::Locked::open(&store, "sample", &config).map_err(anyhow::Error::msg)?;
    assert!(matches!(
        lock.plan(1, false, 2000, 300, true),
        Err("rollout-stage")
    ));
    assert!(lock.hotfix_base().is_err());
    Ok(())
}

fn request(address: &str) -> Result<u16> {
    let output = std::process::Command::new("/usr/bin/curl")
        .args([
            "-q",
            "--globoff",
            "--noproxy",
            "*",
            "--max-time",
            "3",
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "--url",
            address,
        ])
        .output()?;
    ensure!(output.status.success(), "loopback request failed");
    Ok(std::str::from_utf8(&output.stdout)?.parse()?)
}

fn with_traffic(
    address: &str,
    receipt: &Path,
    work: impl FnOnce() -> Result<Value>,
) -> Result<(Value, u32, u32)> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let sender = scope.spawn(|| -> Result<(u32, u32)> {
            let mut sent = 0_u32;
            let mut during = 0_u32;
            let mut errors = 0_u32;
            while sent < 400 || !done.load(Ordering::Relaxed) {
                let active = fs::read(receipt)
                    .ok()
                    .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
                    .is_some_and(|v| v["record"]["phase"] == "staged");
                let status = request(address)?;
                sent += 1;
                if active {
                    during += 1;
                    errors += u32::from(status != 200);
                }
            }
            Ok((during, errors))
        });
        let result = work();
        done.store(true, Ordering::Relaxed);
        let (count, errors) = sender.join().unwrap()?;
        Ok((result?, count, errors))
    })
}

#[test]
#[ignore = "requires a disposable two-sided stack with a loopback proxy"]
fn real_staged_deployment() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = PathBuf::from(std::env::var("FACTORY_REAL_ROLLOUT_STACK")?).canonicalize()?;
    let program = PathBuf::from(std::env::var("FACTORY_REAL_ORCARGO")?);
    let url = fs::read_to_string(root.join("address"))?;
    let address = url.trim();
    let authority = address
        .strip_prefix("http://")
        .or_else(|| address.strip_prefix("https://"))
        .context("expected loopback HTTP")?
        .split('/')
        .next()
        .unwrap();
    let local = matches!(authority, "localhost" | "[::1]")
        || authority
            .strip_prefix("localhost:")
            .is_some_and(|port| port.parse::<u16>().is_ok())
        || authority
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
        || authority
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|socket| socket.ip().is_loopback());
    ensure!(local, "expected a loopback address");
    let mut config = target(&root, &program)?;
    config.services = vec!["app".into()];
    config.seconds = 600;
    config.error_rate = None;
    config.data_check = None;
    config.checks.insert(
        "health".into(),
        vec![
            root.join("traffic").to_string_lossy().into_owned(),
            "show".into(),
        ],
    );
    config.stages = Some(serde_json::from_value(
        json!({"shares":[5,50],"share":[root.join("traffic")],
        "measure":[root.join("measure")],"minimum_requests":20,"maximum_errors":0.02,"observe_seconds":15}),
    )?);
    let session = Session::open("demo", &config, tmp.path())?;
    let receipt = session.root.join("current.json");
    assert_eq!(session.host.version()?, "1.0.0");
    let (good, _, errors) = with_traffic(address, &receipt, || {
        let first = session.start(&proof("1.1.0"), false, confirmed)?;
        let middle = session.widen(id(&first), confirmed)?;
        session.widen(id(&middle), confirmed)
    })?;
    assert_eq!(errors, 0);
    assert_eq!(good["state"], "verified");
    let (bad, sent, failures) = with_traffic(address, &receipt, || {
        session.start(&proof("1.2.0"), false, confirmed)
    })?;
    eprintln!("Faulty stage: {sent} requests sent, {failures} failed.");
    assert_eq!(bad["state"], "restored");
    let steps = bad["record"]["rollout"]["stages"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["share"], 5);
    assert_eq!(steps[0]["verdict"], "harm");
    assert!(
        failures > 0 && failures * 10 < sent,
        "{failures} failed out of {sent}"
    );
    assert_eq!(session.host.version()?, "1.1.0");
    let actual = session.host.traffic()?;
    assert_eq!(actual.previous, "1.1.0");
    assert_eq!(actual.version, "1.1.0");
    assert_eq!(actual.share, 0);
    for _ in 0..100 {
        assert_eq!(request(address)?, 200);
    }
    Ok(())
}

#[test]
fn a_failed_switch_never_counts_as_a_stage_or_blocks_a_return() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "set-failed")?;
    let keys = software(&root, 7)?;
    let mut session = Session::open("sample", &config, &root)?;
    let release = proof("1.1.0");
    let error = session.start(&release, false, confirmed).unwrap_err();
    assert!(error.to_string().contains("Nothing was deployed"));
    assert_eq!(calls(&root, "update")?, 0);
    change_stack(&root, |s| s["mode"] = json!("good"))?;
    let view = session.start(&release, false, confirmed)?;
    session.authority = Some(Authority {
        settings: &keys,
        owner: Some("owner"),
        config: &config.settings,
    });
    change_stack(&root, |s| s["mode"] = json!("set-failed"))?;
    let failed = session.widen(id(&view), confirmed)?;
    assert_eq!(failed["state"], "staged");
    assert_eq!(
        failed["record"]["rollout"]["stages"][1]["verdict"],
        "unknown"
    );
    assert!(failed.get("command").is_none());
    let retry = session.show()?;
    assert!(retry["command"].is_string());
    assert!(
        retry["confirmations"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("not set")
    );
    let restored = session.back(id(&retry), confirmed)?;
    assert_eq!(restored["state"], "restored");
    assert_eq!(restored["record"]["database"], "keep");
    assert_eq!(session.show()?["confirmations"][1]["verified"], true);
    Ok(())
}

#[test]
fn show_only_proposes_and_recovery_checks_the_live_share() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    session.start(&proof("1.1.0"), false, confirmed)?;
    change_stack(&root, |s| s["mode"] = json!("harm"))?;
    let view = session.show()?;
    assert_eq!(view["record"]["phase"], "proposed");
    assert_eq!(calls(&root, "rollback")?, 0);
    change_stack(&root, |s| {
        s["mode"] = json!("set-failed");
        s["previous"] = json!("0.9.0");
    })?;
    assert_eq!(
        session.back(id(&view), confirmed)?["record"]["phase"],
        "blocked"
    );
    assert_eq!(calls(&root, "rollback")?, 1);
    Ok(())
}

struct OtherShare(std::sync::Arc<dyn crate::presence::Signer + Send + Sync>);

impl crate::presence::Signer for OtherShare {
    fn sign(&self, bytes: &[u8], prompt: &str) -> Result<crate::presence::Signed> {
        let evidence = "UNKNOWN. Only 12 of at least 200 requests arrived.";
        assert!(prompt.contains(evidence));
        let text = std::str::from_utf8(bytes)?;
        assert!(text.contains(evidence));
        self.0.sign(
            text.replace("\"share\":50", "\"share\":100").as_bytes(),
            prompt,
        )
    }
}

#[test]
fn a_signature_for_another_share_cannot_move_traffic() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "sparse")?;
    let mut keys = software(&root, 7)?;
    let signer = keys.test_signer.take().unwrap();
    keys.test_signer = Some(std::sync::Arc::new(OtherShare(signer)));
    let mut session = Session::open("sample", &config, &root)?;
    let view = session.start(&proof("1.1.0"), false, confirmed)?;
    session.authority = Some(Authority {
        settings: &keys,
        owner: Some("owner"),
        config: &config.settings,
    });
    assert!(
        session
            .widen(id(&view), |_| panic!("invalid signature"))
            .is_err()
    );
    assert_eq!(
        session.current()?.unwrap().view()?["digest"],
        view["digest"]
    );
    assert_eq!(session.host.traffic()?.share, 5);
    Ok(())
}

#[test]
fn watcher_return_after_verification_also_routes_to_zero() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = staged(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    let first = session.start(&proof("1.1.0"), false, confirmed)?;
    let second = session.widen(id(&first), confirmed)?;
    assert_eq!(session.widen(id(&second), confirmed)?["state"], "verified");
    let mut record = session.current()?.unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let returning = session.restore(&mut record, rollout::Database::Keep(1, &cancel))?;
    assert_eq!(returning["record"]["incident"], 1);
    assert_eq!(returning["record"]["database"], "keep");
    assert_eq!(session.host.traffic()?.share, 0);
    assert_eq!(session.show()?["state"], "restored");
    Ok(())
}
