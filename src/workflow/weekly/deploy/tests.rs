use std::os::unix::fs::PermissionsExt;

use super::*;

mod hotfix;
mod signing;

fn proof(version: &str) -> Release {
    Release {
        digest: digest(version.as_bytes()),
        approval: digest(b"approved"),
        version: version.into(),
        previous: "1.0.0".into(),
        migration: Some(digest(b"migration")),
        migrations: None,
    }
}

fn target(root: &Path, program: &Path) -> Result<Target> {
    Ok(serde_json::from_value(json!({
        "kind":"test","repository":"demo","orcargo":program,"settings":root.join("orcargo.yaml"),
        "environment":"demo","services":["app","worker"],"seconds":60,"practice_days":7,
        "way_back":"automatic","checks":{"health":[program,"health"]},
        "error_rate":{"command":[program,"rate"],"maximum":0.1},"data_check":[program,"data"]
    }))?)
}

pub(crate) fn fake(root: &Path, mode: &str) -> Result<Target> {
    let script = root.join("orcargo");
    fs::write(&script, include_str!("fake.py"))?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
    fs::write(root.join("orcargo.yaml"), "name: example")?;
    let mut state = json!({"mode":mode,"version":"1.0.0","calls":[],
        "history":{"attempts":[],"drills":[],"copies":[]}});
    if mode == "unfinished" {
        state["history"]["attempts"] = json!([{"kind":"update","from":"1.0.0","to":"1.1.0","started":1,"first":1,"before":null}]);
    }
    fs::write(root.join("state.json"), state.to_string())?;
    target(root, &script)
}

pub(crate) fn calls(root: &Path, name: &str) -> Result<usize> {
    let state: Value = serde_json::from_slice(&fs::read(root.join("state.json"))?)?;
    Ok(state["calls"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| *s == name)
        .count())
}

fn confirmed(id: &str) -> Result<()> {
    ensure!(id.len() == 64, "expected a digest");
    Ok(())
}

#[test]
fn exact_services_checks_and_orcargo_outcomes() -> Result<()> {
    for (mode, state, rollbacks) in [
        ("good", "verified", 0),
        ("disk", "verified", 0),
        ("disk-after", "verified", 0),
        ("verbose", "verified", 0),
        ("wrong", "restored", 1),
        ("health", "restored", 1),
        ("rate", "restored", 1),
        ("restored", "restored", 0),
        ("failed", "restored", 1),
        ("self", "restored", 0),
        ("unknown", "needs a decision", 0),
    ] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let config = fake(&root, mode)?;
        let session = Session::open("sample", &config, &root)?;
        let view = session.start(&proof("1.1.0"), false, confirmed)?;
        assert_eq!(view["state"], state, "{mode}");
        assert!(view["record"]["backup"]["finished"].is_number());
        assert_eq!(view["record"]["release"]["version"], "1.1.0");
        assert!(view["record"]["release"]["migration"].is_string());
        let preflight = &view["record"]["preflight"];
        assert_eq!(preflight["before_backup"], "fail");
        let expected = if mode == "disk" { "warn" } else { "ok" };
        assert_eq!(preflight["check"], expected);
        assert_eq!(preflight["after_backup"], expected);
        if matches!(mode, "disk" | "disk-after") {
            assert_eq!(view["record"]["checks"]["outcome"], "warn");
        }
        if mode == "restored" {
            assert_eq!(view["record"]["recovery"]["outcome"], "warn");
        }
        if mode == "wrong" {
            assert_eq!(view["record"]["checks"]["observed"]["worker"], "1.0.0");
            assert_eq!(view["record"]["checks"]["observed"]["app"], "1.1.0");
        }
        assert_eq!(calls(&root, "rollback")?, rollbacks);
        for hidden in [
            "hidden-login",
            "hidden-output",
            "/private/",
            root.to_str().unwrap(),
        ] {
            assert!(!view.to_string().contains(hidden));
        }
        assert_eq!(session.show()?, view);
        let before = fs::read(root.join("state.json"))?;
        let summary = probe::last(&root, "sample")?;
        assert_eq!(summary["before"], "1.0.0");
        assert_eq!(summary["after"], "1.1.0");
        assert_eq!(summary["state"], view["record"]["phase"]);
        assert_eq!(summary["started_ms"], view["record"]["started_ms"]);
        assert_eq!(before, fs::read(root.join("state.json"))?);
        assert_eq!(calls(&root, "update")?, 1);
    }
    Ok(())
}

#[test]
fn proposal_needs_matching_digest_and_confirmation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "health")?;
    config.way_back = Way::Propose;
    let settings = crate::presence::tests::software(&root, 7)?;
    let mut session = Session::open("sample", &config, &root)?;
    let view = session.start(&proof("1.1.0"), false, confirmed)?;
    let id = view["digest"].as_str().unwrap();
    assert_eq!(view["state"], "needs a decision");
    assert_eq!(view["command"], format!("deploy back sample --digest {id}"));
    let error = session.back("wrong", confirmed).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<Refused>(),
        Some(Refused::Evidence(
            "expected the current proposed deployment digest"
        ))
    ));
    assert!(session.back(id, |_| anyhow::bail!("cancelled")).is_err());
    assert_eq!(calls(&root, "rollback")?, 0);
    let proposal = session.current()?.unwrap();
    assert_eq!(session.back(id, confirmed)?["state"], "restored");
    assert!(session.back(id, confirmed).is_err());
    assert_eq!(calls(&root, "rollback")?, 1);

    // Orcargo recorded the rollback while Factory still has the proposal.
    session.save(&proposal)?;
    session.authority = Some(super::signing::Authority {
        settings: &settings,
        owner: Some("owner"),
        config: &config.settings,
    });
    let error = session
        .back(id, |_| panic!("unexpected start"))
        .unwrap_err();
    assert!(error.to_string().contains("deploy show sample"));
    assert_eq!(session.show()?["state"], "restored");
    assert!(!session.pending()?);
    assert_eq!(calls(&root, "rollback")?, 1);
    Ok(())
}

#[test]
fn preflight_and_concurrent_writer_block_updates() -> Result<()> {
    for mode in ["missing", "held", "unfinished", "stale", "unhealthy"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let config = fake(&root, mode)?;
        let session = Session::open("sample", &config, &root)?;
        assert!(Session::open("sample", &config, &root).is_err());
        assert!(session.start(&proof("1.1.0"), false, confirmed).is_err());
        assert_eq!(calls(&root, "update")?, 0);
        assert_eq!(
            calls(&root, "backup")?,
            usize::from(matches!(mode, "stale" | "missing"))
        );
    }
    Ok(())
}

#[test]
fn interrupted_update_and_restore_use_history_once() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = fake(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    let release = proof("1.1.0");
    let mut record = session.prepare(&release, false, confirmed)?;
    assert!(session.host.run(&["update", "1.1.0", "-y"])?.success());
    drop(session);
    let session = Session::open("sample", &config, &root)?;
    assert_eq!(session.show()?["state"], "verified");
    record.phase = Phase::Returning;
    session.save(&record)?;
    assert!(
        session
            .host
            .run(&["rollback", "--database", "restore", "-y"])?
            .success()
    );
    drop(session);
    let session = Session::open("sample", &config, &root)?;
    assert_eq!(session.show()?["state"], "restored");
    assert_eq!(calls(&root, "update")?, 1);
    assert_eq!(calls(&root, "rollback")?, 1);
    Ok(())
}

#[test]
fn production_approval_is_specific_and_spent_before_update() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "health")?;
    config.kind = Kind::Production;
    config.way_back = Way::Propose;
    let release = proof("1.1.0");
    let session = Session::open("primary", &config, &root)?;
    let error = session.start(&release, false, confirmed).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<Refused>(),
        Some(Refused::Evidence("production approval required"))
    ));
    let approved = session.approve(&release, "owner", confirmed)?;
    let file: Value = serde_json::from_slice(&fs::read(session.root.join("approval.json"))?)?;
    assert_eq!(file.as_object().unwrap().len(), 2);
    assert_eq!(
        approved,
        json!({"state":"approved","digest":hash(&file["approval"])?,"approval":file["approval"]})
    );
    assert!(!file.to_string().contains("owner"));
    let error = session
        .start(&proof("1.2.0"), false, confirmed)
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<Refused>(),
        Some(Refused::Evidence("wrong or used production approval"))
    ));
    let path = root.join("state.json");
    let original = fs::read_to_string(&path)?;
    fs::write(&path, original.replace("1.0.0", "1.0.1"))?;
    assert!(session.start(&release, false, confirmed).is_err());
    fs::write(path, original)?;
    drop(session);
    let other = Session::open("other", &config, &root)?;
    fs::copy(
        root.join("deployments/primary/approval.json"),
        other.root.join("approval.json"),
    )?;
    assert!(other.start(&release, false, confirmed).is_err());
    drop(other);
    config.seconds += 1;
    let changed = Session::open("primary", &config, &root)?;
    assert!(changed.start(&release, false, confirmed).is_err());
    drop(changed);
    config.seconds -= 1;
    let session = Session::open("primary", &config, &root)?;
    assert!(session.start(&release, true, confirmed).is_err());
    assert!(
        session
            .start(&release, false, |_| anyhow::bail!("no"))
            .is_err()
    );
    let view = session.start(&release, false, confirmed)?;
    assert_eq!(view["state"], "needs a decision");
    assert_eq!(calls(&root, "rollback")?, 0);
    assert!(!view.to_string().contains("owner"));
    session.back(view["digest"].as_str().unwrap(), confirmed)?;
    assert!(session.start(&release, false, confirmed).is_err());
    assert_eq!(calls(&root, "update")?, 1);
    Ok(())
}

#[test]
fn production_markers_and_native_automatic_restore_are_refused() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "good")?;
    for marker in ["PROD", "production", "Live"] {
        config.environment = format!("sample_{marker}-east");
        assert!(Session::open("sample", &config, &root).is_err());
        config.environment = "demo".into();
        config.settings = root.join(format!("stack.{marker}.yaml"));
        fs::write(&config.settings, "name: example")?;
        assert!(Session::open("sample", &config, &root).is_err());
    }
    config.environment = "product".into();
    config.settings = root.join("delivery.yaml");
    fs::write(
        &config.settings,
        "environments:\n  product: {}\n  production: {}",
    )?;
    Session::open("sample", &config, &root)?;
    config.kind = Kind::Production;
    config.way_back = Way::Propose;
    fs::write(&config.settings, "rollback: {automatic: true}")?;
    assert!(Session::open("sample", &config, &root).is_err());
    Ok(())
}

#[test]
fn practice_needs_the_previous_version_matching_data_and_a_drill() -> Result<()> {
    for (mode, state) in [("good", "practised"), ("changed", "practice failed")] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let mut config = fake(&root, mode)?;
        config.way_back = Way::Propose;
        assert!(config.due("sample", &root)?);
        assert!(!root.join("deployments").exists());
        let session = Session::open("sample", &config, &root)?;
        let mut release = proof("1.1.0");
        release.previous = "0.9.0".into();
        assert!(session.start(&release, true, confirmed).is_err());
        let view = session.start(&proof("1.1.0"), true, confirmed)?;
        assert_eq!(view["state"], state);
        assert_eq!(view["record"]["planted"], true);
        assert!(view["record"]["duration_ms"].as_u64().unwrap() > 0);
        assert_eq!(calls(&root, "restore-drill")?, 1);
        assert_eq!(config.due("sample", &root)?, mode == "changed");
    }
    Ok(())
}

#[test]
#[ignore = "requires an operator-provided disposable demo stack"]
fn real_orcargo_deployment() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = PathBuf::from(std::env::var("FACTORY_REAL_STACK")?).canonicalize()?;
    let program = PathBuf::from(std::env::var("FACTORY_REAL_ORCARGO")?);
    let mut config = target(&root, &program)?;
    config.services = vec!["app".into()];
    config.seconds = 600;
    config.error_rate = None;
    let data = vec![root.join("data-check").to_str().unwrap().to_owned()];
    config.checks.insert("health".into(), data.clone());
    config.data_check = Some(data);
    let session = Session::open("demo", &config, tmp.path())?;
    assert_eq!(session.host.version()?, "1.0.0");
    assert_eq!(
        session.start(&proof("1.1.0"), false, confirmed)?["state"],
        "verified"
    );
    let before = session.host.data()?;
    assert_eq!(
        session.start(&proof("1.2.0"), false, confirmed)?["state"],
        "restored"
    );
    assert_eq!(session.host.version()?, "1.1.0");
    assert_eq!(session.host.data()?, before);
    Ok(())
}

#[test]
fn changed_evidence_and_unrelated_history_never_authorize_a_restore() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "health")?;
    config.way_back = Way::Propose;
    let session = Session::open("sample", &config, &root)?;
    let view = session.start(&proof("1.1.0"), false, confirmed)?;
    let id = view["digest"].as_str().unwrap();
    let current = session.root.join("current.json");
    let mut edited = view.clone();
    edited["record"]["backup"]["finished"] = json!(0);
    fs::write(&current, edited.to_string())?;
    assert!(session.back(id, confirmed).is_err());
    fs::write(&current, view.to_string())?;
    change_stack(&root, |state| {
        state["history"]["attempts"][0]["to"] = json!("1.2.0");
    })?;
    let blocked = session.back(id, confirmed)?;
    assert_eq!(blocked["state"], "needs a decision");
    assert!(blocked.get("command").is_none());
    let pending = blocked["digest"].as_str().unwrap();
    change_stack(&root, |state| state["mode"] = json!("wrong"))?;
    assert!(
        session
            .settle(pending, "Checked services", confirmed)
            .is_err()
    );
    change_stack(&root, |state| state["mode"] = json!("good"))?;
    let settled = session.settle(pending, "Reconciled history manually", confirmed)?;
    assert_eq!(settled["state"], "settled");
    assert_eq!(calls(&root, "rollback")?, 0);
    Ok(())
}

fn change_stack(root: &Path, edit: impl FnOnce(&mut Value)) -> Result<()> {
    let path = root.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path)?)?;
    edit(&mut state);
    fs::write(path, state.to_string())?;
    Ok(())
}

#[test]
fn a_new_hold_does_not_prevent_rollback() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "health")?;
    config.way_back = Way::Propose;
    let session = Session::open("sample", &config, &root)?;
    let view = session.start(&proof("1.1.0"), false, confirmed)?;
    change_stack(&root, |state| state["mode"] = json!("held"))?;
    let holds = calls(&root, "hold")?;
    let result = session.back(view["digest"].as_str().unwrap(), confirmed)?;
    assert_eq!(result["state"], "restored");
    assert_eq!(calls(&root, "hold")?, holds);
    Ok(())
}

#[test]
fn only_numeric_version_increases_can_be_approved_or_started() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "good")?;
    change_stack(&root, |state| state["version"] = json!("1.10.0"))?;
    let session = Session::open("sample", &config, &root)?;
    for version in ["1.9.0", "1.10.0"] {
        assert!(session.prepare(&proof(version), false, confirmed).is_err());
    }
    assert_eq!(calls(&root, "backup")?, 0);
    drop(session);
    config.kind = Kind::Production;
    config.way_back = Way::Propose;
    let session = Session::open("primary", &config, &root)?;
    assert!(
        session
            .approve(&proof("1.9.0"), "owner", confirmed)
            .is_err()
    );
    session.approve(&proof("1.11.0"), "owner", confirmed)?;
    Ok(())
}

#[test]
fn settlement_keeps_the_pending_receipt_and_never_changes_the_stack() -> Result<()> {
    for production in [false, true] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let mut config = fake(&root, "unknown")?;
        let release = proof("1.1.0");
        if production {
            config.kind = Kind::Production;
            config.way_back = Way::Propose;
        }
        let session = Session::open("sample", &config, &root)?;
        if production {
            session.approve(&release, "owner", confirmed)?;
        }
        let original = session.start(&release, !production, confirmed)?;
        assert_eq!(original["state"], "needs a decision");
        let id = original["digest"].as_str().unwrap();
        let reason = "Checked the restored data";
        let error = session.settle("wrong", reason, confirmed).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<Refused>(),
            Some(Refused::Evidence(
                "expected the current pending deployment digest"
            ))
        ));
        let long = "x".repeat(513);
        for invalid in [
            " ",
            "two\nlines",
            concat!("Authorization: Bearer ", "sample123456"),
            long.as_str(),
        ] {
            assert!(session.settle(id, invalid, confirmed).is_err());
        }
        assert!(
            session
                .settle(id, reason, |_| anyhow::bail!("cancelled"))
                .is_err()
        );
        change_stack(&root, |s| {
            s["history"]["attempts"] =
                json!([{"kind":"update","from":"1.0.0","to":"1.1.0","started":1,"first":1}]);
        })?;
        assert!(session.settle(id, reason, confirmed).is_err());
        change_stack(&root, |s| {
            s["history"]["attempts"] = json!([]);
            s["mode"] = json!("unhealthy");
        })?;
        assert!(session.settle(id, reason, confirmed).is_err());
        change_stack(&root, |s| s["mode"] = json!("stale"))?;
        // A program or setting may have changed during the manual recovery.
        drop(session);
        config.seconds += 1;
        let session = Session::open("sample", &config, &root)?;
        assert_eq!(session.show()?, original);
        let view = session.settle(id, reason, confirmed)?;
        assert_eq!(view["state"], "settled");
        let settlement = &view["record"]["settlement"];
        assert_eq!(settlement["reason"], reason);
        assert_eq!(settlement["version"], "1.0.0");
        assert_eq!(settlement["digest"], id);
        assert!(settlement["at_ms"].is_number());
        assert_eq!(session.show()?, view);
        assert!(!session.pending()?);
        assert!(!session.root.join("practice.json").exists());
        assert!(
            session
                .settle(view["digest"].as_str().unwrap(), reason, confirmed)
                .is_err()
        );
        let earlier: Value =
            serde_json::from_slice(&fs::read(session.root.join(format!("{id}.json")))?)?;
        assert_eq!(earlier, original);
        for (name, count) in [
            ("backup", 1),
            ("update", 1),
            ("rollback", 0),
            ("restore-drill", 0),
        ] {
            assert_eq!(calls(&root, name)?, count);
        }
    }
    Ok(())
}

fn execute(root: &Path, config: Target, action: &Action) -> Result<Value> {
    let file = root.join("factory.json");
    let repository: release::Settings = serde_json::from_slice(&fs::read(&file)?)?;
    let operator = Operator {
        approval: None,
        config: &file,
        state: root,
        limits: &crate::workflow::ResourceLimits::default(),
        worker: None,
        workflows: &[],
        notifications: None,
        retention_days: None,
    };
    action.execute(
        &BTreeMap::from([("sample".into(), config)]),
        &BTreeMap::from([("demo".into(), repository)]),
        &operator,
    )
}

#[test]
fn wrong_release_retries_only_use_the_refusal_budget() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    release::tests::setup(&root)?;
    fake(&root, "good")?;
    let path = root.join("factory.sqlite3");
    let action = Action::Start {
        target: "sample".into(),
        release: "0".repeat(64),
    };
    for _ in 0..15 {
        let error = execute(&root, target(&root, &root.join("orcargo"))?, &action).unwrap_err();
        assert_eq!(
            error.to_string(),
            "check release approval, tag and published files with release verify"
        );
        crate::history::failed_command(&path, "deployment-start", None, &error);
    }
    let db = rusqlite::Connection::open(&path)?;
    let count: i64 = db.query_row(
        "SELECT count(*) FROM history_entries WHERE decision='refused' AND reason='evidence'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 10);
    let report = crate::history::verify(&path, &[])?;
    assert_eq!(report["entries"], 11);
    assert_eq!(report["unwritten_refusals"][0]["count"], 5);
    assert_eq!(calls(&root, "update")?, 0);
    Ok(())
}

#[test]
fn polling_records_only_receipt_changes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    release::tests::setup(&root)?;
    let config = fake(&root, "good")?;
    let session = Session::open("sample", &config, &root)?;
    session.prepare(&proof("1.1.0"), false, confirmed)?;
    drop(session);
    let path = root.join("factory.sqlite3");
    let show = || {
        execute(
            &root,
            target(&root, &root.join("orcargo"))?,
            &Action::Show {
                target: "sample".into(),
            },
        )
    };
    for _ in 0..2 {
        assert_eq!(show()?["state"], "needs a decision");
    }
    assert_eq!(crate::history::verify(&path, &[])?["entries"], 1);
    let session = Session::open("sample", &config, &root)?;
    assert!(session.host.run(&["update", "1.1.0", "-y"])?.success());
    drop(session);
    let view = show()?;
    assert_eq!(view["state"], "verified");
    assert_eq!(show()?, view);
    let session = Session::open("sample", &config, &root)?;
    let mut blocked = session.current()?.unwrap();
    blocked.phase = Phase::Blocked;
    session.save(&blocked)?;
    drop(session);
    for _ in 0..2 {
        assert_eq!(show()?["state"], "needs a decision");
    }
    assert_eq!(crate::history::verify(&path, &[])?["entries"], 2);
    let db = rusqlite::Connection::open(&path)?;
    let receipt: String = db.query_row(
        "SELECT json_extract(document,'$.fields.receipt') FROM history_entries
         JOIN history_details USING(seq) WHERE action='deployment-reconcile' AND decision='recorded'",
        [], |row| row.get(0),
    )?;
    assert_eq!(view["digest"], receipt);
    Ok(())
}

#[test]
fn old_receipts_and_bindings_round_trip_without_optional_fields() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = fake(&root, "good")?;
    let bytes = serde_json::to_string(&config)?;
    assert!(!bytes.contains("restart"));
    let stack = hash(&(
        config.settings.canonicalize()?,
        digest(&fs::read(&config.settings)?),
    ))?;
    let programs = BTreeMap::from([(&config.orcargo, release::executable(&config.orcargo)?)]);
    let legacy = format!(
        r#"[{bytes},"{stack}",{}]"#,
        serde_json::to_string(&programs)?
    );
    assert_eq!(config.binding()?, digest(legacy.as_bytes()));
    let session = Session::open("sample", &config, &root)?;
    let view = session.start(&proof("1.1.0"), false, confirmed)?;
    assert_eq!(view.as_object().unwrap().len(), 3);
    assert!(view["record"].get("confirmations").is_none());
    assert_eq!(
        fs::read(session.root.join("current.json"))?,
        serde_json::to_vec_pretty(&view)?
    );
    let mut old = view["record"].clone();
    old.as_object_mut().unwrap().remove("incident");
    old.as_object_mut().unwrap().remove("database");
    old["release"].as_object_mut().unwrap().remove("migrations");
    assert_eq!(hash(&old)?, view["digest"]);
    assert_eq!(session.current()?.unwrap().view()?, view);
    Ok(())
}

#[test]
fn recovery_keeps_data_and_requires_a_proven_rollback() -> Result<()> {
    for mode in ["good", "rollback-fail", "rollback-hang", "unproven"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let mut config = fake(&root, mode)?;
        if mode == "rollback-hang" {
            config.seconds = 2;
        }
        let session = Session::open("sample", &config, &root)?;
        session.start(&proof("1.1.0"), false, confirmed)?;
        let mut record = session.current()?.unwrap();
        let result = session.restore(
            &mut record,
            rollout::Database::Keep(1, &std::sync::atomic::AtomicBool::new(false)),
        );
        assert_eq!(result.is_ok(), mode == "good");
        let saved = session.current()?.unwrap();
        assert_eq!(saved.database.as_deref(), Some("keep"));
        assert_eq!(saved.incident, Some(1));
        assert!(saved.phase == Phase::Returning);
        if mode == "good" {
            assert_eq!(session.show()?["state"], "restored");
        }
        assert_eq!(calls(&root, "rollback")?, 1);
    }
    Ok(())
}

pub(crate) fn two_releases(root: &Path, config: &Target) -> Result<PathBuf> {
    let session = Session::open("sample", config, root)?;
    let mut first = proof("1.1.0");
    first.migrations = Some("unchanged".into());
    let earlier = session.start(&first, false, confirmed)?;
    assert_eq!(earlier["state"], "verified");
    let mut second = proof("1.2.0");
    second.previous = "1.1.0".into();
    second.migrations = Some("unchanged".into());
    let current = session.start(&second, false, confirmed)?;
    assert_eq!(current["record"]["update"]["ending"], "succeeded");
    Ok(session
        .root
        .join(format!("{}.json", earlier["digest"].as_str().unwrap())))
}

#[test]
fn recorded_snapshots_are_grouped_and_checked() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = &dir.path().canonicalize()?;
    let config = fake(root, "good")?;
    let past = two_releases(root, &config)?;
    let rows = super::recorded(root, "sample")?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["release"]["version"], "1.2.0");
    let other = fs::read(past.with_file_name("current.json"))?;
    fs::write(&past, other)?;

    let rows = super::recorded(root, "sample")?;
    assert_eq!(rows[0]["release"]["version"], "1.2.0");
    assert_eq!(rows.iter().filter(|r| r.is_null()).count(), 1);
    fs::write(past.with_file_name("current.json"), b"{}")?;
    let broken = super::recorded(root, "sample")?;
    assert!(broken[0].is_null());
    assert!(broken.iter().any(|r| r["release"]["version"] == "1.2.0"));
    Ok(())
}

#[path = "stages/tests.rs"]
mod gradual;
