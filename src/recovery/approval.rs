use super::{
    Context, Controls, Deserialize, Entry, Observation, Plan, Refused, Result, Row, Serialize,
    Store, Value, clock, database, ensure, hash, history, json, params, presence, rules, safety,
};
use crate::presence::{Details, Helper, Proof, Signer};

// Field order is part of the signed format.
#[derive(Serialize)]
struct Statement<'a> {
    purpose: &'static str,
    version: u32,
    operation: &'static str,
    target: &'a str,
    kind: &'static str,
    incident: Option<i64>,
    step: Value,
    from: Option<&'a str>,
    to: Option<&'a str>,
    deployment: Option<&'a str>,
    configuration: &'a str,
    plan: String,
    expiry: i64,
    operator: &'a str,
    method: &'a str,
    key: Option<&'a str>,
    signed_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grant {
    operator: String,
    signed_at: i64,
    pub expiry: i64,
    pub proof: Proof,
}

#[derive(Clone, Copy)]
pub(super) enum Subject<'a> {
    Rule(&'a rules::Terms),
    One(&'a Plan),
}

impl Subject<'_> {
    pub(super) fn bytes(
        self,
        details: &Details,
        operator: &str,
        signed_at: i64,
        expiry: i64,
    ) -> Result<String> {
        let (target, configuration, step, plan, id) = match self {
            Self::One(p) => (
                &p.target,
                &p.configuration,
                json!(p.step),
                Some(p),
                hash(p)?,
            ),
            Self::Rule(r) => (&r.target, &r.configuration, json!(r.steps), None, hash(r)?),
        };
        Ok(serde_json::to_string(&Statement {
            purpose: "metaphor-factory approval",
            version: 1,
            operation: if plan.is_some() {
                "approve-recovery"
            } else {
                "allow-recovery"
            },
            target,
            kind: if plan.is_some_and(|p| p.production) {
                "production"
            } else {
                "test"
            },
            incident: plan.map(|p| p.incident),
            step,
            from: plan.map(|p| p.from.as_str()),
            to: plan.map(|p| p.to.as_str()),
            deployment: plan.and_then(|p| p.deployment.as_deref()),
            configuration,
            plan: id,
            expiry,
            operator,
            method: &details.method,
            key: details.key.as_deref(),
            signed_at,
        })?)
    }

    pub fn sign(
        self,
        settings: &presence::Settings,
        signer: &dyn Signer,
        owner: &str,
        now: i64,
        expiry: i64,
    ) -> Result<Grant> {
        safety::check()?;
        let mut proof = Proof::prepare_statement(Some(settings), |details| {
            self.bytes(details, owner, now, expiry)
        })?;
        let (reason, answer) = match self {
            Self::Rule(r) => (
                format!(
                    "Allow {} on test target {} until {} UTC (Unix seconds)",
                    json!(r.steps),
                    r.target,
                    expiry
                ),
                &r.target,
            ),
            Self::One(p) => (
                format!(
                    "Approve {} on {} from {} to {} for incident {}",
                    p.step.name(),
                    p.target,
                    p.from,
                    p.to,
                    p.incident
                ),
                &p.target,
            ),
        };
        eprintln!("{reason}");
        proof.confirm_statement(signer, &reason, "the target", answer)?;
        safety::check()?;
        Ok(Grant {
            operator: owner.into(),
            signed_at: now,
            expiry,
            proof,
        })
    }
}

impl Grant {
    pub fn check(
        &self,
        subject: Subject<'_>,
        settings: &presence::Settings,
        now: i64,
    ) -> Result<()> {
        ensure!(
            self.signed_at <= now && now < self.expiry,
            "approval expired or not yet valid"
        );
        let expected = subject.bytes(
            &self.proof.details,
            &self.operator,
            self.signed_at,
            self.expiry,
        )?;
        self.proof.verify_statement(&expected, Some(settings))
    }

    pub fn check_plan(&self, plan: &Plan, controls: &Controls<'_>, now: i64) -> Result<()> {
        let (target, settings) = controls.target(&plan.target)?;
        let method = method(controls, plan.production || target.production())?;
        ensure!(
            self.signed_at.checked_add(settings.approval.into()) == Some(self.expiry),
            "approval duration changed"
        );
        self.check(Subject::One(plan), method, now)
    }

    pub fn details(&self) -> Value {
        json!({"operator":self.operator,"method":self.proof.details.method,"key":self.proof.details.key,"expiry":self.expiry})
    }
}

fn method<'a>(controls: &'a Controls<'_>, production: bool) -> Result<&'a presence::Settings> {
    presence::check_requirement(controls.approval)?;
    ensure!(
        !production || controls.approval.is_some_and(presence::Settings::touch),
        Refused::Evidence(
            "Production recovery requires Touch ID. Inspect deploy show and recover the service manually."
        )
    );
    controls
        .approval
        .context(Refused::Evidence("configure approval or recover manually"))
}

pub(super) fn proposal(
    store: &Store,
    controls: &Controls<'_>,
    id: i64,
    expected: &str,
) -> Result<Plan> {
    let db = &store.connection;
    let row = Row::load(db, id)?.context("no recovery proposal")?;
    ensure!(
        row.state == "proposed" && row.started.is_none() && row.digest == expected,
        Refused::Evidence("expected the current proposed plan")
    );
    let plan = row.plan.context("missing plan")?;
    let observation = Observation::load(db, id)?;
    let (target, _) = controls.target(&observation.target)?;
    method(
        controls,
        observation.production || target.production() || plan.production,
    )?;
    ensure!(
        plan.incident == id
            && plan.target == observation.target
            && plan.production == (observation.production || target.production())
            && hash(&plan)? == expected
            && target.binding()? == plan.configuration,
        Refused::Evidence("plan changed")
    );
    ensure!(
        observation.closed_at.is_none()
            && observation.recovered.is_none()
            && observation.ready
            && store
                .watch_summary()?
                .is_some_and(|s| s["state"] == "watching"),
        Refused::Evidence("requires an open incident and a live watcher to confirm recovery")
    );
    Ok(plan)
}

pub(super) fn approve(
    store: &Store,
    controls: &Controls<'_>,
    id: i64,
    expected: &str,
    operator: &str,
) -> Result<Value> {
    let seen = Observation::load(&store.connection, id)?;
    let (target, _) = controls.target(&seen.target)?;
    let settings = method(controls, seen.production || target.production())?;
    safety::require_operator()?;
    approve_with(
        store,
        controls,
        id,
        expected,
        operator,
        &Helper::new(settings)?,
    )
}

pub(super) fn approve_with(
    store: &Store,
    controls: &Controls<'_>,
    id: i64,
    expected: &str,
    operator: &str,
    signer: &dyn Signer,
) -> Result<Value> {
    let db = &store.connection;
    let plan = proposal(store, controls, id, expected)?;
    let (_, settings) = controls.target(&plan.target)?;
    let owner = store.approval_operator(operator)?;
    let now = clock(db)?;
    let grant = Subject::One(&plan).sign(
        method(controls, plan.production)?,
        signer,
        owner,
        now,
        now + i64::from(settings.approval),
    )?;
    let tx = history::immediate(db)?;
    let current = proposal(store, controls, id, expected)?;
    grant.check_plan(&current, controls, clock(&tx)?)?;
    tx.execute(
        "UPDATE recoveries SET approval=?2,authority=?3 WHERE incident=?1",
        params![
            id,
            serde_json::to_string(&grant)?,
            format!("approval ({})", grant.proof.details.method)
        ],
    )?;
    database::event(&tx, id, "approved", "owner-approved")?;
    history::append(
        &tx,
        &Entry::service("recovery-approval", &plan.target, expected, "requested")
            .decision("approved")
            .details(grant.details()),
    )?;
    tx.commit()?;
    Ok(json!({"state":"approved","expires":grant.expiry}))
}
