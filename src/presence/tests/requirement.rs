use super::*;

#[test]
fn blocked_status_keeps_counts_without_claiming_enrolment() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    case.approve(&case.signer)?;
    let denied = blocked(dir.path())?;
    let report = status(Some(&denied), &case.store.path)?;
    assert_eq!(report["administrator_requirement"]["satisfied"], false);
    assert_eq!(report["secure_enclave"], Value::Null);
    assert_eq!(report["biometry"], Value::Null);
    assert_eq!(report["keys"][0]["approvals"], 1);
    assert_eq!(report["keys"][0].get("enrolled"), Some(&Value::Null));
    Ok(())
}

#[test]
fn run_and_tracker_refuse_before_the_terminal_or_signer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut case = Case::new(dir.path())?;
    case.settings = blocked(dir.path())?;
    let settings = Some(&case.settings);
    refused(case.store.approve_with_reading(
        case.run,
        case.revision.clone(),
        "owner",
        None,
        settings,
    ));
    refused(case.store.approve_for_tracker_with_reading(
        case.run,
        case.revision.clone(),
        "owner",
        None,
        None,
        settings,
    ));
    refused(case.approve(&NoPrompt));
    case.empty()
}

#[test]
fn policy_applies_to_stored_proofs_and_unsigned_approvals() -> Result<()> {
    use crate::{integration::Options, workflow::Policy};
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    let policy = Policy::decode(&serde_json::to_vec(&json!({
        "version":1,"attempts":1,"timeout_seconds":5,"write_paths":["answer"],
        "gates":[{"name":"check","operation":{"kind":"native","program":"true","args":[]}}],
        "integration":{"mode":"local_branch","target":"destination","branch_prefix":"factory/task-","target_moved":{}}
    }))?)?;
    let (_, digest) = policy.integration().unwrap();
    let db = &case.store.connection;
    db.execute("UPDATE reviews SET policy=?1", [digest])?;
    db.execute("UPDATE finding_decisions SET policy=?1", [digest])?;
    case.approve(&case.signer)?;
    let publication = case.store.prepare_publication(case.run)?;
    case.store.record_publication(case.run, &publication.key)?;
    let artifacts = dir.path().join("artifacts");
    fs::create_dir(&artifacts)?;
    let blocked = blocked(dir.path())?;
    let settings = Some(&blocked);
    for sql in ["SELECT 1", "DELETE FROM approval_proofs"] {
        db.execute_batch(sql)?;
        let check = Check {
            store: &case.store,
            run: case.run,
            settings,
        };
        refused(
            case.store
                .check_presence(case.run, case.revision.as_str(), settings),
        );
        refused(check.publication(case.revision.as_str(), None, "issue"));
        refused(case.store.integrate_with_options(
            case.run,
            &policy,
            &artifacts,
            Options::default(),
            settings,
        ));
        let audit = case.store.audit_with_presence(case.run, settings)?;
        assert!(audit.stop.unwrap().reason.contains("version 99"));
        assert!(!artifacts.join("integration.json").exists());
    }
    Ok(())
}

#[test]
fn change_set_refuses_before_confirmation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    let blocked = blocked(dir.path())?;
    let sets = crate::change_set::ChangeSets {
        store: &case.store,
        workflows: &[],
        settings: Some(&blocked),
        limits: &crate::workflow::ResourceLimits::default(),
    };
    refused(sets.approve("sample", "digest", "owner"));
    refused(Proof::confirm_digest(
        sets.settings,
        123,
        "Approve change set",
        "digest",
        "record",
        |method, key, time| {
            Ok(json!({"operation":"approve-change-set","method":method,"key":key,"signed_at":time}).to_string())
        },
    ));
    assert_eq!(
        case.store
            .connection
            .query_row("SELECT count(*) FROM change_set_approvals", [], |r| r
                .get::<_, u32>(0))?,
        0
    );
    Ok(())
}
