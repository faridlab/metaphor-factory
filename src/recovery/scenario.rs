use super::*;
use crate::store::LocalLease;
use crate::{
    presence::{Proof, Signed, Signer},
    workflow::weekly::deploy::tests::{calls, fake, two_releases},
};
use approval::{Grant, Subject};
use p256::ecdsa::{Signature, SigningKey, signature::Signer as _};
use std::{
    fmt::Write as _, fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::atomic::AtomicBool,
};

struct Key(SigningKey);

fn hex(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

impl Key {
    fn public(&self) -> String {
        hex(self.0.verifying_key().to_sec1_point(false).as_bytes())
    }
}

impl Signer for Key {
    fn sign(&self, message: &[u8], _: &str) -> Result<Signed> {
        let signature: Signature = self.0.sign(message);
        Ok(Signed {
            format: 1,
            public_key: self.public(),
            signature: hex(&signature.to_bytes()),
        })
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    deployments: BTreeMap<String, Target>,
    watch: watch::Settings,
    approval: presence::Settings,
    key: Key,
}

impl Fixture {
    fn new(production: bool, mode: &str) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
        let mut config = serde_json::to_value(fake(&root, mode)?)?;
        let script = root.join("restart");
        fs::write(&script, "#!/bin/sh\necho call >> restarted\n")?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        config["restart"] = json!([script]);
        config["way_back"] = json!("propose");
        let watch = serde_json::from_value(
            json!({"interval_seconds":1,"probe_seconds":5,"targets":{
                "sample":{"tracker":"demo","for_seconds":2,"recover_seconds":2,"settle_seconds":0,
                "recovery":{"after_release_seconds":300,"confirm_seconds":60,"approval_seconds":900}}
            }}),
        )?;
        let key = Key(SigningKey::from_slice(&[9; 32]).unwrap());
        let enrolment = root.join("keys");
        fs::write(&enrolment,json!({"format":1,"keys":[{"public_key":key.public(),"method":"touch-id","added":"2026-01-01"}]}).to_string())?;
        let approval = serde_json::from_value(
            json!({"presence":"touch-id","enrolment":enrolment,"key_file":root.join("unused")}),
        )?;
        store.connection.execute_batch("INSERT INTO watcher(session,started,beat,stale_after,ready) VALUES(1,unixepoch(),unixepoch(),300,1);
            INSERT INTO watch_targets VALUES('sample',0,json_object('at',unixepoch(),'health','failing','check_failed',1));")?;
        store.connection.execute("INSERT INTO incidents(target,production,tracker,marker,details,deployment,work)
            VALUES('sample',?1,'demo','marker',json_object('started_at',unixepoch(),'opened_at',unixepoch(),'returns',0),'{}',?2)",
            (production,json!({"explanation":{"first_step":{"kind":"roll_back"}}}).to_string()))?;
        Ok(Self {
            _temp: dir,
            root,
            store,
            deployments: BTreeMap::from([("sample".into(), serde_json::from_value(config)?)]),
            watch,
            approval,
            key,
        })
    }

    fn controls(&self) -> Controls<'_> {
        Controls {
            deployments: &self.deployments,
            watch: Some(&self.watch),
            approval: Some(&self.approval),
        }
    }

    fn signed(&self, subject: Subject<'_>, at: i64, expiry: i64) -> Result<Grant> {
        let mut proof = Proof::prepare_statement(Some(&self.approval), |details| {
            subject.bytes(details, "owner", at, expiry)
        })?;
        proof.confirm_statement(&self.key, "fixture", "target", "sample")?;
        Ok(serde_json::from_value(
            json!({"operator":"owner","signed_at":at,"expiry":expiry,"proof":proof}),
        )?)
    }

    fn rule(&self, step: Step) -> Result<()> {
        let db = &self.store.connection;
        let now = clock(db)?;
        let terms = rules::Terms {
            target: "sample".into(),
            kind: "test",
            steps: vec![step],
            configuration: self.deployments["sample"].binding()?,
            expires: rules::end(
                db,
                &db.query_row("SELECT date('now','+2 days')", [], |r| {
                    r.get::<_, String>(0)
                })?,
            )?,
        };
        let proof = self.signed(Subject::Rule(&terms), now, terms.expires)?;
        db.execute("INSERT INTO recovery_rules(target,steps,configuration,expires,proof) VALUES('sample',?,?,?,?)",
            params![serde_json::to_string(&terms.steps)?,terms.configuration,terms.expires,serde_json::to_string(&proof)?])?;
        Ok(())
    }

    fn tick(&self) -> Result<()> {
        let worker = worker::Worker {
            store: &self.store,
            cancel: &AtomicBool::new(false),
            controls: self.controls(),
        };
        worker.pass(&safety::Watchdog::default())
    }

    fn target_lease(&self) -> Result<LocalLease> {
        Ok(LocalLease::open(
            &self.root.join("deployments/sample/target.lock"),
        )?)
    }

    fn pass(&self) -> Result<Row> {
        self.tick()?;
        Row::load(&self.store.connection, 1)?.context("no recovery")
    }

    fn releases(&self) -> Result<PathBuf> {
        let file = two_releases(&self.root, &self.deployments["sample"])?;
        self.store.connection.execute(
            "UPDATE incidents SET details=json_set(details,'$.started_at',unixepoch()+1),work=?1",
            [json!({"explanation":{"first_step":{"kind":"restart_service"}}}).to_string()],
        )?;
        Ok(file)
    }
}

#[test]
fn failed_release_rolls_back_before_watcher_confirmation() -> Result<()> {
    let f = Fixture::new(false, "bad-release")?;
    f.releases()?;
    let current: Value =
        serde_json::from_slice(&fs::read(f.root.join("deployments/sample/current.json"))?)?;
    assert_eq!(current["record"]["phase"], "proposed");
    f.rule(Step::Rollback)?;
    let row = f.pass()?;
    assert_eq!(row.state, "confirming");
    assert_eq!(row.plan.unwrap().step, Step::Rollback);
    assert_eq!(f.pass()?.state, "confirming");
    f.store.connection.execute("UPDATE incidents SET details=json_set(details,'$.recovered_at',unixepoch()),closed_at=unixepoch()",[])?;
    assert_eq!(f.pass()?.state, "recovered");
    assert_eq!(calls(&f.root, "rollback")?, 1);
    assert!(!f.root.join("restarted").exists());
    assert_eq!(history::verify(&f.store.path, &[])?["state"], "intact");
    Ok(())
}

#[test]
fn edited_or_renamed_snapshot_and_an_extra_update_block_rollback() -> Result<()> {
    let f = Fixture::new(false, "good")?;
    let earlier = f.releases()?;
    let bytes = fs::read(&earlier)?;
    let probe = || -> Result<&'static str> {
        let lock = crate::workflow::weekly::deploy::recovery::Locked::open(
            &f.store,
            "sample",
            &f.deployments["sample"],
        )
        .map_err(anyhow::Error::msg)?;
        lock.plan(1, false, clock(&f.store.connection)? + 1, 300, true)
            .err()
            .context("unexpected plan")
    };
    fs::write(&earlier, "{}")?;
    assert_eq!(probe()?, "previous-unverified");
    fs::write(
        earlier.with_file_name(format!("{}.json", "0".repeat(64))),
        &bytes,
    )?;
    assert_eq!(probe()?, "previous-unverified");
    fs::write(earlier, bytes)?;
    let path = f.root.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let extra = state["history"]["attempts"][1].clone();
    state["history"]["attempts"]
        .as_array_mut()
        .unwrap()
        .push(extra);
    fs::write(path, state.to_string())?;
    assert_eq!(probe()?, "changed-outside");
    assert_eq!(calls(&f.root, "rollback")?, 0);
    Ok(())
}

#[test]
fn production_requires_the_exact_signature_once() -> Result<()> {
    let f = Fixture::new(true, "good")?;
    f.rule(Step::Restart)?;
    let proposal = f.pass()?;
    assert_eq!(proposal.state, "proposed");
    let plan = proposal.plan.unwrap();
    assert!(plan.production);
    let db = &f.store.connection;
    let now = clock(db)?;
    let grant = f.signed(Subject::One(&plan), now, now + 900)?;
    let check = |p: &Plan| grant.check_plan(p, &f.controls(), now);
    check(&plan)?;
    for (key, value) in [
        ("incident", json!(2)),
        ("step", json!("rollback")),
        ("target", json!("other")),
        ("from", json!("0.9.0")),
        ("to", json!("1.2.0")),
        ("deployment", json!("other")),
        ("configuration", json!("other")),
        ("production", json!(false)),
    ] {
        let mut altered = serde_json::to_value(&plan)?;
        altered[key] = value;
        assert!(check(&serde_json::from_value(altered)?).is_err());
    }
    let save = |proof: &Grant| {
        db.execute(
            "UPDATE recoveries SET state='approved',approval=?1",
            [serde_json::to_string(proof).unwrap()],
        )
    };
    save(&f.signed(Subject::One(&plan), now - 901, now - 1)?)?;
    assert_eq!(f.pass()?.reason, "approval-expired");
    assert!(!f.root.join("restarted").exists());
    save(&grant)?;
    assert_eq!(f.pass()?.state, "confirming");
    save(&grant)?;
    assert_eq!(f.pass()?.state, "stopped");
    assert_eq!(fs::read_to_string(f.root.join("restarted"))?, "call\n");
    Ok(())
}

#[test]
fn only_an_active_matching_rule_with_a_current_key_can_start() -> Result<()> {
    let f = Fixture::new(false, "good")?;
    let row = f.pass()?;
    assert_eq!(row.state, "proposed");
    let plan = row.plan.unwrap();
    let db = &f.store.connection;
    let now = clock(db)?;
    let allowed =
        |at| -> Result<bool> { Ok(rules::automatic(db, &f.controls(), &plan, at)?.is_some()) };
    assert!(!allowed(now)?);
    f.rule(Step::Rollback)?;
    assert!(!allowed(now)?);
    rules::withdraw(db, "sample")?;
    f.rule(Step::Restart)?;
    let signed = clock(db)?;
    assert!(allowed(signed)?);
    assert!(!allowed(signed + 4 * 86400)?);
    for sql in [
        "UPDATE recovery_rules SET proof='{}'",
        "UPDATE recovery_rules SET expires=expires+1",
        "UPDATE recovery_rules SET configuration='other'",
        "UPDATE recovery_rules SET steps='[\"restart\",\"rollback\"]'",
        "UPDATE recovery_rules SET withdrawn=unixepoch()",
        "UPDATE recoveries SET rule=2,started=unixepoch()-86300",
    ] {
        db.execute_batch("SAVEPOINT change")?;
        db.execute_batch(sql)?;
        assert!(!allowed(signed)?, "{sql}");
        db.execute_batch("ROLLBACK TO change; RELEASE change")?;
    }
    fs::write(&f.approval.enrolment, r#"{"format":1,"keys":[]}"#)?;
    assert!(!allowed(signed)?);
    assert_eq!(f.pass()?.state, "proposed");
    Ok(())
}

#[test]
fn held_unfinished_and_busy_never_call_restart() -> Result<()> {
    for (mode, reason) in [
        ("held", "held"),
        ("mixed", "state-unknown"),
        ("missing-version", "state-unknown"),
        ("unfinished", "deployment-active"),
        ("busy", "deployment-active"),
    ] {
        let f = Fixture::new(false, mode)?;
        let _lease = if mode == "busy" {
            assert_eq!(f.pass()?.state, "proposed");
            f.rule(Step::Restart)?;
            Some(f.target_lease()?)
        } else {
            None
        };
        assert_eq!(f.pass()?.reason, reason);
        assert!(!f.root.join("restarted").exists());
    }
    Ok(())
}

#[test]
fn interrupted_before_or_after_call_is_never_repeated() -> Result<()> {
    for called in [false, true] {
        let f = Fixture::new(false, "good")?;
        let db = &f.store.connection;
        assert_eq!(f.pass()?.state, "proposed");
        f.rule(Step::Restart)?;
        if called {
            db.execute_batch("CREATE TRIGGER fail_result BEFORE INSERT ON history_entries WHEN NEW.reason='effect-result' BEGIN SELECT RAISE(ABORT,'unavailable'); END;")?;
        } else {
            db.execute_batch("UPDATE recoveries SET state='running',started=unixepoch()")?;
        }
        if called {
            assert_eq!(f.pass()?.state, "running");
        }
        for _ in 0..2 {
            assert_eq!(f.pass()?.reason, "outcome-unknown");
        }
        assert_eq!(
            fs::read_to_string(f.root.join("restarted"))
                .unwrap_or_default()
                .lines()
                .count(),
            usize::from(called)
        );
    }
    Ok(())
}

#[test]
fn failed_start_write_prevents_any_effect() -> Result<()> {
    let fixture = Fixture::new(false, "good")?;
    assert_eq!(fixture.pass()?.state, "proposed");
    fixture.rule(Step::Restart)?;
    fixture.store.connection.execute_batch("CREATE TRIGGER fail_start BEFORE INSERT ON history_entries WHEN NEW.decision='started' BEGIN SELECT RAISE(ABORT,'unavailable'); END;")?;
    assert_eq!(fixture.pass()?.state, "proposed");
    assert!(!fixture.root.join("restarted").exists());
    Ok(())
}

#[test]
fn disabling_recovery_closes_waits_and_events_are_append_only() -> Result<()> {
    let fixture = Fixture::new(false, "good")?;
    assert_eq!(fixture.pass()?.state, "proposed");
    let db = &fixture.store.connection;
    let tx = history::immediate(db)?;
    retire(&tx, None)?;
    tx.commit()?;
    assert_eq!(fixture.pass()?.reason, "incident-closed");
    assert!(db.execute("DELETE FROM recovery_events", []).is_err());
    assert!(
        db.execute("UPDATE recovery_events SET reason='edited'", [])
            .is_err()
    );
    Ok(())
}

#[test]
fn upgrading_watch_schema_preserves_incidents_without_starting_a_step() -> Result<()> {
    let fixture = Fixture::new(false, "good")?;
    let db = &fixture.store.connection;
    db.execute_batch(
        "DROP TABLE recovery_waits; DROP TABLE recovery_events; DROP TABLE recoveries; DROP TABLE recovery_rules;",
    )?;
    db.pragma_update(None, "user_version", crate::store::WATCH_VERSION)?;
    let store = Store::open_for_write(&fixture.store.path)?;
    assert_eq!(
        crate::store::schema_version(&store.connection)?,
        crate::store::SCHEMA_VERSION
    );
    assert!(Row::load(&store.connection, 1)?.is_none());
    assert_eq!(Observation::load(&store.connection, 1)?.target, "sample");
    Ok(())
}

#[test]
fn shared_lease_wait_is_visible_bounded_and_releases_the_target() -> Result<()> {
    for expired in [true, false] {
        let f = Fixture::new(false, "good")?;
        let db = &f.store.connection;
        f.rule(Step::Restart)?;
        let lease = f.store.lock_orcargo()?;
        f.tick()?;
        drop(f.target_lease()?);
        let status = database::status(db, &f.controls())?;
        assert_eq!(status["waiting"][0]["incident"], 1);
        assert!(Row::load(db, 1)?.is_none());
        if expired {
            db.execute_batch(
                "UPDATE incidents SET details=json_set(details,'$.opened_at',unixepoch()-60)",
            )?;
            assert_eq!(f.pass()?.reason, "orcargo-busy");
            drop(lease);
            assert_eq!(f.pass()?.state, "stopped");
            assert!(!f.root.join("restarted").exists());
        } else {
            drop(lease);
            assert_eq!(f.pass()?.state, "confirming");
            assert_eq!(fs::read_to_string(f.root.join("restarted"))?, "call\n");
        }
        assert_eq!(database::status(db, &f.controls())?["waiting"], json!([]));
    }
    Ok(())
}

#[test]
fn measured_in_time_survives_lease_contention_and_late_pass() -> Result<()> {
    let f = Fixture::new(false, "good")?;
    f.rule(Step::Restart)?;
    assert_eq!(f.pass()?.state, "confirming");
    let db = &f.store.connection;
    db.execute_batch(
        "UPDATE incidents SET details=json_set(details,'$.recovered_at',unixepoch())",
    )?;
    let target = f.target_lease()?;
    assert_eq!(f.pass()?.state, "confirming");
    drop(target);
    let shared = f.store.lock_orcargo()?;
    assert_eq!(f.pass()?.state, "confirming");
    drop(shared);
    db.execute_batch(
        "UPDATE recoveries SET started=unixepoch()-70,deadline=unixepoch()-5;
        UPDATE incidents SET details=json_set(details,'$.recovered_at',unixepoch()-10)",
    )?;
    assert_eq!(f.pass()?.state, "recovered");
    Ok(())
}

#[test]
fn confirmation_deadline_distinguishes_late_health_from_busy_leases() -> Result<()> {
    for reason in ["not-recovered", "deployment-active", "orcargo-busy"] {
        let f = Fixture::new(false, "good")?;
        f.rule(Step::Restart)?;
        assert_eq!(f.pass()?.state, "confirming");
        f.store.connection.execute_batch(
            "UPDATE recoveries SET started=unixepoch()-70,deadline=unixepoch()-5;
             UPDATE incidents SET details=json_set(details,'$.recovered_at',unixepoch()-10)",
        )?;
        let _lease = match reason {
            "deployment-active" => Some(f.target_lease()?),
            "orcargo-busy" => Some(f.store.lock_orcargo()?),
            _ => {
                f.store.connection.execute_batch(
                    "UPDATE incidents SET details=json_set(details,'$.recovered_at',unixepoch())",
                )?;
                None
            }
        };
        assert_eq!(f.pass()?.reason, reason);
        assert_eq!(fs::read_to_string(f.root.join("restarted"))?, "call\n");
    }
    Ok(())
}

#[test]
fn production_approval_checks_presence_and_liveness_before_signing() -> Result<()> {
    // The incident was opened on test. The target is now production.
    let mut f = Fixture::new(false, "good")?;
    let mut target = serde_json::to_value(&f.deployments["sample"])?;
    target["kind"] = json!("production");
    f.deployments
        .insert("sample".into(), serde_json::from_value(target)?);
    let db = &f.store.connection;
    let proposal = f.pass()?;
    assert!(proposal.plan.unwrap().production);
    let approve = |controls: &Controls<'_>| {
        approval::approve_with(&f.store, controls, 1, &proposal.digest, "owner", &f.key)
    };
    assert!(
        approve(&f.controls())
            .unwrap_err()
            .to_string()
            .contains("live watcher")
    );
    let _lease = LocalLease::open(&f.root.join("watch.lock"))?;
    let terminal = serde_json::from_value(json!({"presence":"terminal","enrolment":"keys"}))?;
    assert!(
        approve(&Controls {
            approval: Some(&terminal),
            ..f.controls()
        })
        .unwrap_err()
        .to_string()
        .contains("Touch ID")
    );
    db.execute_batch(
        "UPDATE incidents SET details=json_set(details,'$.recovered_at',unixepoch())",
    )?;
    assert!(approve(&f.controls()).is_err());
    db.execute_batch("UPDATE incidents SET details=json_remove(details,'$.recovered_at')")?;
    assert_eq!(approve(&f.controls())?["state"], "approved");
    assert!(!f.root.join("restarted").exists());
    assert!(approve(&f.controls()).is_err());
    assert_eq!(f.pass()?.state, "confirming");
    db.execute_batch(
        "UPDATE incidents SET details=json_set(details,'$.recovered_at',unixepoch())",
    )?;
    assert_eq!(f.pass()?.state, "recovered");
    assert_eq!(fs::read_to_string(f.root.join("restarted"))?, "call\n");
    assert_eq!(history::verify(&f.store.path, &[])?["state"], "intact");
    Ok(())
}

#[test]
fn service_recovers_while_waiting_for_a_step() -> Result<()> {
    for approved in [true, false] {
        let f = Fixture::new(false, "good")?;
        let proposal = f.pass()?;
        if approved {
            let _lease = LocalLease::open(&f.root.join("watch.lock"))?;
            approval::approve_with(
                &f.store,
                &f.controls(),
                1,
                &proposal.digest,
                "owner",
                &f.key,
            )?;
        }
        f.store.connection.execute_batch(
            "UPDATE incidents SET details=json_set(details,'$.recovered_at',unixepoch())",
        )?;
        assert_eq!(f.pass()?.reason, "recovered-first");
        let report = database::show(&f.store.connection, &f.controls(), 1)?;
        assert_eq!(
            report["message"],
            "The service recovered before a step ran. Nothing was done."
        );
        assert_eq!(
            report["events"].as_array().unwrap().last().unwrap()["message"],
            report["message"]
        );
        assert!(!f.root.join("restarted").exists());
    }
    Ok(())
}

#[test]
fn old_failed_attempt_or_manual_update_after_release_prevents_any_step() -> Result<()> {
    for manual in [false, true] {
        let f = Fixture::new(false, "good")?;
        if manual {
            f.releases()?;
        }
        let path = f.root.join("state.json");
        let mut state: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let extra = json!({"kind":"update","from":state["version"],"to":"2.0.0",
            "started":2000,"first":2000,"before":2000,"finished":2001,
            "ending":if manual {"succeeded"} else {"failed"},"proven":manual});
        state["history"]["attempts"]
            .as_array_mut()
            .unwrap()
            .push(extra);
        if manual {
            state["version"] = json!("2.0.0");
        }
        fs::write(path, state.to_string())?;
        let row = f.pass()?;
        assert_eq!(row.reason, "changed-outside");
        assert!(row.plan.is_none());
        assert_eq!(calls(&f.root, "rollback")?, 0);
        assert!(!f.root.join("restarted").exists());
    }
    Ok(())
}

#[test]
fn administrator_blocks_standing_rules_without_preventing_withdrawal() -> Result<()> {
    use crate::presence::tests::{blocked, refused};
    let f = Fixture::new(false, "good")?;
    let denied = blocked(&f.root)?;
    let controls = Controls {
        approval: Some(&denied),
        ..f.controls()
    };
    let db = &f.store.connection;
    let until: String = db.query_row("SELECT date('now','+2 days')", [], |r| r.get(0))?;
    let terms = rules::Terms {
        target: "sample".into(),
        kind: "test",
        steps: vec![Step::Restart],
        configuration: f.deployments["sample"].binding()?,
        expires: rules::end(db, &until)?,
    };
    refused(Subject::Rule(&terms).sign(
        &denied,
        &crate::presence::tests::NoPrompt,
        "owner",
        clock(db)?,
        terms.expires,
    ));
    refused(rules::allow(
        &f.store,
        &controls,
        "sample",
        &[Step::Restart],
        &until,
        "owner",
    ));
    assert_eq!(
        db.query_row("SELECT count(*) FROM recovery_rules", [], |r| r
            .get::<_, u32>(0))?,
        0
    );
    f.rule(Step::Restart)?;
    let rule = rules::Rule::load(db, 1)?;
    assert_eq!(rule.view(&controls, clock(db)?)["applies"], false);
    rules::withdraw(db, "sample")?;
    Ok(())
}

#[test]
fn administrator_blocks_individual_recovery_before_signing() -> Result<()> {
    use crate::presence::tests::{NoPrompt, blocked, refused};
    let f = Fixture::new(true, "good")?;
    let proposal = f.pass()?;
    let _lease = LocalLease::open(&f.root.join("watch.lock"))?;
    let denied = blocked(&f.root)?;
    let controls = Controls {
        approval: Some(&denied),
        ..f.controls()
    };
    refused(approval::approve_with(
        &f.store,
        &controls,
        1,
        &proposal.digest,
        "owner",
        &NoPrompt,
    ));
    assert_eq!(
        f.store
            .connection
            .query_row("SELECT count(approval) FROM recoveries", [], |r| r
                .get::<_, u32>(0))?,
        0
    );
    assert!(!f.root.join("restarted").exists());
    Ok(())
}

#[test]
fn incident_during_a_stage_stays_manual_even_after_the_stage_ends() -> Result<()> {
    let fixture = Fixture::new(false, "good")?;
    fixture.store.connection.execute(
        "UPDATE incidents SET deployment=json_object('state','staged')",
        [],
    )?;
    fixture.rule(Step::Restart)?;
    assert_eq!(fixture.pass()?.reason, "rollout-stage");
    assert!(!fixture.root.join("restarted").exists());
    Ok(())
}
