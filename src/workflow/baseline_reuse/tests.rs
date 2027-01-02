use super::*;
use anyhow::Result;
use serde_json::json;

fn native() -> Result<Gate> {
    Ok(serde_json::from_value(
        json!({"name":"tests","baseline":"observe",
        "operation":{"kind":"native","program":"true","args":[]}}),
    )?)
}

#[test]
fn every_binding_must_match() -> Result<()> {
    let mut gate = native()?;
    let base = Revision::try_from("a".repeat(40))?;
    let expected = Expected {
        base: &base,
        environment: "local",
        policy: "policy",
        image: Some("image"),
        limits: Some(GateLimits::default()),
        root: Path::new("."),
        slot: None,
    };
    let valid = || {
        let mut record = GateRecord::built_in("tests", &base, "local", 0, 0, None, String::new());
        record.exit_code = Some(0);
        record.bind_policy("policy");
        record.image_digest = Some("image".into());
        record.limits = Some(GateLimits::default());
        record
    };
    assert!(expected.accepts(&gate, &valid()));
    for change in [
        (|r: &mut GateRecord| r.name.push('x')) as fn(&mut GateRecord),
        |r| r.revision = Revision::try_from("b".repeat(40)).unwrap(),
        |r| r.environment.push('x'),
        |r| r.bind_policy("other"),
        |r| r.image_digest = Some("other".into()),
        |r| r.limits.as_mut().unwrap().cpus += 1,
        |r| r.outcome = GateOutcome::Unavailable,
        |r| r.outcome = GateOutcome::Skipped,
        |r| r.exit_code = None,
    ] {
        let mut record = valid();
        change(&mut record);
        assert!(!expected.accepts(&gate, &record));
    }
    let extra = valid().with_environment_variables(vec!["LANG".into()]);
    assert!(!expected.accepts(&gate, &extra));
    gate.operation = Operation::Orcargo {
        command: crate::gates::OrcargoCommand::Check,
        config: "config".into(),
        target: "local".into(),
        required: vec![],
    };
    assert!(!expected.accepts(&gate, &valid()));
    Ok(())
}

#[test]
fn only_an_observed_nonzero_exit_is_a_reusable_failure() -> Result<()> {
    let mut gate = native()?;
    let base = Revision::try_from("a".repeat(40))?;
    let expected = Expected {
        base: &base,
        environment: "local",
        policy: "policy",
        image: None,
        limits: None,
        root: Path::new("."),
        slot: None,
    };
    let mut record = GateRecord::built_in("tests", &base, "local", 0, 0, None, String::new());
    record.bind_policy("policy");
    record.exit_code = Some(1);
    record.outcome = GateOutcome::Failed;
    for reason in [
        GateFailure::Cancelled,
        GateFailure::TimedOut,
        GateFailure::Execution,
        GateFailure::MemoryLimit,
        GateFailure::ExitNonzero,
    ] {
        record.diagnostics.as_mut().unwrap().failure_reason = Some(reason);
        assert_eq!(
            expected.accepts(&gate, &record),
            reason == GateFailure::ExitNonzero
        );
    }
    let extra = record.with_environment_variables(vec!["LANG".into()]);
    assert!(!expected.accepts(&gate, &extra));
    let record = extra.with_environment_variables(vec![]);
    gate.baseline = Some(Baseline::MustPass);
    assert!(!expected.accepts(&gate, &record));
    Ok(())
}

#[test]
fn missing_files_or_a_changed_slot_require_a_new_gate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = Path::new("gate.json");
    let base = Revision::try_from("a".repeat(40))?;
    let mut record = GateRecord::built_in("tests", &base, "local", 0, 0, None, "marker".into());
    record.persist(&dir.path().join(path))?;
    let saved = fingerprint("slot", &record)?;
    assert!(read(dir.path(), path, "slot", &saved).is_some());
    assert!(read(dir.path(), path, "other", &saved).is_none());
    let log = record.diagnostics.unwrap().output_artifact.unwrap();
    std::fs::remove_file(dir.path().join(log))?;
    assert!(read(dir.path(), path, "slot", &saved).is_none());
    std::fs::remove_file(dir.path().join(path))?;
    assert!(read(dir.path(), path, "slot", &saved).is_none());
    Ok(())
}
