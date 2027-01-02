use super::*;
use crate::run::TaskRef;
use anyhow::{Context, Result};
use serde_json::json;
use std::os::unix::fs::symlink;

const SERVICE: &str = r"
import os, pathlib, socket, sys, time
env = os.environ
root = pathlib.Path(sys.argv[1])
run = env['FACTORY_DB_PREFIX']
assert len(run) <= 63 and run.isidentifier() and run.islower()
assert 'FACTORY_TEMP_DIR' not in env and 'FACTORY_COMPOSE_PROJECT' not in env
db = root / run
assert db.read_text() == 'clean'
db.write_text(run)
pathlib.Path(env['FACTORY_CACHE_DIR'], 'only').touch(exist_ok=False)
with socket.socket() as server:
    server.bind(('127.0.0.1', int(env['FACTORY_PORT_START'])))
    server.listen()
    (root / ('ready'+run)).touch()
    while len(list(root.glob('ready*'))) < 2:
        time.sleep(.01)
    with socket.create_connection(server.getsockname()) as client:
        conn, _ = server.accept()
        conn.sendall(db.read_bytes())
        assert client.recv(100) == run.encode()
";

fn register(store: &Store, issue: u32) -> Result<RunId> {
    let run = store
        .register(TaskRef::new("fixture".into(), issue.try_into()?)?)?
        .id;
    store.set_status(run, crate::run::RunStatus::Checking)?;
    fs::create_dir_all(
        store
            .state_dir()?
            .join(format!("artifacts/run-{}", run.get())),
    )?;
    Ok(run)
}

fn fixture(root: &Path, first: u16, count: u16) -> Result<Policy> {
    let hook = |script: &str| {
        json!({
            "program": "/bin/sh", "args": ["-ec", script, "fixture", root],
            "environment_variables": ["FACTORY_DB_PREFIX"]
        })
    };
    let data = serde_json::to_vec(&json!({
        "version":1, "attempts":1, "timeout_seconds":120, "write_paths":["src"],
        "slot":{"first_port":first,"ports_per_slot":1,"count":count,
            "prepare":hook(r#"test -z "${FACTORY_CACHE_DIR+x}"; cp "$1/template" "$1/$FACTORY_DB_PREFIX""#),
            "remove":hook(r#"test ! -f "$1/block"; rm -f "$1/$FACTORY_DB_PREFIX""#)},
        "gates":[{"name":"web","operation":{"kind":"native","program":"python3","args":["-c",SERVICE,root]},
            "environment_variables":["FACTORY_PORT_START","FACTORY_DB_PREFIX","FACTORY_CACHE_DIR"]}]
    }))?;
    let file = root.join("policy.json");
    fs::write(&file, &data)?;
    fs::write(root.join("template"), "clean")?;
    let mut policy = Policy::decode(&data)?;
    policy.bind_path(root, &file)?;
    Ok(policy)
}

fn acquire(
    store: &Store,
    run: RunId,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Slot, WorkflowError> {
    let base = Revision::try_from("a".repeat(40))?;
    Slot::acquire(store, run, policy, &base, "fixture", cancel)
}

#[test]
fn parallel_web_services_use_separate_ports_and_template_copies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = root.join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    let policy = fixture(root, 20100, 256)?;
    let runs = [register(&store, 1)?, register(&store, 2)?];
    let checkout = root.join("checkout");
    fs::create_dir(&checkout)?;
    crate::git::output(&checkout, &["init", "-q"])?;
    crate::git::output(
        &checkout,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "Fixture",
        ],
    )?;
    let base: Revision = crate::git::text(&checkout, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?;
    let serve = |run| -> Result<String> {
        let store = Store::open_for_write(&db)?;
        let _lease = store.lock_workflow(run)?;
        let slot = acquire(&store, run, &policy, &AtomicBool::new(false))?;
        let gate = &policy.document.gates[0];
        let record = gate.run_in_slot(
            &checkout,
            &base,
            "fixture",
            Duration::from_secs(120),
            &AtomicBool::new(false),
            (None, policy.scanner(root), Some(&slot)),
        )?;
        anyhow::ensure!(
            record.outcome == GateOutcome::Passed,
            "{}",
            record.redacted_log()
        );
        assert_eq!(
            serde_json::to_value(&record)?["environment_variables"],
            json!([
                "FACTORY_CACHE_DIR",
                "FACTORY_DB_PREFIX",
                "FACTORY_PORT_START"
            ])
        );
        let mark = slot.mark.clone();
        cleanup(&store, run, Some(&policy))?;
        assert!(!root.join(format!("{mark}_")).exists());
        Ok(mark)
    };
    std::thread::scope(|scope| -> Result<()> {
        let a = scope.spawn(|| serve(runs[0]));
        let b = scope.spawn(|| serve(runs[1]));
        assert_ne!(a.join().unwrap()?, b.join().unwrap()?);
        Ok(())
    })?;
    assert_eq!(fs::read_to_string(root.join("template"))?, "clean");
    Ok(())
}

#[test]
fn busy_port_and_stopped_runner_hold_the_range_until_verified_removal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let db = root.join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    let occupied = (20500..21000)
        .find_map(|port| {
            let listener = TcpListener::bind(("127.0.0.1", port)).ok()?;
            port_free(port + 1).then_some(listener)
        })
        .context("no adjacent loopback ports")?;
    let first = occupied.local_addr()?.port();
    let policy = fixture(root, first, 2)?;
    let run = register(&store, 1)?;
    let lease = store.lock_workflow(run)?;
    let slot = acquire(&store, run, &policy, &AtomicBool::new(false))?;
    assert_eq!(slot.first, first + 1);
    assert!(store.confirm_stopped(run).is_err());
    let foreign = root.join(format!("{}_other", slot.mark));
    fs::write(&foreign, "keep")?;
    symlink(&foreign, slot.cache.join("link"))?;
    drop(lease);
    drop(store);
    fs::write(root.join("block"), "")?;
    let reopened = Store::open_for_write(&db)?;
    assert!(reopened.confirm_stopped(run).is_err());
    assert!(
        reopened
            .audit(run)?
            .slot
            .context("missing slot")?
            .recovery_required
    );
    let receipt = root.join("artifacts/run-1/slot-remove.json");
    let failed: GateRecord = serde_json::from_slice(&fs::read(&receipt)?)?;
    assert!(failed.outcome == GateOutcome::Failed);
    let second = register(&reopened, 2)?;
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(350));
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        assert!(matches!(
            acquire(&reopened, second, &policy, &cancel),
            Err(WorkflowError::Cancelled)
        ));
    });
    let events = reopened.events_after(second, 0)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].name, "resource_wait");
    assert!(
        events[0]
            .summary
            .as_deref()
            .is_some_and(|s| s.contains("port"))
    );
    reopened.connection.execute(
        "INSERT INTO attempts(run_id,status,role) VALUES (?1,'completed','implement')",
        [second.get()],
    )?;
    reopened.gate_event(second, "gate_started", "web")?;
    let next = reopened.events_after(second, events[0].id)?;
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].name, "gate_started");
    fs::remove_file(root.join("block"))?;
    let original = fs::read(root.join("policy.json"))?;
    fs::write(
        root.join("policy.json"),
        [original.as_slice(), b" "].concat(),
    )?;
    assert!(reopened.confirm_stopped(run).is_err());
    fs::write(root.join("policy.json"), original)?;
    let backup = root.join("backup");
    fs::rename(&slot.temp, &backup)?;
    symlink(root, &slot.temp)?;
    assert!(reopened.confirm_stopped(run).is_err());
    fs::remove_file(&slot.temp)?;
    fs::rename(&backup, &slot.temp)?;
    assert_eq!(reopened.confirm_stopped(run)?, 1);
    let removed: GateRecord = serde_json::from_slice(&fs::read(receipt)?)?;
    assert!(removed.outcome == GateOutcome::Passed);
    assert!(!slot.cache.exists() && !slot.temp.exists());
    assert!(foreign.exists());
    assert!(reopened.audit(run)?.slot.is_none());
    Ok(())
}

#[test]
fn named_limits_are_all_or_nothing_and_pressure_precedes_reservation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
    let a = register(&store, 1)?;
    let b = register(&store, 2)?;
    let mut limits: ResourceLimits = serde_json::from_value(json!({"counts":{"a":1,"b":1}}))?;
    let both = ["a".to_owned(), "b".to_owned()];
    assert!(limits.try_take(&store, a, &both[1..])?.is_none());
    assert!(limits.try_take(&store, b, &both)?.is_some());
    assert!(limits.try_take(&store, b, &both[..1])?.is_none());
    release(&store, a)?;
    release(&store, b)?;
    limits.min_free_disk_bytes = u64::MAX;
    assert!(
        limits
            .try_take(&store, b, &both)?
            .context("disk check")?
            .contains("disk")
    );
    limits.min_free_disk_bytes = 0;
    assert!(limits.try_take(&store, a, &both)?.is_none());
    Ok(())
}

#[test]
fn failure_and_cancellation_clean_up_before_returning() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let policy = fixture(root, 21200, 50)?;
    let run = register(&store, 1)?;
    let base = Revision::try_from("b".repeat(40))?;
    let input = input(root, run, &policy, &base);
    let cancel = AtomicBool::new(false);
    let result = with_slot(&store, &input, &cancel, |slot| {
        let slot = slot.ok_or(WorkflowError::Policy)?;
        assert!(root.join(format!("{}_", slot.mark)).is_file());
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        Err::<(), _>(WorkflowError::Cancelled)
    });
    assert!(matches!(result, Err(WorkflowError::Cancelled)));
    store.ensure_resources_released(run)?;
    assert!(!root.join(format!("{}_", mark(&store, run)?)).exists());

    fs::remove_file(root.join("template"))?;
    let failed = Inputs {
        run: register(&store, 2)?,
        ..input
    };
    let result = with_slot(&store, &failed, &AtomicBool::new(false), |_| Ok(()));
    assert!(matches!(result, Err(WorkflowError::GateHeld(name)) if name == "slot-prepare"));
    store.ensure_resources_released(failed.run)?;
    let receipt: GateRecord =
        serde_json::from_slice(&fs::read(root.join("artifacts/run-2/slot-remove.json"))?)?;
    assert!(receipt.outcome == GateOutcome::Passed);
    Ok(())
}

#[test]
fn three_builds_block_a_fourth_until_a_stopped_runner_is_recovered() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("factory.sqlite3");
    let store = Store::open_for_write(&db)?;
    let builds = ["rust-build".to_owned()];
    let limits: ResourceLimits = serde_json::from_value(json!({"counts":{"rust-build":4}}))?;
    let first = register(&store, 1)?;
    for run in [first, register(&store, 2)?, register(&store, 3)?] {
        assert!(limits.try_take(&store, run, &builds)?.is_none());
    }
    let other = Store::open_for_write(&db)?;
    let fourth = register(&other, 4)?;
    assert!(limits.try_take(&other, fourth, &builds)?.is_some());
    assert_eq!(other.confirm_stopped(first)?, 1);
    assert!(limits.try_take(&other, fourth, &builds)?.is_none());
    Ok(())
}

#[test]
fn legacy_plan_and_digest_are_independent_of_operator_limits() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let bytes = br#"{"version":1,"attempts":1,"timeout_seconds":5,"write_paths":["src"],
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}]}"#;
    let mut policy = Policy::decode(bytes)?;
    let plan = serde_json::to_value(policy.plan())?;
    let mut digest = String::new();
    for byte in Sha256::digest(bytes) {
        write!(digest, "{byte:02x}")?;
    }
    assert_eq!(plan["policy"], digest);
    assert!(plan.get("slot").is_none() && plan.get("gate_resources").is_none());
    policy.set_resource_limits(&ResourceLimits {
        min_free_disk_bytes: u64::MAX,
        ..ResourceLimits::default()
    })?;
    assert_eq!(serde_json::to_value(policy.plan())?, plan);
    Ok(())
}

fn held_address_is_busy(address: IpAddr) -> Result<()> {
    let listener = match TcpListener::bind((address, 0)) {
        Ok(listener) => listener,
        Err(error)
            if address.is_ipv6()
                && matches!(
                    error.raw_os_error(),
                    Some(nix::libc::EAFNOSUPPORT | nix::libc::EADDRNOTAVAIL)
                ) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let port = listener.local_addr()?.port();
    assert!(
        !port_free(port),
        "missed listener at {address} on port {port}"
    );
    Ok(())
}

#[test]
fn ipv4_wildcard_blocks_slot() -> Result<()> {
    held_address_is_busy(Ipv4Addr::UNSPECIFIED.into())
}

#[test]
fn ipv4_loopback_blocks_slot() -> Result<()> {
    held_address_is_busy(Ipv4Addr::LOCALHOST.into())
}

#[test]
fn ipv6_wildcard_blocks_slot() -> Result<()> {
    held_address_is_busy(Ipv6Addr::UNSPECIFIED.into())
}

#[test]
fn ipv6_loopback_blocks_slot() -> Result<()> {
    held_address_is_busy(Ipv6Addr::LOCALHOST.into())
}

fn input<'a>(root: &'a Path, run: RunId, policy: &'a Policy, base: &'a Revision) -> Inputs<'a> {
    Inputs {
        run,
        source: root,
        workspace_root: root,
        state_dir: root,
        expected_base: base,
        scope: Path::new("."),
        environment: "test",
        task: "fixture",
        policy,
        brief: None,
        worker: None,
        orcargo: None,
    }
}

#[test]
fn failed_cleanup_preserves_gate_failure() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let policy = fixture(root, 21300, 50)?;
    let run = register(&store, 1)?;
    let base = Revision::try_from("a".repeat(40))?;
    fs::write(root.join("block"), "")?;
    let result = with_slot(
        &store,
        &input(root, run, &policy, &base),
        &AtomicBool::new(false),
        |_| Err::<(), _>(WorkflowError::GateHeld("web".into())),
    );
    assert!(matches!(result, Err(WorkflowError::GateHeld(name)) if name == "web"));
    let events = store.events_after(run, 0)?;
    assert!(events.iter().any(|event| {
        event
            .summary
            .as_deref()
            .is_some_and(|s| s.contains("cleanup pending") && s.contains("slot-remove"))
    }));
    assert!(store.ensure_resources_released(run).is_err());
    Ok(())
}

#[test]
fn reviewed_result_survives_pending_cleanup_and_recovery() -> Result<()> {
    use crate::run::RunStatus;
    use crate::workflow::ReviewReady;

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let policy = fixture(root, 21400, 50)?;
    let run = register(&store, 1)?;
    let base = Revision::try_from("a".repeat(40))?;
    let tested = Revision::try_from("b".repeat(40))?;
    let handoff = root.join("artifacts/run-1/handoff.json");
    fs::write(root.join("block"), "")?;
    let ready = with_slot(
        &store,
        &input(root, run, &policy, &base),
        &AtomicBool::new(false),
        |_| {
            store
                .connection
                .execute(
                    "INSERT INTO attempts(run_id,status,role) VALUES (?1,'completed','review')",
                    [run.get()],
                )
                .map_err(StoreError::from)?;
            store.connection.execute(
                "INSERT INTO reviews(run_id,attempt_id,revision,environment,policy,worktree,findings)
                 VALUES (?1,last_insert_rowid(),?2,'test',?3,?4,0)",
                params![run.get(), tested.as_str(), policy.digest, root.to_str()],
            ).map_err(StoreError::from)?;
            fs::write(&handoff, "{}")?;
            Ok(ReviewReady {
                run,
                tested: tested.clone(),
                handoff: handoff.clone(),
                worktree: root.to_owned(),
                review: serde_json::from_value(json!({"summary":"checked","findings":[]}))?,
                draft_decision_for_owner: None,
                health: None,
                measurement: None,
            })
        },
    )?;
    assert_eq!(ready.tested, tested);
    store.set_status(run, RunStatus::AwaitingApproval)?;
    let audit = store.audit(run)?;
    assert!(audit.run.status == RunStatus::AwaitingApproval);
    assert!(audit.slot.context("slot was released")?.recovery_required);
    assert!(
        store
            .events_after(run, 0)?
            .iter()
            .any(|e| e.name == "slot_cleanup_pending")
    );
    assert!(matches!(
        store.approve(run, tested.clone(), "operator"),
        Err(crate::approval::ApprovalError::Store(
            StoreError::Resources(..)
        ))
    ));
    fs::remove_file(root.join("block"))?;
    store.confirm_stopped(run)?;
    store.ensure_resources_released(run)?;
    let recovered = store.audit(run)?;
    assert!(recovered.run.status == RunStatus::AwaitingApproval);
    assert_eq!(
        recovered.review.context("lost review")?.revision,
        tested.as_str()
    );
    assert_eq!(fs::read_to_string(ready.handoff)?, "{}");
    Ok(())
}

#[test]
fn interrupted_folder_creation_only_allows_an_empty_owned_directory() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let store = Store::open_for_write(&root.join("factory.sqlite3"))?;
    let run = register(&store, 1)?;
    let mark = mark(&store, run)?;
    let slot = Slot {
        first: 21500,
        last: 21500,
        cache: state(&store)?.join(format!("{mark}-cache")),
        temp: state(&store)?.join(format!("{mark}-temp")),
        mark,
        identities: [None, None],
        base: Revision::try_from("a".repeat(40))?,
        environment: "test".into(),
        policy: String::new(),
        removal_policy: None,
    };
    store.connection.execute(
        "INSERT INTO run_slots VALUES (?1,?2,?3,?4)",
        params![
            run.get(),
            slot.first,
            slot.last,
            serde_json::to_string(&slot)?
        ],
    )?;
    let refused = || -> Result<()> {
        let message = store.confirm_stopped(run).unwrap_err().to_string();
        assert!(message.contains(&slot.cache.display().to_string()));
        assert!(message.contains("run recover 1 --confirmed-stopped"));
        assert!(store.ensure_resources_released(run).is_err());
        Ok(())
    };
    let target = root.join("other");
    fs::create_dir(&target)?;
    symlink(&target, &slot.cache)?;
    refused()?;
    assert!(target.exists());
    fs::remove_file(&slot.cache)?;
    fs::create_dir(&slot.cache)?;
    let data = slot.cache.join("keep");
    fs::write(&data, "keep")?;
    refused()?;
    assert_eq!(fs::read_to_string(&data)?, "keep");
    fs::remove_file(data)?;
    store.confirm_stopped(run)?;
    assert!(!slot.cache.exists());
    store.ensure_resources_released(run)?;
    Ok(())
}

#[test]
fn local_model_permit_is_exclusive_across_runs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open_for_write(&root.path().join("state.sqlite3"))?;
    let first = register(&store, 1)?;
    let second = register(&store, 2)?;
    let permit = local_permit(&store, first)?;
    assert!(local_permit(&store, second).is_err());
    drop(permit);
    local_permit(&store, second)?;
    Ok(())
}
