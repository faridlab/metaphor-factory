mod targets;
use super::*;
use crate::presence::{Signed, Signer};
use p256::ecdsa::{Signature, SigningKey, signature::Signer as _};
use std::fmt::Write as _;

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
    fn sign(&self, message: &[u8], reason: &str) -> Result<Signed> {
        for field in ["sample", "incident ", "1.1.0", "1.1.1"] {
            assert!(reason.contains(field));
        }
        let signature: Signature = self.0.sign(message);
        Ok(Signed {
            format: 1,
            public_key: self.public(),
            signature: hex(&signature.to_bytes()),
        })
    }
}
fn plan() -> Plan {
    Plan {
        target: "sample".into(),
        incident: 3,
        run: 9,
        base: "a".repeat(40),
        revision: "b".repeat(40),
        release: "c".repeat(64),
        from: "1.1.0".into(),
        to: "1.1.1".into(),
        configuration: "d".repeat(64),
    }
}

fn receipt_for(plan: &Plan, at: i64) -> Value {
    json!({"target":plan.target,"configuration":plan.configuration,
        "previous":plan.from,"release":{"digest":plan.release,"version":plan.to},
        "at_ms":at*1000,"hotfixes":[plan.fact()],"expires_at":at+60})
}

fn fixture(plan: &Plan, settings: &presence::Settings, key: Key, at: i64) -> Result<Value> {
    let mut config = settings.clone();
    config.test_signer = Some(std::sync::Arc::new(key));
    let receipt = receipt_for(plan, at);
    let id = digest(&serde_json::to_vec(&receipt)?);
    let reason = deploy::signing::deployment_line(
        &plan.target,
        "production",
        &plan.from,
        &plan.to,
        &id,
        Coverage::read(&receipt)?.as_ref(),
    );
    let proof = Proof::confirm_digest(
        Some(&config),
        at,
        &reason,
        "the deployment digest",
        &id,
        |method, key, time| {
            deploy::signing::archived_bytes(&receipt, "demo", "owner", method, key, time)
        },
    )?;
    Ok(json!({"approval":receipt,"proof":proof,"operator":"owner","signature":"fixture"}))
}
#[test]
fn production_statement_cannot_be_retargeted_or_forged() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let enrolment = dir.path().canonicalize()?.join("keys");
    let key = Key(SigningKey::from_slice(&[7; 32]).unwrap());
    std::fs::write(&enrolment,json!({"format":1,"keys":[{"public_key":key.public(),"method":"touch-id","added":"2026-01-01"}]}).to_string())?;
    let settings: presence::Settings = serde_json::from_value(
        json!({"presence":"touch-id","enrolment":enrolment,"key_file":dir.path().join("unused")}),
    )?;
    let terminal = serde_json::from_value(json!({"presence":"terminal","enrolment":enrolment}))?;
    let grant: Grant = serde_json::from_value(fixture(&plan(), &settings, key, 100)?)?;
    assert!(grant.verify(&plan(), Some(&settings), 99, 60).is_err());
    let check = |g: &Grant| g.verify(&plan(), Some(&settings), 159, 60);
    check(&grant)?;
    assert!(grant.verify(&plan(), None, 110, 60).is_err());
    assert!(grant.verify(&plan(), Some(&terminal), 110, 60).is_err());
    assert!(grant.verify(&plan(), Some(&settings), 160, 60).is_err());
    let row = serde_json::to_value(&grant)?;
    for field in [
        "incident",
        "run",
        "target",
        "base",
        "revision",
        "release",
        "from",
        "to",
        "configuration",
    ] {
        let mut data = serde_json::to_value(plan())?;
        data[field] = if matches!(field, "incident" | "run") {
            json!(42)
        } else {
            json!("changed")
        };
        let other: Plan = serde_json::from_value(data)?;
        assert!(grant.verify(&other, Some(&settings), 110, 60).is_err());
        let mut forged = row.clone();
        forged["approval"] = receipt_for(&other, 100);
        let changed: Grant = serde_json::from_value(forged)?;
        assert!(changed.verify(&other, Some(&settings), 110, 60).is_err());
    }
    let mut expiry = row.clone();
    expiry["approval"]["expires_at"] = json!(159);
    let shortened: Grant = serde_json::from_value(expiry)?;
    assert!(shortened.verify(&plan(), Some(&settings), 110, 60).is_err());
    let mut forged = row;
    forged["proof"]["signature"] = Value::Null;
    assert!(check(&serde_json::from_value(forged)?).is_err());
    std::fs::write(enrolment, r#"{"format":1,"keys":[]}"#)?;
    assert!(check(&grant).is_err());
    Ok(())
}

#[test]
fn restart_after_spending_cannot_repeat_an_update() -> Result<()> {
    use crate::hotfix::tests::{commit, seed};
    use std::fs;
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let db = root.join("factory.sqlite3");
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    crate::git::text(&repo, &["init", "-qb", "main"])?;
    fs::write(repo.join("file"), "before")?;
    let base = commit(&repo, "base")?;
    fs::write(repo.join("file"), "after")?;
    let revision = commit(&repo, "fix")?;
    let key = Key(SigningKey::from_slice(&[8; 32]).unwrap());
    let enrolment = root.join("keys");
    fs::write(&enrolment,json!({"format":1,"keys":[{"public_key":key.public(),"method":"touch-id","added":"2026-01-01"}]}).to_string())?;
    let settings = serde_json::from_value(
        json!({"presence":"touch-id","enrolment":enrolment,"key_file":root.join("unused")}),
    )?;
    let release = "c".repeat(64);
    let deployment = Deployment {
        target: "sample",
        repository: "demo",
        source: &repo,
        commit: &revision,
        release: &release,
        version: "1.1.1",
        configuration: "configuration",
        production: true,
        settings: Some(&settings),
    };
    let current = || Ok("1.1.0".to_owned());
    let saved;
    {
        let store = Store::open_for_write(&db)?;
        seed(&store, &repo, &base)?;
        let conn = &store.connection;
        conn.execute(
            "INSERT INTO attempts(run_id,status) VALUES(2,'completed')",
            [],
        )?;
        conn.execute("INSERT INTO approvals(run_id,attempt_id,revision,policy,operator) VALUES(2,1,?1,'policy','owner')",[&revision])?;
        assert!(deployment.authorize(&store, None, current).is_err());
        conn.execute(
            "INSERT INTO hotfix_grants(run,target,release,statement) VALUES(2,'sample',?1,'{}')",
            [&release],
        )?;
        assert!(deployment.authorize(&store, None, current).is_err());
        let (_, plan) = deployment.plans(&store, current)?.pop().unwrap();
        saved = fixture(&plan, &settings, key, clock(conn)?)?;
        assert!(deployment.authorize(&store, Some(&saved), current).is_err());
        conn.execute(
            "INSERT INTO hotfix_grants(run,target,release,statement) VALUES(2,'sample',?1,?2)",
            (&release, saved.to_string()),
        )?;
    }
    {
        let store = Store::open_for_write(&db)?;
        assert!(
            deployment
                .authorize(&store, Some(&saved), || Ok("1.1.2".into()))
                .is_err()
        );
        deployment.authorize(&store, Some(&saved), current)?;
    }
    let store = Store::open_for_write(&db)?;
    assert!(deployment.authorize(&store, None, current).is_err());
    assert!(deployment.authorize(&store, Some(&saved), current).is_err());
    assert_eq!(
        store.connection.query_row(
            "SELECT count(*) FROM hotfix_grants WHERE spent IS NOT NULL",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        1
    );
    Ok(())
}
