//! A deployment must satisfy both the existing terminal protocol and each
//! outstanding incident's independent, single-use signature.
use super::{
    Context, Deserialize, Fix, Path, Result, Serialize, Store, Value, clock, ensure, history, json,
    params, presence, safety,
};
use crate::presence::{Details, Helper, Proof, Signer};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Plan {
    target: String,
    incident: i64,
    run: i64,
    base: String,
    revision: String,
    release: String,
    from: String,
    to: String,
    configuration: String,
}

#[derive(Serialize)]
struct Statement<'a> {
    purpose: &'static str,
    version: u32,
    operation: &'static str,
    #[serde(flatten)]
    plan: &'a Plan,
    expiry: i64,
    operator: &'a str,
    method: &'a str,
    key: Option<&'a str>,
    signed_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    plan: Plan,
    operator: String,
    signed_at: i64,
    expiry: i64,
    proof: Proof,
}

fn touch(settings: Option<&presence::Settings>) -> Result<&presence::Settings> {
    settings.filter(|s| s.touch()).context(
        "Production hotfixes require approval.presence set to touch-id and an enrolled key.",
    )
}

impl Plan {
    fn bytes(
        &self,
        details: &Details,
        operator: &str,
        signed_at: i64,
        expiry: i64,
    ) -> Result<String> {
        Ok(serde_json::to_string(&Statement {
            purpose: "metaphor-factory approval",
            version: 1,
            operation: "approve-hotfix",
            plan: self,
            expiry,
            operator,
            method: &details.method,
            key: details.key.as_deref(),
            signed_at,
        })?)
    }

    fn sign(
        self,
        settings: &presence::Settings,
        signer: &dyn Signer,
        owner: &str,
        now: i64,
        seconds: u32,
    ) -> Result<Grant> {
        let expiry = now + i64::from(seconds);
        let mut proof = Proof::prepare_statement(touch(Some(settings))?, |details| {
            self.bytes(details, owner, now, expiry)
        })?;
        let message = format!(
            "Approve hotfix on {} for incident {} from {} to {}",
            self.target, self.incident, self.from, self.to
        );
        safety::check()?;
        proof.confirm_statement(signer, &message, "the target", &self.target)?;
        safety::check()?;
        Ok(Grant {
            plan: self,
            operator: owner.into(),
            signed_at: now,
            expiry,
            proof,
        })
    }
}

impl Grant {
    fn verify(
        &self,
        plan: &Plan,
        settings: Option<&presence::Settings>,
        now: i64,
        seconds: u32,
    ) -> Result<()> {
        ensure!(
            self.plan == *plan && self.proof.details.method == "touch-id",
            "wrong hotfix approval"
        );
        ensure!(
            self.signed_at.checked_add(i64::from(seconds)) == Some(self.expiry)
                && self.signed_at <= now
                && now < self.expiry,
            "hotfix approval expired or not yet valid"
        );
        self.proof.verify_statement(
            &plan.bytes(
                &self.proof.details,
                &self.operator,
                self.signed_at,
                self.expiry,
            )?,
            Some(touch(settings)?),
        )
    }
}

pub(crate) struct Deployment<'a> {
    pub target: &'a str,
    pub repository: &'a str,
    pub source: &'a Path,
    pub commit: &'a str,
    pub release: &'a str,
    pub version: &'a str,
    pub configuration: &'a str,
    pub production: bool,
    pub settings: Option<&'a presence::Settings>,
}

impl Deployment<'_> {
    fn plans(
        &self,
        store: &Store,
        current: impl FnOnce() -> Result<String>,
    ) -> Result<Vec<(Fix, Plan)>> {
        let mut matches = Vec::new();
        for fix in super::containment::repository(store, self.repository, self.source)? {
            if fix.revision.is_none()
                || (fix.in_main() && fix.production_verified(store, self.settings)?)
            {
                continue;
            }
            if fix.contains(store, self.source, self.commit)?.is_some() {
                ensure!(
                    self.production || !fix.production || self.target != fix.target,
                    "The incident is production. Restore the production target and approve with Touch ID."
                );
                matches.push(fix);
            }
        }
        if matches.is_empty() {
            return Ok(vec![]);
        }
        let from = current()?;
        matches
            .into_iter()
            .map(|fix| {
                if self.production {
                    ensure!(
                        self.target != fix.target
                            || self.commit != fix.revision()?
                            || from == fix.running,
                        "production changed since the hotfix started"
                    );
                    touch(self.settings)?;
                }
                let plan = Plan {
                    target: self.target.into(),
                    incident: fix.id,
                    run: fix.run.get(),
                    base: fix.base.clone(),
                    revision: fix.revision()?.into(),
                    release: self.release.into(),
                    from: from.clone(),
                    to: self.version.into(),
                    configuration: self.configuration.into(),
                };
                Ok((fix, plan))
            })
            .collect()
    }

    pub(crate) fn preflight(
        &self,
        store: &Store,
        current: impl FnOnce() -> Result<String>,
    ) -> Result<()> {
        self.plans(store, current).map(|_| ())
    }

    fn spend(&self, tx: &rusqlite::Connection, fix: &Fix, plan: &Plan, now: i64) -> Result<()> {
        let (id, raw): (i64, String) = tx
            .query_row(
                "SELECT id,statement FROM hotfix_grants WHERE run=?1 AND target=?2
             AND statement IS NOT NULL ORDER BY id DESC LIMIT 1",
                (fix.root, self.target),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .context("missing production hotfix approval")?;
        let grant: Grant = serde_json::from_str(&raw)?;
        grant.verify(plan, self.settings, now, fix.settings.approval)?;
        ensure!(
            serde_json::to_string(&grant)? == raw,
            "changed hotfix approval"
        );
        let spent = tx.execute(
            "UPDATE hotfix_grants SET spent=?2 WHERE id=?1 AND spent IS NULL AND release=?3",
            params![id, now, self.release],
        )?;
        ensure!(spent == 1, "changed or used hotfix approval");
        fix.record(tx, "hotfix-deployment", false, json!(plan))
    }

    pub(crate) fn authorize(
        &self,
        store: &Store,
        owner: Option<&str>,
        current: impl FnOnce() -> Result<String>,
    ) -> Result<()> {
        let plans = self.plans(store, current)?;
        if plans.is_empty() {
            return Ok(());
        }
        let db = &store.connection;
        if let Some(owner) = owner {
            let settings = touch(self.settings)?;
            let signer = Helper::new(settings)?;
            for (fix, plan) in plans {
                let grant =
                    plan.sign(settings, &signer, owner, clock(db)?, fix.settings.approval)?;
                fix.save_grant(store, settings, &grant)?;
            }
        } else {
            let tx = history::immediate(db)?;
            for (fix, plan) in plans {
                let now = clock(&tx)?;
                if self.production {
                    self.spend(&tx, &fix, &plan, now)?;
                } else {
                    tx.execute(
                        "INSERT INTO hotfix_grants(run,target,release,spent) VALUES(?1,?2,?3,?4)",
                        params![fix.root, self.target, self.release, now],
                    )?;
                }
                if self.target == fix.target {
                    tx.execute(
                        "UPDATE hotfixes SET release=?2 WHERE run=?1",
                        (fix.root, self.release),
                    )?;
                }
            }
            tx.commit()?;
        }
        Ok(())
    }
}

impl Fix {
    fn save_grant(
        &self,
        store: &Store,
        settings: &presence::Settings,
        grant: &Grant,
    ) -> Result<()> {
        let tx = history::immediate(&store.connection)?;
        let plan = &grant.plan;
        grant.verify(plan, Some(settings), clock(&tx)?, self.settings.approval)?;
        tx.execute(
            "INSERT INTO hotfix_grants(run,target,release,statement) VALUES(?1,?2,?3,?4)",
            params![
                self.root,
                plan.target,
                plan.release,
                serde_json::to_string(grant)?
            ],
        )?;
        // The watcher may be offline for the entire lifetime of this signature.
        // Close the current request so expiry creates a fresh stage event.
        tx.execute("INSERT INTO hotfix_events(run,stage,reason)
            SELECT run,'deploying','Start the approved release or inspect any interrupted deployment.'
            FROM hotfixes WHERE run=?1 AND target=?2 AND release=?3 AND cancelled IS NULL AND completed IS NULL
            AND (SELECT stage FROM hotfix_events WHERE run=?1 ORDER BY id DESC LIMIT 1)='production-approval'",
            params![self.root,plan.target,plan.release])?;
        self.record(&tx,"hotfix-approval",true,json!({"plan":plan,"operator":grant.operator,"expiry":grant.expiry,"key":grant.proof.details.key}))?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn statement(
        &self,
        store: &Store,
        settings: Option<&presence::Settings>,
    ) -> Result<Value> {
        use rusqlite::OptionalExtension;
        let db = &store.connection;
        let row:Option<(String,Option<i64>)>=db.query_row("SELECT statement,spent FROM hotfix_grants WHERE run=?1 AND target=?2 AND statement IS NOT NULL ORDER BY id DESC LIMIT 1",
            (self.root,&self.target),|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((raw, spent)) = row else {
            return Ok(json!("none"));
        };
        let Ok(grant) = serde_json::from_str::<Grant>(&raw) else {
            return Ok(json!("invalid"));
        };
        let valid = grant.plan.target == self.target
            && grant.plan.incident == self.id
            && grant.plan.run == self.run.get()
            && grant.plan.base == self.base
            && Some(&grant.plan.revision) == self.revision.as_ref()
            && grant
                .verify(
                    &grant.plan,
                    settings,
                    spent.unwrap_or(clock(db)?),
                    self.settings.approval,
                )
                .is_ok();
        Ok(
            json!({"verified":valid,"spent":spent,"expiry":grant.expiry,"operator":grant.operator,"method":grant.proof.details.method,"release":grant.plan.release}),
        )
    }
}

impl Fix {
    // A database flag cannot retire the Touch ID requirement. Match a signed,
    // spent decision to a verified production receipt for this exact release.
    fn production_verified(
        &self,
        store: &Store,
        settings: Option<&presence::Settings>,
    ) -> Result<bool> {
        let mut query = store.connection.prepare(
            "SELECT target,release,statement,spent FROM hotfix_grants
            WHERE run=?1 AND spent IS NOT NULL AND statement IS NOT NULL ORDER BY id DESC",
        )?;
        let mut rows = query.query([self.root])?;
        while let Some(row) = rows.next()? {
            let target: String = row.get(0)?;
            let release: String = row.get(1)?;
            let raw: String = row.get(2)?;
            let Ok(grant) = serde_json::from_str::<Grant>(&raw) else {
                continue;
            };
            let view = crate::workflow::weekly::deploy::receipts::hotfix_receipt(
                store.state_dir()?,
                &target,
                &release,
            )?;
            let record = &view["record"];
            let plan = &grant.plan;
            if plan.target == target
                && plan.release == release
                && plan.run == self.run.get()
                && plan.incident == self.id
                && plan.base == self.base
                && plan.revision == self.revision()?
                && grant
                    .verify(plan, settings, row.get(3)?, self.settings.approval)
                    .is_ok()
                && record["phase"] == "verified"
                && record["production_approval"].is_string()
                && record["configuration"] == plan.configuration
                && record["previous"] == plan.from
                && record["release"]["version"] == plan.to
                && record["update"]["from"] == plan.from
                && record["update"]["to"] == plan.to
                && record["update"]["ending"] == "succeeded"
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    mod targets;
    use super::*;
    use crate::presence::Signed;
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
    #[test]
    fn production_statement_cannot_be_retargeted_or_forged() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let enrolment = dir.path().canonicalize()?.join("keys");
        let key = Key(SigningKey::from_slice(&[7; 32]).unwrap());
        std::fs::write(&enrolment,json!({"format":1,"keys":[{"public_key":key.public(),"method":"touch-id","added":"2026-01-01"}]}).to_string())?;
        let settings: presence::Settings = serde_json::from_value(
            json!({"presence":"touch-id","enrolment":enrolment,"key_file":dir.path().join("unused")}),
        )?;
        let terminal =
            serde_json::from_value(json!({"presence":"terminal","enrolment":enrolment}))?;
        let grant = plan().sign(&settings, &key, "owner", 100, 60)?;
        let check = |g: &Grant| g.verify(&plan(), Some(&settings), 159, 60);
        check(&grant)?;
        assert!(grant.verify(&plan(), None, 110, 60).is_err());
        assert!(grant.verify(&plan(), Some(&terminal), 110, 60).is_err());
        assert!(grant.verify(&plan(), Some(&settings), 160, 60).is_err());
        let row = serde_json::to_value(&grant)?;
        for field in [
            "target",
            "base",
            "revision",
            "release",
            "from",
            "to",
            "configuration",
        ] {
            let mut data = serde_json::to_value(plan())?;
            data[field] = json!("changed");
            let other: Plan = serde_json::from_value(data)?;
            assert!(grant.verify(&other, Some(&settings), 110, 60).is_err());
            let mut forged = row.clone();
            forged["plan"] = serde_json::to_value(&other)?;
            let changed: Grant = serde_json::from_value(forged)?;
            assert!(changed.verify(&other, Some(&settings), 110, 60).is_err());
        }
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
            conn.execute("INSERT INTO hotfix_grants(run,target,release,statement) VALUES(2,'sample',?1,'{}')",[&release])?;
            assert!(deployment.authorize(&store, None, current).is_err());
            let (_, plan) = deployment.plans(&store, current)?.pop().unwrap();
            let grant = plan.sign(&settings, &key, "owner", clock(conn)?, 60)?;
            conn.execute(
                "INSERT INTO hotfix_grants(run,target,release,statement) VALUES(2,'sample',?1,?2)",
                (&release, serde_json::to_string(&grant)?),
            )?;
        }
        {
            let store = Store::open_for_write(&db)?;
            assert!(
                deployment
                    .authorize(&store, None, || Ok("1.1.2".into()))
                    .is_err()
            );
            deployment.authorize(&store, None, current)?;
        }
        let store = Store::open_for_write(&db)?;
        assert!(deployment.authorize(&store, None, current).is_err());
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
}
