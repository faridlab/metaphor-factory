use super::*;

const V1: &str = r#"{"purpose":"metaphor-factory approval","version":1,"operation":"approve-run","run":1,"attempt":7,"issue":"issue","revision":"REVISION","policy":"policy","accepted_findings":[],"skipped_gates":[],"operator":"owner","method":"touch-id","key":"KEY","signed_at":123}"#;
const V2: &str = r#"{"purpose":"metaphor-factory approval","version":2,"operation":"approve-run","run":1,"attempt":7,"issue":"issue","revision":"REVISION","policy":"policy","accepted_findings":[],"skipped_gates":[],"providers":{"attempts":[{"attempt":1,"role":"review","provider":null,"adapter":null,"model":null},{"attempt":3,"role":"implement","provider":"writer","adapter":"local","model":"small"},{"attempt":5,"role":"implement","provider":"writer","adapter":"local","model":"large"},{"attempt":7,"role":"review","provider":"reader","adapter":"remote","model":"standard"}],"switches":[{"role":"review","from":"first","to":"reader","reason":"signed_out"},{"role":"implement","from":"second","to":"writer","reason":"unavailable"}]},"operator":"owner","method":"touch-id","key":"KEY","signed_at":TIME}"#;

fn approved(root: &Path) -> Result<Case> {
    let case = Case::new(root)?;
    case.store.connection.execute_batch(
        "INSERT INTO attempts(id,run_id,status,role) VALUES
            (2,1,'failed','implement'),(3,1,'completed','implement'),
            (5,1,'completed','implement'),(6,1,'completed','plan'),(7,1,'completed','review');
         UPDATE reviews SET attempt_id=7;
         INSERT INTO attempt_models(attempt_id,provider,tool_version,requested_model,effort,prompt_version)
            VALUES(3,'writer','1','small','low','1'),(5,'writer','1','large','low','1'),
                  (7,'reader','1','standard','low','1');
         INSERT INTO attempt_profiles VALUES(3,'local','write'),(5,'local','write'),(7,'remote','read');
         INSERT INTO provider_switches(id,run_id,role,from_provider,to_provider,reason,started_attempt)
            VALUES(2,1,'implement','second','writer','unavailable',3),
                  (1,1,'review','first','reader','signed_out',7);",
    )?;
    case.approve(&case.signer)?;
    Ok(case)
}

fn snapshot(case: &Case, template: &str) -> Result<String> {
    Ok(template
        .replace("REVISION", case.revision.as_str())
        .replace("KEY", &digest(&public_key(&case.signer.public())?)))
}

fn audit(case: &Case) -> Result<Value> {
    let report = case
        .store
        .audit_with_presence(case.run, Some(&case.settings))?;
    Ok(serde_json::to_value(&report.approvals[0])?)
}

#[test]
fn approval_binds_completed_contributors_and_ordered_switches() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = approved(dir.path())?;
    let db = &case.store.connection;
    let stored: String = db.query_row("SELECT statement FROM approval_proofs", [], |r| r.get(0))?;
    let row = audit(&case)?;
    assert_eq!(
        stored,
        snapshot(&case, V2)?.replace("TIME", &row["signed_at"].to_string())
    );
    assert_eq!(row["covers_providers"], true);
    assert_eq!(row["verified"], true);
    for sql in [
        "UPDATE attempt_models SET provider='other' WHERE attempt_id=3",
        "UPDATE attempt_profiles SET adapter='other' WHERE attempt_id=7",
        "UPDATE attempt_models SET requested_model='other' WHERE attempt_id=5",
        "UPDATE provider_switches SET reason='rate_limited' WHERE id=1",
        "DELETE FROM provider_switches WHERE id=2",
        "UPDATE attempts SET status='failed' WHERE id=1",
        "DELETE FROM attempt_profiles WHERE attempt_id=5;
         DELETE FROM attempt_models WHERE attempt_id=5;
         DELETE FROM attempts WHERE id=5",
        "INSERT INTO attempts(id,run_id,status,role) VALUES(4,1,'completed','review')",
    ] {
        db.execute_batch("SAVEPOINT change")?;
        db.execute_batch(sql)?;
        let error = case.check().unwrap_err().to_string();
        assert!(
            error.contains("approval providers changed"),
            "{sql}: {error}"
        );
        db.execute_batch("ROLLBACK TO change; RELEASE change")?;
    }
    db.execute_batch("INSERT INTO attempts(run_id,status,role) VALUES(1,'completed','plan')")?;
    assert!(
        case.check()
            .unwrap_err()
            .to_string()
            .contains("missing current review")
    );
    db.execute_batch("INSERT INTO attempts(run_id,status,role) VALUES(1,'completed','implement')")?;
    assert_eq!(audit(&case)?["verified"], true);
    Ok(())
}

#[test]
fn only_an_original_signature_accepts_the_legacy_format() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = approved(dir.path())?;
    let db = &case.store.connection;
    let old = snapshot(&case, V1)?;
    db.execute("UPDATE approval_proofs SET statement=?1", [&old])?;
    assert!(
        case.check()
            .unwrap_err()
            .to_string()
            .contains("invalid approval signature")
    );

    let signed = case.signer.sign(old.as_bytes(), "Approve run")?;
    let signature = decode::<64>(&signed.signature)?;
    db.execute(
        "UPDATE approval_proofs SET signature=?1",
        [signature.as_slice()],
    )?;
    case.check()?;
    db.execute_batch("UPDATE attempt_models SET provider='other'; DELETE FROM provider_switches")?;
    case.check()?;
    let row = audit(&case)?;
    assert_eq!(row["verified"], true);
    assert_eq!(row["covers_providers"], false);

    db.execute(
        "UPDATE approval_proofs SET statement=?1",
        [old.replace(r#""version":1"#, r#""version":3"#)],
    )?;
    assert!(
        case.check()
            .unwrap_err()
            .to_string()
            .contains("unsupported approval statement version")
    );
    Ok(())
}
