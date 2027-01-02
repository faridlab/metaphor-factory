use super::*;
use crate::run::TaskRef;

#[test]
fn watchdog_time_and_capacity_boundaries() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
    let mut rules = Watchdog {
        quiet_seconds: 12,
        issues_per_hour: 1,
        min_free_disk_bytes: 9,
        min_free_memory_bytes: 7,
        ..Watchdog::default()
    };
    assert!(rules.quiet(Duration::from_secs(11)).is_none());
    assert!(rules.quiet(Duration::from_secs(12)).is_some());
    assert!(rules.resources(9, Some(7)).is_none());
    assert!(rules.resources(8, Some(7)).is_some());
    assert!(rules.resources(9, Some(6)).is_some());
    for now in [0, 3600] {
        store.created_issue(now)?;
        assert!(!rules.too_many_issues(&store, now)?);
    }
    store.created_issue(3601)?;
    assert!(rules.too_many_issues(&store, 3601)?);
    assert!(!rules.too_many_issues(&store, 7200)?);
    rules.issues_per_hour = 0;
    rules.quiet_seconds = 0;
    rules.min_free_memory_bytes = 0;
    rules.min_free_disk_bytes = 0;
    assert!(!rules.too_many_issues(&store, 3601)?);
    assert!(rules.quiet(Duration::MAX).is_none());
    assert!(rules.resources(0, Some(0)).is_none());
    Ok(())
}

#[test]
fn failures_count_distinct_runs_and_reset_the_streak() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
    let mut rules = Watchdog {
        issue_failures: 2,
        consecutive_failures: 2,
        ..Watchdog::default()
    };
    let record = |issue: u32, failure: Option<&str>| -> anyhow::Result<_> {
        let id = store
            .register(TaskRef::new("test".into(), issue.try_into()?)?)?
            .id;
        Ok(rules.outcome(&store, id, failure)?)
    };
    assert!(record(1, Some("a"))?.is_none());
    assert!(record(2, None)?.is_none());
    assert!(record(3, Some("a"))?.is_none());
    assert!(record(4, Some("a"))?.is_some());
    assert!(record(5, Some("b"))?.is_none());
    assert!(record(1, Some("a"))?.is_some());
    rules.issue_failures = 0;
    rules.consecutive_failures = 0;
    assert!(rules.outcome(&store, RunId::new(1)?, Some("a"))?.is_none());
    Ok(())
}

#[test]
fn account_failures_group_by_adapter_across_provider_ids() -> anyhow::Result<()> {
    use crate::{provider::ProviderError, supervisor::ExecutionError, workflow::WorkflowError};
    let dir = tempfile::tempdir()?;
    let _scope = enter(dir.path(), &Watchdog::default(), None);
    let registry: crate::registry::Registry = serde_json::from_str(
        r#"[
        {"id":"east","adapter":"codex","roles":["implement"]},
        {"id":"west","adapter":"codex","roles":["implement"]},
        {"id":"other","adapter":"claude","roles":["review"]}
    ]"#,
    )?;
    let signature = |index: usize, id: &str| -> io::Result<String> {
        begin_provider(&registry.entries()[index].install(&crate::spaces::Account::default()))?;
        Ok(failure_signature(&WorkflowError::ProviderCompatibility(
            ExecutionError::Protocol(ProviderError::Compatibility {
                provider: id.into(),
                model: "fixture".into(),
                reason: "sign-in required",
            }),
        )))
    };
    assert_eq!(signature(0, "east")?, signature(1, "west")?);
    assert_ne!(signature(0, "east")?, signature(2, "other")?);
    Ok(())
}

#[test]
fn repeated_steps_compare_inputs_without_recording_them() {
    let mut steps = Steps::default();
    let a =
        br#"{"type":"item.completed","item":{"type":"command_execution","command":"a","id":"1"}}"#;
    let b = br#"{"type":"item.completed","item":{"type":"command_execution","command":"b"}}"#;
    assert!(!steps.repeated(a, 2));
    assert!(!steps.repeated(b, 2));
    assert!(!steps.repeated(a, 2));
    assert!(steps.repeated(
        br#"{"type":"item.completed","item":{"type":"command_execution","command":"a","id":"2"}}"#,
        2
    ));
    assert!(!steps.repeated(a, 0));
}

#[test]
fn returning_to_an_earlier_tree_stops_before_the_next_gate() {
    let mut trees = Trees::default();
    assert!(!trees.returned("base"));
    assert!(!trees.returned("a"));
    assert!(!trees.returned("a"));
    assert!(!trees.returned("b"));
    assert!(trees.returned("a"));
}

#[test]
fn publication_waits_for_restart() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let _scope = enter(dir.path(), &Watchdog::default(), None);
    stop(dir.path(), "hold review")?;
    assert!(
        crate::dit::Tracker::Registered("fixture")
            .invoke(None, "issue", &["comment", "1", "review"])
            .is_err()
    );
    assert!(check().is_err());
    restart(dir.path(), "owner")?;
    // An old worker may not resume after a fast stop/start.
    assert!(check().is_err());
    let _new = enter(dir.path(), &Watchdog::default(), None);
    check()?;
    Ok(())
}

#[test]
fn low_disk_latches_until_owner_restart() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open_for_write(&dir.path().join("factory.sqlite3"))?;
    let rules = Watchdog {
        min_free_disk_bytes: u64::MAX,
        min_free_memory_bytes: 0,
        ..Watchdog::default()
    };
    let _scope = enter(dir.path(), &rules, None);
    assert!(store.check_schedule().is_err());
    stop(dir.path(), "later reason")?;
    let _next = enter(dir.path(), &Watchdog::default(), None);
    assert_eq!(
        reason(dir.path()).as_deref(),
        Some("watchdog: low disk space")
    );
    assert!(check().is_err());
    Ok(())
}

#[test]
fn stale_start_time_spares_a_live_group() -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let dir = tempfile::tempdir()?;
    let _scope = enter(dir.path(), &Watchdog::default(), None);
    let mut child = std::process::Command::new("sleep")
        .arg("15")
        .process_group(0)
        .spawn()?;
    let result = (|| -> anyhow::Result<()> {
        let record =
            processes::record(child.id())?.ok_or_else(|| anyhow::anyhow!("no process identity"))?;
        fs::write(
            record.path(),
            format!("{} {} old start time", child.id(), child.id()),
        )?;
        stop(dir.path(), "drill")?;
        stop_workers(dir.path(), None)?;
        anyhow::ensure!(
            child.try_wait()?.is_none(),
            "stale identity killed a different group"
        );
        Ok(())
    })();
    let _ = child.kill();
    child.wait()?;
    result
}

#[test]
fn a_group_waiting_for_collection_does_not_fail_the_stop() -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let dir = tempfile::tempdir()?;
    let _scope = enter(dir.path(), &Watchdog::default(), None);
    let mut child = std::process::Command::new("sleep")
        .arg("15")
        .process_group(0)
        .spawn()?;
    let record = processes::record(child.id());
    // Its supervisor ended it first and collects it a moment later.
    child.kill()?;
    let collector = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        child.wait()
    });
    stop(dir.path(), "drill")?;
    let result = stop_workers(dir.path(), None);
    collector
        .join()
        .map_err(|_| anyhow::anyhow!("collector failed"))??;
    anyhow::ensure!(record?.is_some(), "no process identity");
    result
}

#[test]
fn resume_distinguishes_a_live_runner_from_an_unknown_identity() -> anyhow::Result<()> {
    let state = tempfile::tempdir()?;
    let id = RunId::new(1)?;
    let identity = processes::runner().ok_or_else(|| anyhow::anyhow!("missing runner identity"))?;
    for confirmed in [false, true] {
        let err =
            processes::check_stopped(state.path(), id, Some(&identity), confirmed).unwrap_err();
        assert!(err.to_string().contains("runner is still alive"));
    }
    let err = processes::check_stopped(state.path(), id, None, false).unwrap_err();
    assert!(err.to_string().contains("--confirmed-stopped"));
    processes::check_stopped(state.path(), id, None, true)?;
    Ok(())
}

#[test]
fn work_beside_a_run_leaves_no_marker_that_blocks_its_resume() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let _scope = enter(dir.path(), &Watchdog::default(), None);
    let _run = for_run(RunId::new(1)?);
    let marker = || -> anyhow::Result<bool> {
        let file = processes::reserve()?.ok_or_else(|| anyhow::anyhow!("no marker"))?;
        let name = file.path().file_name().unwrap_or_default();
        Ok(name.to_string_lossy().starts_with("group-run-1-"))
    };
    assert!(marker()?);
    {
        let _beside = install(beside_run());
        assert!(!marker()?);
        // The emergency stop still reaches this work.
        stop(dir.path(), "operator")?;
        assert!(check().is_err());
    }
    assert!(marker()?);
    Ok(())
}
