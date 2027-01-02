use super::{
    Connection, Context, Controls, Entry, OptionalExtension, Plan, Refused, Result, Serialize,
    Step, Store, Value, approval, clock, ensure, hash, history, json, params,
};
use approval::{Grant, Subject};

#[derive(Serialize)]
pub(super) struct Terms {
    pub target: String,
    pub kind: &'static str,
    pub steps: Vec<Step>,
    pub configuration: String,
    pub expires: i64,
}

pub(super) struct Rule {
    pub id: i64,
    terms: Terms,
    proof: String,
    withdrawn: Option<i64>,
    until: String,
}

pub(super) fn end(db: &Connection, day: &str) -> Result<i64> {
    let end: Option<i64> = db.query_row(
        "SELECT CASE WHEN length(?1)=10 AND date(?1,'+0 days')=?1
         AND ?1 BETWEEN date('now','+1 day') AND date('now','+90 days')
         THEN unixepoch(?1,'+1 day') END",
        [day],
        |r| r.get(0),
    )?;
    end.context(Refused::Evidence(
        "use a UTC date from tomorrow through 90 days away",
    ))
}

const END: &str = "The rule ends at the start of the specified UTC day plus one day (00:00 UTC the following day).";

pub(super) fn allow(
    store: &Store,
    controls: &Controls<'_>,
    name: &str,
    steps: &[Step],
    until: &str,
    operator: &str,
) -> Result<Value> {
    let db = &store.connection;
    ensure!(
        controls
            .deployments
            .get(name)
            .is_none_or(|target| !target.production()),
        Refused::Evidence(
            "Production never accepts a standing rule. Approve an individual plan with Touch ID."
        )
    );
    let (target, _) = controls.target(name)?;
    let settings = controls
        .approval
        .context(Refused::Evidence("configure approval first"))?;
    crate::presence::check_requirement(Some(settings))?;
    let owner = store.approval_operator(operator)?;
    let mut steps = steps.to_vec();
    steps.sort_unstable();
    steps.dedup();
    ensure!(!steps.is_empty(), "choose at least one step");
    let expires = end(db, until)?;
    let terms = Terms {
        target: name.into(),
        kind: "test",
        steps,
        configuration: target.binding()?,
        expires,
    };
    eprintln!("Through {until}. {END}");
    crate::safety::require_operator()?;
    let signer = crate::presence::Helper::new(settings)?;
    let grant = Subject::Rule(&terms).sign(settings, &signer, owner, clock(db)?, expires)?;
    let tx = history::immediate(db)?;
    ensure!(
        target.binding()? == terms.configuration && end(&tx, until)? == expires,
        "rule changed"
    );
    grant.check(Subject::Rule(&terms), settings, clock(&tx)?)?;
    deactivate(&tx, name)?;
    tx.execute(
        "INSERT INTO recovery_rules(target,steps,configuration,expires,proof) VALUES(?,?,?,?,?)",
        params![
            name,
            serde_json::to_string(&terms.steps)?,
            terms.configuration,
            expires,
            serde_json::to_string(&grant)?
        ],
    )?;
    let id = tx.last_insert_rowid();
    history::append(
        &tx,
        &Entry::service("recovery-rule", name, &hash(&terms)?, "requested")
            .decision("approved")
            .details(grant.details()),
    )?;
    tx.commit()?;
    Ok(
        json!({"rule":id,"target":name,"steps":terms.steps,"until":until,"expires":expires,"end":END}),
    )
}

fn deactivate(db: &Connection, name: &str) -> Result<()> {
    if let Some(rule) = Rule::active(db, name)? {
        db.execute(
            "UPDATE recovery_rules SET withdrawn=unixepoch() WHERE id=?1",
            [rule.id],
        )?;
        history::append(
            db,
            &Entry::service("recovery-rule", name, &hash(&rule.terms)?, "withdrawn"),
        )?;
    }
    Ok(())
}

pub(super) fn withdraw(db: &Connection, name: &str) -> Result<Value> {
    let tx = history::immediate(db)?;
    deactivate(&tx, name)?;
    tx.commit()?;
    Ok(json!({"target":name,"state":"withdrawn"}))
}

impl Rule {
    pub fn load(db: &Connection, id: i64) -> Result<Self> {
        let (target, steps, configuration, expires, proof, withdrawn, until) = db.query_row(
            "SELECT target,steps,configuration,expires,proof,withdrawn,
                coalesce(date(expires,'unixepoch','-1 day'),'invalid')
             FROM recovery_rules WHERE id=?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )?;
        Ok(Self {
            id,
            terms: Terms {
                target,
                kind: "test",
                steps: serde_json::from_str(&steps).unwrap_or_default(),
                configuration,
                expires,
            },
            proof,
            withdrawn,
            until,
        })
    }

    pub(super) fn active(db: &Connection, name: &str) -> Result<Option<Self>> {
        db.query_row(
            "SELECT id FROM recovery_rules WHERE target=?1 AND withdrawn IS NULL",
            [name],
            |r| r.get(0),
        )
        .optional()?
        .map(|id| Self::load(db, id))
        .transpose()
    }

    fn check(&self, controls: &Controls<'_>, now: i64) -> Result<Grant> {
        let t = &self.terms;
        let (target, _) = controls.target(&t.target)?;
        let grant: Grant = serde_json::from_str(&self.proof)?;
        ensure!(
            self.withdrawn.is_none()
                && !t.steps.is_empty()
                && t.steps.windows(2).all(|pair| pair[0] < pair[1])
                && !target.production()
                && t.expires == grant.expiry
                && t.configuration == target.binding()?,
            "rule no longer applies"
        );
        grant.check(
            Subject::Rule(t),
            controls.approval.context("approval missing")?,
            now,
        )?;
        Ok(grant)
    }

    pub fn applies(&self, controls: &Controls<'_>, plan: &Plan, now: i64) -> bool {
        !plan.production
            && self.terms.target == plan.target
            && self.terms.configuration == plan.configuration
            && self.terms.steps.contains(&plan.step)
            && self.check(controls, now).is_ok()
    }

    pub fn view(&self, controls: &Controls<'_>, now: i64) -> Value {
        json!({"id":self.id,"target":self.terms.target,"steps":self.terms.steps,"until":self.until,"expires":self.terms.expires,
            "end":END,"withdrawn":self.withdrawn,"applies":self.check(controls,now).is_ok()})
    }
}

pub(super) fn automatic(
    db: &Connection,
    controls: &Controls<'_>,
    plan: &Plan,
    now: i64,
) -> Result<Option<(i64, String)>> {
    if plan.production {
        return Ok(None);
    }
    let Ok(Some(rule)) = Rule::active(db, &plan.target) else {
        return Ok(None);
    };
    if !rule.applies(controls, plan, now) {
        return Ok(None);
    }
    let recent: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recoveries r JOIN incidents i ON i.id=r.incident
        WHERE i.target=?1 AND r.rule IS NOT NULL AND r.started>?2-86400)",
        (&plan.target, now),
        |r| r.get(0),
    )?;
    Ok((!recent).then(|| {
        (
            rule.id,
            format!("rule {} through {} UTC", rule.id, rule.until),
        )
    }))
}
