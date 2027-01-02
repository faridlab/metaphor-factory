mod requirement;
pub(crate) use super::requirement::tests::{NoPrompt, blocked, refused};
mod run_providers;

use super::*;
use crate::{approval::Request, handoff::Revision, run::RunId};
use p256::ecdsa::{SigningKey, signature::Signer as _};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    time::Duration,
};

pub(super) const PUBLIC: &str = "043aec24a865d71e39a71858a4afaa8f216bff43ae1b24324c82e23b2a4e096b1b668399146c28c5666009f47a1767820b4c7afb09bbcd5bc0dfc9feb755820e22";
const RAW: &str = "0dda055974c562cffe9319a8ec45e20e9a9e2b2e5611e71ad199944d8371b87ed6f32cefc763dcf49baa3612ce4dda66d75bd68c04ba0058e6cd153219d83894";

#[test]
fn hand_written_entry_may_omit_only_the_note() -> Result<()> {
    let mut data =
        json!({"format":1,"keys":[{"public_key":PUBLIC,"method":"touch-id","added":"2027-01-01"}]});
    let list: Enrolment = serde_json::from_value(data.clone())?;
    assert_eq!(list.keys[0].note, "");
    data["keys"][0]["extra"] = json!(true);
    assert!(serde_json::from_value::<Enrolment>(data).is_err());
    Ok(())
}

#[test]
fn secure_enclave_vector() -> Result<()> {
    let public = public_key(PUBLIC)?;
    let signature = decode::<64>(RAW)?;
    verify(&public, b"probe message", &signature)?;
    assert!(verify(&public, b"changed", &signature).is_err());
    Ok(())
}

struct Software(SigningKey);

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for byte in bytes {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

impl Software {
    fn public(&self) -> String {
        hex(self.0.verifying_key().to_sec1_point(false).as_bytes())
    }
}

impl Signer for Software {
    fn sign(&self, message: &[u8], _: &str) -> Result<Signed> {
        let signature: Signature = self.0.sign(message);
        Ok(Signed {
            format: 1,
            public_key: self.public(),
            signature: hex(&signature.to_bytes()),
        })
    }
}

fn settings(root: &Path) -> Result<Settings> {
    let path = root.join("factory.json");
    fs::write(&path, "{}")?;
    let mut settings: Settings =
        serde_json::from_value(json!({"presence":"touch-id","key_file":"blob",
        "enrolment":"keys","helper":root.join("helper")}))?;
    settings.bind(&path, &root.join("state"))?;
    Ok(settings)
}

fn keys(settings: &Settings, values: &[&str]) -> Result<()> {
    let entries: Vec<_> = values
        .iter()
        .map(|key| json!({"public_key":key,"method":"touch-id","added":"2027-01-01","note":""}))
        .collect();
    fs::write(
        &settings.enrolment,
        serde_json::to_vec(&json!({"format":1,"keys":entries}))?,
    )?;
    Ok(())
}

struct Case {
    store: Store,
    revision: Revision,
    settings: Settings,
    signer: Software,
    run: RunId,
}

impl Case {
    fn new(root: &Path) -> Result<Self> {
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "initial",
                "--allow-empty",
            ],
        ] {
            ensure!(
                std::process::Command::new("git")
                    .current_dir(&repo)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_SYSTEM", "/dev/null")
                    .args(args)
                    .status()?
                    .success(),
                "git setup"
            );
        }
        let head = crate::git::text(&repo, &["rev-parse", "HEAD"])?;
        let store = Store::open_for_write(&root.join("state/factory.sqlite3"))?;
        let db = &store.connection;
        db.execute_batch("INSERT INTO runs(id,tracker,issue,status) VALUES (1,'fixture',1,'awaiting_approval');
            INSERT INTO attempts(id,run_id,status,role) VALUES (1,1,'completed','review');
            INSERT INTO run_coordination(run_id,issue_id) VALUES(1,'issue');
            INSERT INTO review_findings(attempt_id,id,severity,category,anchored,summary,failure_scenario,suggested_fix)
                VALUES(1,'note','minor','test',1,'summary','failure','fix');")?;
        db.execute(
            "INSERT INTO reviews(run_id,attempt_id,revision,policy,worktree,environment,findings)
          VALUES(1,1,?1,'policy',?2,'test',0)",
            (head.trim(), repo.to_str().unwrap()),
        )?;
        db.execute("INSERT INTO finding_decisions(attempt_id,finding_id,revision,policy,disposition,operator,reason)
            VALUES (1,'note',?1,'policy','accepted','owner','test')",[head.trim()])?;
        let settings = settings(root)?;
        let signer = Software(SigningKey::from_slice(&[7; 32]).unwrap());
        keys(&settings, &[&signer.public()])?;
        Ok(Self {
            store,
            settings,
            signer,
            revision: head.trim().to_owned().try_into()?,
            run: RunId::new(1)?,
        })
    }

    fn approve(&self, signer: &dyn Signer) -> Result<()> {
        self.receipt(signer).map(drop)
    }

    fn receipt(&self, signer: &dyn Signer) -> Result<crate::approval::Approval> {
        let request = Request {
            run: self.run,
            tested: self.revision.clone(),
            operator: "owner",
            shared: None,
            reading: None,
        };
        let (receipt, _) =
            self.store
                .record_approval(&request, Some((&self.settings, signer)), true)?;
        Ok(receipt)
    }

    fn check(&self) -> Result<()> {
        self.store
            .check_presence(self.run, self.revision.as_str(), Some(&self.settings))
    }

    fn empty(&self) -> Result<()> {
        for table in ["approvals", "approval_proofs"] {
            assert_eq!(
                self.store.connection.query_row(
                    &format!("SELECT count(*) FROM {table}"),
                    [],
                    |r| r.get::<_, u32>(0)
                )?,
                0
            );
        }
        Ok(())
    }
}

#[test]
fn replacing_a_damaged_approval_clears_the_audit_stop() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    let audit = || {
        case.store
            .audit_with_presence(case.run, Some(&case.settings))
    };
    case.approve(&case.signer)?;
    assert!(audit()?.stop.is_none());
    let db = &case.store.connection;
    db.execute("UPDATE approval_proofs SET signature=zeroblob(64)", [])?;
    assert_eq!(audit()?.stop.unwrap().code, "approval_invalid");
    assert!(case.store.audit(case.run)?.stop.is_none());
    case.approve(&case.signer)?;
    assert!(audit()?.stop.is_none());
    db.execute_batch(
        "DELETE FROM approval_proofs;
        INSERT INTO attempts(run_id,status,role) VALUES(1,'completed','implement')",
    )?;
    assert!(audit()?.stop.is_none());
    Ok(())
}

#[test]
fn each_change_invalidates_the_current_approval() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    case.approve(&case.signer)?;
    case.check()?;
    let audit = serde_json::to_value(
        case.store
            .audit_with_presence(case.run, Some(&case.settings))?,
    )?;
    let row = &audit["approvals"][0];
    assert_eq!(row["method"], "touch-id");
    assert_eq!(row["verified"], true);
    assert_eq!(
        row["key"],
        crate::prompts::digest(&public_key(&case.signer.public())?)
    );
    let db = &case.store.connection;
    for (sql, expected) in [
        ("UPDATE approvals SET revision='other'", "revision"),
        ("UPDATE approvals SET policy='other'", "policy"),
        ("UPDATE reviews SET policy='other'", "policy"),
        ("UPDATE approvals SET operator='different'", "operator"),
        (
            "UPDATE approval_proofs SET statement=replace(statement,'approve-run','different')",
            "operation",
        ),
        (
            "UPDATE finding_decisions SET disposition='rejected'",
            "accepted findings",
        ),
        ("UPDATE run_coordination SET issue_id='different'", "issue"),
        (
            "INSERT INTO gate_decisions(run_id,artifact,revision,gate,outcome,receipt_sha256)
          SELECT 1,'artifact',revision,'check','skipped','digest' FROM approvals",
            "skipped gates",
        ),
        (
            "UPDATE approval_proofs SET signature=zeroblob(64)",
            "signature",
        ),
        (
            "UPDATE approval_proofs SET method='terminal',key=NULL,signature=NULL,enrolment=NULL",
            "terminal",
        ),
        ("DELETE FROM approval_proofs", "unsigned"),
    ] {
        db.execute_batch("SAVEPOINT change")?;
        db.execute_batch(sql)?;
        let error = case.check().unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        db.execute_batch("ROLLBACK TO change; RELEASE change")?;
    }
    db.execute_batch("INSERT INTO runs(id,tracker,issue,status) VALUES(2,'fixture',2,'approved');
        INSERT INTO attempts(id,run_id,status,role) VALUES(2,2,'completed','review');
        INSERT INTO reviews SELECT 2,2,revision,environment,policy,worktree,findings,blocking_findings FROM reviews WHERE run_id=1;
        INSERT INTO approvals SELECT 2,2,revision,policy,operator,recorded_at FROM approvals WHERE run_id=1;
        INSERT INTO approval_proofs SELECT 2,2,method,statement,signature,key,enrolment FROM approval_proofs WHERE run_id=1;")?;
    assert!(
        case.store
            .check_presence(RunId::new(2)?, case.revision.as_str(), Some(&case.settings))
            .unwrap_err()
            .to_string()
            .contains("run")
    );
    assert!(
        case.store
            .check_presence(case.run, case.revision.as_str(), None)
            .unwrap_err()
            .to_string()
            .contains("configure")
    );
    let mut terminal = case.settings.clone();
    terminal.presence = Method::Terminal;
    case.store
        .check_presence(case.run, case.revision.as_str(), Some(&terminal))?;
    keys(&case.settings, &[&case.signer.public(), PUBLIC])?;
    case.check()?;
    for entries in [&[][..], &[PUBLIC]] {
        keys(&case.settings, entries)?;
        assert!(case.check().unwrap_err().to_string().contains("enrolled"));
    }
    Ok(())
}

#[test]
fn publication_rechecks_the_stored_proof_before_completion() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    let receipt = case.receipt(&case.signer)?;
    let output = serde_json::to_value(&receipt)?;
    let key = digest(&public_key(&case.signer.public())?);
    assert_eq!(output["method"], "touch-id");
    assert_eq!(output["key"], key);
    assert_eq!(output["enrolment"], "account");
    let mut comment = String::new();
    receipt.proof.as_ref().unwrap().comment(&mut comment);
    assert!(comment.contains("touch-id") && comment.contains(&key));
    let check = Check {
        store: &case.store,
        run: case.run,
        settings: Some(&case.settings),
    };
    let revision = case.revision.as_str();
    check.publication(revision, Some(&receipt), "issue")?;
    assert!(check.publication(revision, None, "other").is_err());
    case.store
        .connection
        .execute("UPDATE approval_proofs SET signature=zeroblob(64)", [])?;
    assert!(
        check
            .publication(revision, Some(&receipt), "issue")
            .is_err()
    );
    assert!(check.publication(revision, None, "issue").is_err());
    let audit = serde_json::to_value(
        case.store
            .audit_with_presence(case.run, Some(&case.settings))?,
    )?;
    assert_eq!(audit["approvals"][0]["verified"], false);
    Ok(())
}

#[test]
fn status_counts_retired_keys_and_reports_hardware() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    case.approve(&case.signer)?;
    keys(&case.settings, &[PUBLIC])?;
    script(
        &dir.path().join("helper"),
        r#"test "$1" = status || exit 2
echo '{"format":1,"secure_enclave":true,"biometry":true}'"#,
    )?;
    let report = status(
        Some(&case.settings),
        &dir.path().join("state/factory.sqlite3"),
    )?;
    assert_eq!(report["requirement"], "touch-id");
    assert_eq!(report["secure_enclave"], true);
    assert_eq!(report["biometry"], true);
    assert_eq!(report["keys"][0]["approvals"], 0);
    assert_eq!(report["keys"][1]["approvals"], 1);
    assert_eq!(report["keys"][1]["enrolled"], false);
    Ok(())
}

#[test]
fn facts_are_read_again_after_the_prompt_without_holding_a_writer() -> Result<()> {
    struct Change<'a>(&'a Software, rusqlite::Connection);
    impl Signer for Change<'_> {
        fn sign(&self, message: &[u8], reason: &str) -> Result<Signed> {
            self.1
                .execute("UPDATE finding_decisions SET disposition='rejected'", [])?;
            self.0.sign(message, reason)
        }
    }
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    let change = Change(
        &case.signer,
        rusqlite::Connection::open(dir.path().join("state/factory.sqlite3"))?,
    );
    assert!(
        case.approve(&change)
            .unwrap_err()
            .to_string()
            .contains("changed")
    );
    case.empty()
}

pub(super) fn script(path: &Path, body: &str) -> Result<()> {
    fs::write(path, format!("#!/bin/sh\n/bin/cat >/dev/null\n{body}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn bad_helpers_never_record_approval() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    let path = dir.path().join("helper");
    let mut helper = Helper::new(&case.settings)?;
    let response = json!({"format":1,"public_key":PUBLIC,"signature":RAW});
    script(&path, &format!("echo '{response}'"))?;
    assert!(
        case.approve(&helper)
            .unwrap_err()
            .to_string()
            .contains("enrolled")
    );
    keys(&case.settings, &[PUBLIC])?;
    assert!(
        case.approve(&helper)
            .unwrap_err()
            .to_string()
            .contains("signature")
    );
    case.empty()?;
    for (body, message) in [
        ("exit 1", "not confirmed"),
        ("exit 2", "could not run"),
        ("echo broken", "invalid"),
        ("/usr/bin/yes x", "limit"),
        ("sleep 5", "timeout"),
    ] {
        script(&path, body)?;
        helper.timeout = Duration::from_millis(500);
        let error = case.approve(&helper).unwrap_err();
        assert_eq!(
            matches!(
                error.downcast_ref::<crate::approval::ApprovalError>(),
                Some(crate::approval::ApprovalError::Presence(error)) if error.is::<super::Refused>()
            ),
            body == "exit 1"
        );
        assert!(error.to_string().contains(message), "{error}");
        case.empty()?;
        let audit = case.store.audit(case.run)?;
        assert_eq!(audit.run.status.as_str(), "awaiting_approval");
        assert!(audit.stop.is_none());
        assert_eq!(
            case.store
                .connection
                .query_row("SELECT count(*) FROM run_stops", [], |r| r.get::<_, u32>(0))?,
            0
        );
    }
    Ok(())
}

#[test]
fn paths_protection_and_create_new() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let config = settings(root)?;
    for invalid in [
        json!({"presence":"other","enrolment":"keys"}),
        json!({"presence":"touch-id","enrolment":"keys"}),
        json!({"presence":"terminal","enrolment":"keys","helper":"relative"}),
        json!({"presence":"terminal","enrolment":"keys","other":false}),
    ] {
        if let Ok(mut parsed) = serde_json::from_value::<Settings>(invalid) {
            assert!(
                parsed
                    .bind(&root.join("factory.json"), &root.join("state"))
                    .is_err()
            );
        }
    }
    fs::create_dir(root.join("repo"))?;
    fs::create_dir(root.join("repo/.git"))?;
    fs::create_dir(root.join("state"))?;
    for field in ["key_file", "enrolment"] {
        for path in ["state/file", "repo/file"] {
            let mut value = json!({"presence":"touch-id","key_file":"blob","enrolment":"keys"});
            value[field] = json!(path);
            let mut invalid: Settings = serde_json::from_value(value)?;
            assert!(
                invalid
                    .bind(&root.join("factory.json"), &root.join("state"))
                    .is_err()
            );
        }
    }
    let path = root.join("helper");
    script(
        &path,
        &format!(
            "echo '{{\"format\":1,\"public_key\":\"{PUBLIC}\",\"protection\":\"biometry-current-set\"}}'"
        ),
    )?;
    assert_eq!(config.create_entry()?["created"], true);
    let original = fs::read(&config.enrolment)?;
    assert_eq!(config.create_entry()?["created"], false);
    assert_eq!(fs::read(&config.enrolment)?, original);
    fs::write(root.join("blob"), "existing")?;
    assert!(config.create_entry().is_err());
    assert_eq!(fs::read(root.join("blob"))?, b"existing");
    assert_eq!(protection(&config.enrolment), "account");
    let uid = fs::metadata(root)?.uid();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    assert!(protected([config.enrolment.as_path(), root], uid));
    fs::set_permissions(root, fs::Permissions::from_mode(0o770))?;
    assert!(!protected([config.enrolment.as_path(), root], uid));
    Ok(())
}

fn real(root: &Path) -> Result<Helper> {
    let mut config = settings(root)?;
    config.helper = Some(
        std::env::var_os("FACTORY_REAL_PRESENCE_HELPER")
            .context("set FACTORY_REAL_PRESENCE_HELPER")?
            .into(),
    );
    Helper::new(&config)
}

#[test]
#[ignore = "requires the macOS helper and Touch ID hardware"]
fn host_without_prompt() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let helper = real(dir.path())?;
    let status = helper.status()?;
    assert!(status.secure_enclave && status.biometry);
    let entry = helper.enrol()?;
    public_key(&entry.public_key)?;
    let blob = dir.path().join("blob");
    assert_eq!(fs::metadata(&blob)?.mode() & 0o777, 0o600);
    let original = fs::read(&blob)?;
    assert!(helper.enrol().is_err());
    assert_eq!(fs::read(&blob)?, original);
    fs::write(blob, "damaged")?;
    assert!(
        helper
            .sign(b"probe message", "Damaged key test")
            .err()
            .unwrap()
            .to_string()
            .contains("exit 2")
    );
    Ok(())
}

#[test]
#[ignore = "owner only, shows one Touch ID prompt"]
fn host_one_touch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let helper = real(dir.path())?;
    let entry = helper.enrol()?;
    let signed = helper.sign(b"probe message", "Confirm one Factory signature test")?;
    assert_eq!(signed.public_key, entry.public_key);
    verify(
        &public_key(&entry.public_key)?,
        b"probe message",
        &decode::<64>(&signed.signature)?,
    )
}

#[test]
fn removed_signing_key_blocks_moved_target_and_saved_receipt() -> Result<()> {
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
    let integrate = || {
        case.store.integrate_with_options(
            case.run,
            &policy,
            &artifacts,
            Options::default(),
            Some(&case.settings),
        )
    };
    let revoked = || -> Result<()> {
        keys(&case.settings, &[])?;
        let error = integrate().err().unwrap().to_string();
        assert!(error.contains("no longer enrolled"), "{error}");
        Ok(())
    };
    revoked()?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM integration_rechecks", [], |r| r
            .get::<_, u32>(0))?,
        0
    );
    // Resume a recorded comparison without needing a provider or a live tracker.
    keys(&case.settings, &[&case.signer.public()])?;
    crate::git::output(&dir.path().join("repo"), &["branch", "destination", "HEAD"])?;
    db.execute(
        "INSERT INTO integration_rechecks(run_id,attempt_id,approved_revision,
        approved_base,target_revision,final_revision,outcome,detail)
        VALUES(1,1,?1,?1,?1,?1,'already_merged','{}')",
        [case.revision.as_str()],
    )?;
    let receipt = integrate()?;
    assert_eq!(receipt.revision.as_str(), case.revision.as_str());
    assert!(artifacts.join("integration.json").is_file());
    revoked()
}

#[test]
fn change_set_proof_checks_active_key_and_exact_statement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let case = Case::new(root.path())?;
    let statement = |method: &str, key: Option<&str>, time: i64| {
        Ok(serde_json::to_string(
            &json!({"operation":"approve-change-set","method":method,"key":key,"signed_at":time,"digest":"current"}),
        )?)
    };
    let mut proof = Proof::prepare_statement(Some(&case.settings), |details| {
        statement(&details.method, details.key.as_deref(), 123)
    })?;
    let foreign = Software(SigningKey::from_slice(&[9; 32]).unwrap());
    assert!(proof.sign("approve", &foreign).is_err());
    proof.sign("approve", &case.signer)?;
    Proof::check_digest(Some(&proof), Some(&case.settings), statement)?;
    assert!(
        Proof::check_digest(Some(&proof), Some(&case.settings), |_, _, _| Ok(
            "changed".into()
        ))
        .is_err()
    );
    keys(&case.settings, &[&foreign.public()])?;
    assert!(Proof::check_digest(Some(&proof), Some(&case.settings), statement).is_err());
    Ok(())
}

pub(crate) fn software(root: &Path, seed: u8) -> Result<Settings> {
    let signer = Software(SigningKey::from_slice(&[seed; 32]).unwrap());
    let mut config: Settings = serde_json::from_value(json!({"presence":"touch-id",
        "enrolment":root.join("keys"),"key_file":root.join("blob"),"helper":root.join("helper")}))?;
    keys(&config, &[&signer.public()])?;
    config.test_signer = Some(std::sync::Arc::new(signer));
    Ok(config)
}

pub(crate) struct DuringPrompt {
    pub signer: std::sync::Arc<dyn Signer + Send + Sync>,
    pub edit: Box<dyn Fn() -> Result<()> + Send + Sync>,
}

impl Signer for DuringPrompt {
    fn sign(&self, message: &[u8], reason: &str) -> Result<Signed> {
        ensure!(
            !reason.is_empty() && !reason.contains(['\n', '\r']),
            "expected a single line"
        );
        (self.edit)()?;
        self.signer.sign(message, reason)
    }
}

pub(crate) const RELEASE: &str = r#"{"purpose":"metaphor-factory approval","version":1,"operation":"approve-release","repository":"demo","release_version":"1.1.0","tag":"v1.1.0","commit":"abc","digest":"record","artifacts":[{"name":"z","sha256":"first"},{"name":"a","sha256":"second"}],"operator":"owner","method":"terminal","key":null,"signed_at":123}"#;
pub(crate) const DEPLOY: &str = r#"{"purpose":"metaphor-factory approval","version":1,"operation":"approve-deployment","target":"sample","kind":"production","environment":"demo","configuration":"host","release":"package","release_version":"1.1.0","previous":"1.0.0","digest":"record","database":null,"observed":null,"reason":null,"operator":"owner","method":"terminal","key":null,"signed_at":123}"#;
pub(crate) const BACK: &str = r#"{"purpose":"metaphor-factory approval","version":1,"operation":"approve-way-back","target":"sample","kind":"production","environment":"demo","configuration":"host","release":"package","release_version":"1.1.0","previous":"1.0.0","digest":"record","database":"restore","observed":null,"reason":null,"operator":"owner","method":"terminal","key":null,"signed_at":123}"#;
pub(crate) const SETTLE: &str = r#"{"purpose":"metaphor-factory approval","version":1,"operation":"settle-deployment","target":"sample","kind":"production","environment":"demo","configuration":"host","release":"package","release_version":"1.1.0","previous":"1.0.0","digest":"record","database":null,"observed":"1.0.0","reason":"Checked","operator":"owner","method":"terminal","key":null,"signed_at":123}"#;

pub(crate) fn check_operations(
    snapshot: &str,
    build: impl Fn(&str, Option<&str>, i64) -> Result<String>,
) -> Result<()> {
    assert_eq!(build("terminal", None, 123)?, snapshot);
    let dir = tempfile::tempdir()?;
    let case = Case::new(dir.path())?;
    case.approve(&case.signer)?;
    let run = Proof::read(&case.store.connection, case.run, 1)?.unwrap();
    let settings = Some(&case.settings);
    let check = |proof: Option<&Proof>| Proof::check_digest(proof, settings, &build);
    assert!(
        check(None)
            .unwrap_err()
            .to_string()
            .contains("unsigned approval")
    );
    assert!(check(Some(&run)).is_err());
    let terminal = Proof::prepare_statement(None, |details| build(&details.method, None, 123))?;
    assert!(check(Some(&terminal)).is_err());
    let signed = |text: &str| -> Result<Proof> {
        let mut proof = Proof::prepare_statement(settings, |details| {
            Ok(text.replace("terminal", &details.method).replace(
                "null,\"signed_at\"",
                &format!("\"{}\",\"signed_at\"", details.key.as_deref().unwrap()),
            ))
        })?;
        proof.sign("confirm", &case.signer)?;
        Ok(proof)
    };
    for other in [RELEASE, DEPLOY, BACK, SETTLE] {
        assert_eq!(check(Some(&signed(other)?)).is_ok(), other == snapshot);
    }
    for field in [
        "demo", "sample", "host", "1.1.0", "1.0.0", "owner", "package", "record", "abc", "first",
        "Checked", "restore",
    ] {
        if snapshot.contains(field) {
            assert!(
                check(Some(&signed(&snapshot.replace(field, "other"))?)).is_err(),
                "{field}"
            );
        }
    }
    let mut damaged = json!(signed(snapshot)?);
    damaged["signature"][0] = json!(damaged["signature"][0].as_u64().unwrap() ^ 1);
    assert!(check(Some(&serde_json::from_value(damaged)?)).is_err());
    let original = signed(snapshot)?;
    keys(&case.settings, &[])?;
    assert!(check(Some(&original)).is_err());
    Ok(())
}
