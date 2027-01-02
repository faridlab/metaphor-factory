//! Every covered run links to the same signed production deployment.
use super::{
    Context, Deserialize, Fix, Path, Result, Serialize, Store, Value, clock, deploy, digest,
    ensure, history, json, params, presence,
};
use crate::presence::Proof;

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

fn touch(settings: Option<&presence::Settings>) -> Result<&presence::Settings> {
    presence::check_requirement(settings)?;
    settings.filter(|s| s.touch()).context(
        "Production hotfixes require approval.presence set to touch-id and an enrolled key.",
    )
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
        matches.sort_by_key(|fix| fix.run.get());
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

    #[cfg(test)]
    fn preflight(&self, store: &Store, current: impl FnOnce() -> Result<String>) -> Result<()> {
        self.plans(store, current).map(|_| ())
    }

    pub(crate) fn coverage(
        &self,
        store: &Store,
        previous: &str,
        at: i64,
    ) -> Result<Option<Coverage>> {
        Coverage::new(&self.plans(store, || Ok(previous.into()))?, at)
    }

    fn checked(&self, store: &Store, saved: &Value, previous: &str) -> Result<Vec<(Fix, Plan)>> {
        let plans = self.plans(store, || Ok(previous.into()))?;
        let approval = &saved["approval"];
        let signed = Coverage::read(approval)?;
        let at = signed.as_ref().map_or(0, |extra| extra.signed_at);
        ensure!(
            signed == Coverage::new(&plans, at)?,
            "hotfixes changed. Approve the deployment again"
        );
        if let Some(extra) = signed {
            extra.valid_at(clock(&store.connection)?)?;
            let grant: Grant = serde_json::from_value(saved.clone())?;
            for (fix, plan) in &plans {
                grant.verify(
                    plan,
                    self.settings,
                    clock(&store.connection)?,
                    fix.settings.approval,
                )?;
            }
        }
        Ok(plans)
    }

    pub(crate) fn record_approval(
        &self,
        store: &Store,
        saved: &Value,
        previous: &str,
    ) -> Result<()> {
        let tx = history::immediate(&store.connection)?;
        let plans = self.checked(store, saved, previous)?;
        if plans.is_empty() {
            return Ok(());
        }
        for (fix, plan) in plans {
            fix.save_grant(&tx, &plan, saved)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn check_pending(&self, store: &Store, saved: &Value, previous: &str) -> Result<()> {
        for (fix, plan) in self.checked(store, saved, previous)? {
            plan.pending(&store.connection, fix.root, saved)?;
        }
        Ok(())
    }

    pub(crate) fn authorize(
        &self,
        store: &Store,
        saved: Option<&Value>,
        current: impl FnOnce() -> Result<String>,
    ) -> Result<()> {
        let db = &store.connection;
        // Take the write lock before the final read. A concurrent run approval
        // cannot change the set between comparison and spending.
        let tx = history::immediate(db)?;
        let plans = if self.production {
            if let Some(view) = saved {
                self.checked(store, view, &current()?)?
            } else {
                ensure!(
                    self.plans(store, current)?.is_empty(),
                    "missing production hotfix approval"
                );
                return Ok(());
            }
        } else {
            self.plans(store, current)?
        };
        if plans.is_empty() {
            return Ok(());
        }
        for (fix, plan) in plans {
            let now = clock(&tx)?;
            if self.production {
                let view = saved.context("missing deployment approval")?;
                let id = plan.pending(&tx, fix.root, view)?;
                Coverage::read(&view["approval"])?
                    .context("missing hotfix facts")?
                    .valid_at(now)?;
                ensure!(
                    tx.execute(
                        "UPDATE hotfix_grants SET spent=?2 WHERE id=?1 AND spent IS NULL",
                        params![id, now]
                    )? == 1,
                    "changed or used hotfix approval"
                );
                fix.record(&tx, "hotfix-deployment", false, json!(plan))?;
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
        Ok(())
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fact {
    pub incident: i64,
    run: i64,
    base: String,
    revision: String,
}

#[derive(PartialEq, Eq)]
pub(crate) struct Coverage {
    pub hotfixes: Vec<Fact>,
    pub expires_at: i64,
    pub signed_at: i64,
}

impl Coverage {
    fn new(plans: &[(Fix, Plan)], signed_at: i64) -> Result<Option<Self>> {
        let Some(seconds) = plans.iter().map(|(f, _)| f.settings.approval).min() else {
            return Ok(None);
        };
        ensure!(
            (60..=3600).contains(&seconds),
            "invalid hotfix approval lifetime"
        );
        Ok(Some(Self {
            hotfixes: plans.iter().map(|(_, plan)| plan.fact()).collect(),
            expires_at: signed_at
                .checked_add(seconds.into())
                .context("invalid expiry")?,
            signed_at,
        }))
    }

    pub(crate) fn insert(&self, receipt: &mut Value) {
        receipt["hotfixes"] = json!(self.hotfixes);
        receipt["expires_at"] = json!(self.expires_at);
    }

    pub(crate) fn read(receipt: &Value) -> Result<Option<Self>> {
        if receipt.get("hotfixes").is_none() && receipt.get("expires_at").is_none() {
            return Ok(None);
        }
        let hotfixes: Vec<Fact> = serde_json::from_value(receipt["hotfixes"].clone())?;
        ensure!(
            !hotfixes.is_empty() && hotfixes.windows(2).all(|w| w[0].run < w[1].run),
            "invalid hotfix list"
        );
        Ok(Some(Self {
            hotfixes,
            expires_at: receipt["expires_at"].as_i64().context("missing expiry")?,
            signed_at: i64::try_from(
                receipt["at_ms"].as_u64().context("missing approval time")? / 1000,
            )?,
        }))
    }

    pub(crate) fn valid_at(&self, now: i64) -> Result<()> {
        ensure!(
            self.signed_at <= now && now < self.expires_at,
            "hotfix approval expired or not yet valid"
        );
        Ok(())
    }
}

impl Plan {
    fn fact(&self) -> Fact {
        Fact {
            incident: self.incident,
            run: self.run,
            base: self.base.clone(),
            revision: self.revision.clone(),
        }
    }

    fn pending(&self, db: &rusqlite::Connection, root: i64, saved: &Value) -> Result<i64> {
        // A crash may leave an older approval file beside the newest grant.
        // Only the last decision for this run and target can be spent.
        let (id, raw): (i64, String) = db
            .query_row(
                "SELECT id,statement FROM hotfix_grants
                 WHERE run=?1 AND target=?2 AND release=?3 AND spent IS NULL
                   AND id=(SELECT max(id) FROM hotfix_grants
                           WHERE run=?1 AND target=?2 AND statement IS NOT NULL)",
                params![root, self.target, self.release],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .context("missing or used hotfix approval")?;
        ensure!(
            serde_json::to_string(saved)? == raw,
            "deployment approval changed. Approve again"
        );
        Ok(id)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    approval: Value,
    operator: String,
    proof: Value,
    signature: String,
}

impl Grant {
    fn verify(
        &self,
        plan: &Plan,
        settings: Option<&presence::Settings>,
        now: i64,
        seconds: u32,
    ) -> Result<()> {
        let settings = Some(touch(settings)?);
        let receipt = &self.approval;
        let coverage = Coverage::read(receipt)?.context("missing hotfix facts")?;
        coverage.valid_at(now)?;
        ensure!(
            coverage
                .signed_at
                .checked_add(seconds.into())
                .is_some_and(|end| coverage.expires_at <= end)
                && coverage.hotfixes.contains(&plan.fact())
                && receipt["target"] == plan.target
                && receipt["configuration"] == plan.configuration
                && receipt["release"]["digest"] == plan.release
                && receipt["previous"] == plan.from
                && receipt["release"]["version"] == plan.to,
            "wrong hotfix approval"
        );
        let proof: Proof = serde_json::from_value(self.proof.clone())?;
        let text: Value = serde_json::from_str(
            self.proof["statement"]
                .as_str()
                .context("missing statement")?,
        )?;
        let environment = text["environment"]
            .as_str()
            .context("missing environment")?;
        ensure!(
            proof.details.method == "touch-id" && proof.signed_at()? == coverage.signed_at,
            "wrong hotfix proof"
        );
        Proof::check_digest(Some(&proof), settings, |method, key, time| {
            deploy::signing::archived_bytes(receipt, environment, &self.operator, method, key, time)
        })
    }

    fn plan(&self, fix: &Fix, target: &str, release: &str) -> Result<Plan> {
        Ok(Plan {
            target: target.into(),
            incident: fix.id,
            run: fix.run.get(),
            base: fix.base.clone(),
            revision: fix.revision()?.into(),
            release: release.into(),
            from: serde_json::from_value(self.approval["previous"].clone())?,
            to: serde_json::from_value(self.approval["release"]["version"].clone())?,
            configuration: serde_json::from_value(self.approval["configuration"].clone())?,
        })
    }
}

impl Fix {
    fn save_grant(&self, tx: &rusqlite::Connection, plan: &Plan, saved: &Value) -> Result<()> {
        tx.execute(
            "INSERT INTO hotfix_grants(run,target,release,statement) VALUES(?1,?2,?3,?4)",
            params![self.root, plan.target, plan.release, saved.to_string()],
        )?;
        // Expiry must create a fresh notice even if the watcher was offline.
        tx.execute(
            "INSERT INTO hotfix_events(run,stage,reason)
             SELECT run,'deploying','Start the approved release or inspect any interrupted deployment.'
             FROM hotfixes WHERE run=?1 AND target=?2 AND release=?3
               AND cancelled IS NULL AND completed IS NULL
               AND (SELECT stage FROM hotfix_events WHERE run=?1 ORDER BY id DESC LIMIT 1)='production-approval'",
            params![self.root, plan.target, plan.release],
        )?;
        self.record(
            tx,
            "hotfix-approval",
            true,
            json!({
                "plan": plan, "operator": saved["operator"],
                "digest": digest(&serde_json::to_vec(&saved["approval"])?),
                "expires_at": saved["approval"]["expires_at"],
                "key": saved["proof"]["details"]["key"]
            }),
        )
    }

    pub(super) fn statement(
        &self,
        store: &Store,
        settings: Option<&presence::Settings>,
    ) -> Result<Value> {
        use rusqlite::OptionalExtension;
        let db = &store.connection;
        let row: Option<(String, Option<i64>, String)> = db
            .query_row(
                "SELECT statement,spent,release FROM hotfix_grants
            WHERE run=?1 AND target=?2 AND statement IS NOT NULL ORDER BY id DESC LIMIT 1",
                (self.root, &self.target),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((raw, spent, release)) = row else {
            return Ok(json!("none"));
        };
        let Ok(grant) = serde_json::from_str::<Grant>(&raw) else {
            return Ok(json!("invalid"));
        };
        let now = spent.unwrap_or(clock(db)?);
        let valid = grant
            .plan(self, &self.target, &release)
            .and_then(|plan| grant.verify(&plan, settings, now, self.settings.approval))
            .is_ok()
            && (spent.is_some()
                || deploy::receipts::pending_matches(store.state_dir()?, &self.target, &raw));
        Ok(
            json!({"verified":valid,"spent":spent,"expiry":grant.approval["expires_at"],"operator":grant.operator,
            "method":grant.proof["details"]["method"],"release":release}),
        )
    }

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
            let Ok(plan) = grant.plan(self, &target, &release) else {
                continue;
            };
            if grant
                .verify(&plan, settings, row.get(3)?, self.settings.approval)
                .is_err()
            {
                continue;
            }
            let view = deploy::receipts::hotfix_receipt(store.state_dir()?, &target, &release)?;
            let record = &view["record"];
            if record["phase"] == "verified"
                && record["production_approval"] == digest(&serde_json::to_vec(&grant.approval)?)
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
mod tests;
