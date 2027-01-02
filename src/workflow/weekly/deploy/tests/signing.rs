use super::super::signing::{Authority, Choice, Subject};
use super::*;
use crate::presence::tests::{self as keys, DuringPrompt, software};

#[test]
fn deployment_statements_bind_the_action_and_current_facts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "good")?;
    config.kind = Kind::Production;
    config.way_back = Way::Propose;
    let mut session = Session::open("sample", &config, &root)?;
    "host".clone_into(&mut session.host.binding);
    let mut release = proof("1.1.0");
    "package".clone_into(&mut release.digest);
    for (choice, snapshot) in [
        (Choice::Approve, keys::DEPLOY),
        (Choice::Back, keys::BACK),
        (Choice::Settle("1.0.0", "Checked"), keys::SETTLE),
    ] {
        let subject = Subject {
            session: &session,
            release: &release,
            previous: "1.0.0",
            id: "record",
            choice,
        };
        keys::check_operations(snapshot, |method, key, time| {
            subject.bytes("owner", method, key, time)
        })?;
    }
    for name in ["backup", "update", "rollback"] {
        assert_eq!(calls(&root, name)?, 0);
    }
    Ok(())
}

#[test]
fn production_spends_one_approval_and_needs_a_fresh_way_back() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "health")?;
    config.kind = Kind::Production;
    config.way_back = Way::Propose;
    let settings = software(&root, 7)?;
    let mut declined = settings.clone();
    declined.test_signer = None;
    fs::write(
        root.join("helper"),
        "#!/bin/sh\n/bin/cat >/dev/null\nexit 1\n",
    )?;
    fs::set_permissions(root.join("helper"), fs::Permissions::from_mode(0o700))?;
    let release = proof("1.1.0");
    let mut session = Session::open("sample", &config, &root)?;
    let file = session.root.join("approval.json");
    session.authority = Some(Authority {
        settings: &declined,
        owner: Some("owner"),
        config: &config.settings,
    });
    assert!(
        session
            .approve(&release, "owner", |_| panic!("unexpected start"))
            .unwrap_err()
            .to_string()
            .contains("not confirmed")
    );
    assert!(!file.exists());
    session.authority.as_mut().unwrap().settings = &settings;
    let approved = session.approve(&release, "owner", confirmed)?;
    assert_eq!(session.show()?["approval"], approved["confirmation"]);
    let key = &approved["confirmation"]["key"];
    assert!(key.is_string());
    assert!(!approved.to_string().contains("owner"));
    let saved: Value = serde_json::from_slice(&fs::read(&file)?)?;
    for field in ["operator", "proof", "signature"] {
        let mut edited = saved.clone();
        match field {
            "operator" => edited["operator"] = json!("other"),
            "proof" => edited["proof"] = Value::Null,
            _ => edited["proof"]["signature"] = json!([]),
        }
        fs::write(&file, edited.to_string())?;
        assert!(
            session
                .consume(&release, "1.0.0", |_| panic!("unexpected prompt"))
                .is_err()
        );
    }
    assert_eq!(calls(&root, "backup")?, 0);
    fs::write(&file, saved.to_string())?;
    let proposal = session.start(&release, false, |answer| {
        assert_eq!(answer, release.digest);
        Ok(())
    })?;
    assert_eq!(
        proposal["record"]["confirmations"][0]["digest"],
        approved["digest"]
    );
    let id = proposal["digest"].as_str().unwrap();
    session.authority.as_mut().unwrap().settings = &declined;
    assert!(session.back(id, |_| panic!("unexpected start")).is_err());
    assert_eq!(calls(&root, "rollback")?, 0);
    assert!(
        !session
            .root
            .join(format!("approve-way-back-{id}.json"))
            .exists()
    );
    session.authority.as_mut().unwrap().settings = &settings;
    assert_eq!(session.back(id, confirmed)?["state"], "restored");
    let shown = session.show()?;
    assert!(!shown.to_string().contains("owner"));
    assert_eq!(shown["confirmations"][1]["digest"], id);
    for item in shown["confirmations"].as_array().unwrap() {
        assert_eq!(item["verified"], true, "{item}");
        assert_eq!(item["method"], "touch-id");
        assert_eq!(item["key"], *key);
    }
    fs::write(file, saved.to_string())?;
    assert!(
        session
            .start(&release, false, |_| panic!("approval reused"))
            .is_err()
    );
    assert_eq!(calls(&root, "update")?, 1);
    fs::write(root.join("keys"), "unreadable")?;
    assert_eq!(session.show()?["confirmations"][0]["verified"], false);
    fs::remove_file(session.root.join(format!("approve-way-back-{id}.json")))?;
    let missing = session.show()?;
    assert_eq!(missing["digest"], shown["digest"]);
    assert!(missing["confirmations"][1]["problem"].is_string());
    Ok(())
}

#[test]
fn settlement_reports_changes_since_confirmation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = fake(&root, "unknown")?;
    let settings = software(&root, 7)?;
    let open = || -> Result<Session<'_>> {
        let mut session = Session::open("sample", &config, &root)?;
        session.authority = Some(Authority {
            settings: &settings,
            owner: Some("owner"),
            config: &config.settings,
        });
        Ok(session)
    };
    let proposal = open()?.start(&proof("1.1.0"), false, confirmed)?;
    let original = fs::read(&config.settings)?;
    fs::write(&config.settings, "name: changed")?;
    let session = open()?;
    let settled = session.settle(proposal["digest"].as_str().unwrap(), "Checked", confirmed)?;
    assert_eq!(session.show()?["confirmations"][0]["verified"], true);
    drop(session);

    fs::write(&config.settings, original)?;
    let shown = open()?.show()?;
    assert_eq!(shown["digest"], settled["digest"]);
    let item = &shown["confirmations"][0];
    assert_eq!(item["verified"], false);
    assert_eq!(
        item["problem"],
        "deployment settings changed after this confirmation. It cannot be checked with the current settings"
    );
    Ok(())
}

#[test]
fn settlement_rechecks_the_observed_version_and_reports_the_proof() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let config = fake(&root, "unknown")?;
    let settings = software(&root, 7)?;
    let mut changed = settings.clone();
    let dir = root.clone();
    changed.test_signer = Some(std::sync::Arc::new(DuringPrompt {
        signer: settings.test_signer.clone().unwrap(),
        edit: Box::new(move || change_stack(&dir, |state| state["version"] = json!("1.0.1"))),
    }));
    let mut session = Session::open("sample", &config, &root)?;
    let view = session.start(&proof("1.1.0"), false, confirmed)?;
    let id = view["digest"].as_str().unwrap();
    session.authority = Some(Authority {
        settings: &changed,
        owner: Some("owner"),
        config: &config.settings,
    });
    let error = session.settle(id, "Checked", confirmed).unwrap_err();
    assert!(error.to_string().contains("version changed"));
    assert!(session.pending()?);
    session.authority.as_mut().unwrap().settings = &settings;
    session.settle(id, "Checked", confirmed)?;
    let shown = session.show()?;
    let item = &shown["confirmations"][0];
    assert_eq!(item["verified"], true, "{item}");
    assert_eq!(item["method"], "touch-id");
    assert!(item["key"].is_string());
    assert_eq!(calls(&root, "rollback")?, 0);
    Ok(())
}

#[test]
fn administrator_blocks_production_approval_start_back_and_settlement() -> Result<()> {
    use crate::presence::tests::{blocked, refused};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let mut config = fake(&root, "health")?;
    config.kind = Kind::Production;
    config.way_back = Way::Propose;
    let denied = blocked(&root)?;
    let settings = software(&root, 7)?;
    let release = proof("1.1.0");
    let mut session = Session::open("sample", &config, &root)?;
    session.authority = Some(Authority {
        settings: &denied,
        owner: Some("owner"),
        config: &config.settings,
    });
    refused(session.approve(&release, "owner", |_| panic!("unexpected start")));
    assert!(!session.root.join("approval.json").exists());
    session.authority.as_mut().unwrap().settings = &settings;
    session.approve(&release, "owner", confirmed)?;
    session.authority.as_mut().unwrap().settings = &denied;
    refused(session.consume(&release, "1.0.0", |_| panic!("unexpected prompt")));
    assert!(session.root.join("approval.json").exists());
    session.authority.as_mut().unwrap().settings = &settings;
    let proposal = session.start(&release, false, confirmed)?;
    let id = proposal["digest"].as_str().unwrap();
    session.authority.as_mut().unwrap().settings = &denied;
    refused(session.back(id, |_| panic!("unexpected start")));
    refused(session.settle(id, "Checked", |_| panic!("unexpected start")));
    for action in ["approve-way-back", "settle-deployment"] {
        assert!(!session.root.join(format!("{action}-{id}.json")).exists());
    }
    assert!(session.pending()?);
    assert_eq!(calls(&root, "rollback")?, 0);
    Ok(())
}
