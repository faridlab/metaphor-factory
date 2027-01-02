use super::{
    Connection, Context, Controls, Entry, OptionalExtension, Plan, Result, Value, approval, clock,
    ensure, hash, history, json, params, rules, watch,
};

pub(super) struct Observation {
    pub target: String,
    pub production: bool,
    pub started: i64,
    pub opened: i64,
    pub waiting: Option<i64>,
    pub recovered: Option<i64>,
    pub closed_at: Option<i64>,
    pub returns: u32,
    pub at: Option<i64>,
    pub stale: i64,
    pub health: Option<String>,
    pub check: bool,
    pub ready: bool,
}

impl Observation {
    pub fn load(db: &Connection, id: i64) -> Result<Self> {
        Ok(db.query_row(
            "SELECT i.target,i.production OR t.production,json_extract(i.details,'$.started_at'),
            json_extract(i.details,'$.recovered_at'),i.closed_at,json_extract(i.details,'$.returns'),
            json_extract(t.state,'$.at'),w.stale_after,json_extract(t.state,'$.health'),
            coalesce(json_extract(t.state,'$.check_failed'),0),
            w.ready AND w.off_at IS NULL AND unixepoch() BETWEEN w.beat AND w.beat+w.stale_after,
            json_extract(i.details,'$.opened_at'),(SELECT deadline FROM recovery_waits WHERE incident=i.id)
            FROM incidents i JOIN watch_targets t ON t.name=i.target
            CROSS JOIN watcher w WHERE i.id=?1",
            [id],
            |r| Ok(Self {
                target: r.get(0)?,
                production: r.get(1)?,
                started: r.get(2)?,
                recovered: r.get(3)?,
                closed_at: r.get(4)?,
                returns: r.get(5)?,
                at: r.get(6)?,
                stale: r.get(7)?,
                health: r.get(8)?,
                check: r.get(9)?,
                ready: r.get(10)?,
                opened: r.get(11)?,
                waiting: r.get(12)?,
            }),
        )?)
    }

    pub fn failing(&self, now: i64) -> bool {
        self.ready
            && self.closed_at.is_none()
            && self.recovered.is_none()
            && self.health.as_deref() == Some("failing")
            && self
                .at
                .is_some_and(|at| (at..=at.saturating_add(self.stale)).contains(&now))
    }
}

pub(super) struct Row {
    pub state: String,
    pub reason: String,
    pub digest: String,
    pub plan: Option<Plan>,
    pub rule: Option<i64>,
    pub approval: Option<String>,
    pub authority: Option<String>,
    pub history: Option<String>,
    pub started: Option<i64>,
    pub finished: Option<i64>,
    pub deadline: Option<i64>,
    pub returns: u32,
}

impl Row {
    pub fn load(db: &Connection, id: i64) -> Result<Option<Self>> {
        let row = db
            .query_row(
                "SELECT state,reason,digest,plan,rule,approval,authority,history,
                    started,finished,deadline,returns
            FROM recoveries WHERE incident=?1",
                [id],
                |r| {
                    let plan: Option<String> = r.get(3)?;
                    Ok(Self {
                        state: r.get(0)?,
                        reason: r.get(1)?,
                        digest: r.get(2)?,
                        plan: plan.and_then(|s| serde_json::from_str(&s).ok()),
                        rule: r.get(4)?,
                        approval: r.get(5)?,
                        authority: r.get(6)?,
                        history: r.get(7)?,
                        started: r.get(8)?,
                        finished: r.get(9)?,
                        deadline: r.get(10)?,
                        returns: r.get(11)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn authorized(&self, controls: &Controls<'_>, plan: &Plan, now: i64) -> bool {
        self.approval
            .as_deref()
            .and_then(|s| serde_json::from_str::<approval::Grant>(s).ok())
            .is_some_and(|grant| grant.check_plan(plan, controls, now).is_ok())
    }
}

pub(super) fn event(db: &Connection, id: i64, state: &str, reason: &str) -> Result<()> {
    db.execute("DELETE FROM recovery_waits WHERE incident=?1", [id])?;
    ensure!(
        db.execute(
            "UPDATE recoveries SET state=?2,reason=?3 WHERE incident=?1",
            (id, state, reason)
        )? == 1,
        "missing recovery"
    );
    db.execute(
        "INSERT INTO recovery_events(incident,at,state,reason,authority,measurements)
        SELECT incident,unixepoch(),state,r.reason,authority,i.details
        FROM recoveries r JOIN incidents i ON r.incident=i.id WHERE incident=?1",
        [id],
    )?;
    Ok(())
}

pub(super) fn record(
    db: &Connection,
    id: i64,
    plan: &Plan,
    before: &str,
    returns: u32,
) -> Result<()> {
    db.execute(
        "INSERT INTO recoveries(incident,state,reason,plan,digest,history,returns)
        VALUES(?1,'proposed','approval-required',?2,?3,?4,?5)",
        params![
            id,
            serde_json::to_string(plan)?,
            hash(plan)?,
            before,
            returns
        ],
    )?;
    Ok(())
}

pub(super) fn propose(db: &Connection, id: i64, plan: &Plan, reason: &'static str) -> Result<()> {
    db.execute(
        "UPDATE recoveries SET approval=NULL,authority=NULL WHERE incident=?1",
        [id],
    )?;
    event(db, id, "proposed", reason)?;
    history::append(
        db,
        &Entry::service("recovery-proposal", &plan.target, &hash(plan)?, reason),
    )?;
    Ok(())
}

pub(super) fn result(db: &Connection, id: i64, reason: &'static str) -> Result<()> {
    let target: String = db.query_row("SELECT target FROM incidents WHERE id=?1", [id], |r| {
        r.get(0)
    })?;
    // Some refusals happen before a plan exists.
    db.execute(
        "INSERT INTO recoveries(incident,state,reason,digest) VALUES(?1,'stopped',?2,?3)
        ON CONFLICT(incident) DO NOTHING",
        params![id, reason, hash(&(id, &target))?],
    )?;
    let revision: String = db.query_row(
        "UPDATE recoveries SET finished=coalesce(finished,unixepoch())
         WHERE incident=?1 RETURNING digest",
        [id],
        |r| r.get(0),
    )?;
    event(
        db,
        id,
        if reason == "confirmed" {
            "recovered"
        } else {
            "stopped"
        },
        reason,
    )?;
    history::append(
        db,
        &Entry::service("recovery-result", &target, &revision, reason),
    )?;
    Ok(())
}

// The exclusive watcher lease is held on startup and when switching off.
pub(crate) fn retire(db: &Connection, settings: Option<&watch::Settings>) -> Result<()> {
    let rows = db
        .prepare(
            "SELECT incident,target,state FROM recoveries JOIN incidents ON id=incident
        WHERE state IN ('running','proposed','approved','confirming')
           OR (state='recovered' AND json_extract(details,'$.returns')>returns)
        UNION ALL SELECT incident,target,'waiting' FROM recovery_waits JOIN incidents ON id=incident
        WHERE NOT EXISTS(SELECT 1 FROM recoveries r WHERE r.incident=incidents.id)",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, target, state) in rows {
        if state == "recovered" {
            result(db, id, "failed-again")?;
        } else if state == "running" {
            result(db, id, "outcome-unknown")?;
        } else if settings.and_then(|s| s.recovery(&target)).is_none() {
            result(db, id, "incident-closed")?;
        }
    }
    Ok(())
}

pub(super) fn status(db: &Connection, controls: &Controls<'_>) -> Result<Value> {
    if crate::store::schema_version(db)? < crate::store::RECOVERY_VERSION {
        return Ok(json!({"rules":[],"recoveries":[]}));
    }
    let now = clock(db)?;
    let rules = db
        .prepare("SELECT id FROM recovery_rules ORDER BY id DESC")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .map(|id| Ok(rules::Rule::load(db, id?)?.view(controls, now)))
        .collect::<Result<Vec<_>>>()?;
    let recoveries = db
        .prepare(
            "SELECT incident,target,state,r.reason,digest FROM recoveries r
         JOIN incidents ON id=incident ORDER BY incident DESC",
        )?
        .query_map([], |r| {
            Ok(json!({
                "incident":r.get::<_,i64>(0)?, "target":r.get::<_,String>(1)?,
                "state":r.get::<_,String>(2)?, "reason":r.get::<_,String>(3)?,
                "digest":r.get::<_,String>(4)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let waiting = db
        .prepare(
            "SELECT incident,target,deadline FROM recovery_waits
        JOIN incidents ON id=incident ORDER BY incident",
        )?
        .query_map([], |r| {
            Ok(json!({
                "incident":r.get::<_,i64>(0)?, "target":r.get::<_,String>(1)?,
                "lease":"orcargo", "deadline":r.get::<_,i64>(2)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"rules":rules,"recoveries":recoveries,"waiting":waiting}))
}

pub(super) fn show(db: &Connection, controls: &Controls<'_>, id: i64) -> Result<Value> {
    let tx = db.unchecked_transaction()?;
    let row = Row::load(&tx, id)?.context("no recovery for this incident")?;
    let now = clock(&tx)?;
    let events = tx
        .prepare(
            "SELECT id,at,state,reason,authority FROM recovery_events
         WHERE incident=?1 ORDER BY id",
        )?
        .query_map([id], |r| {
            let reason: String = r.get(3)?;
            Ok(json!({
                "id":r.get::<_,i64>(0)?, "at":r.get::<_,i64>(1)?,
                "state":r.get::<_,String>(2)?, "reason":reason, "message":super::message(&reason),
                "authority":r.get::<_,Option<String>>(4)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (target, production): (String, bool) = tx.query_row(
        "SELECT target,production FROM incidents WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let verified = row.plan.as_ref().is_some_and(|p| {
        p.incident == id
            && p.target == target
            && (!production || p.production)
            && hash(p).is_ok_and(|v| v == row.digest)
            && controls
                .target(&p.target)
                .is_ok_and(|(t, _)| t.binding().is_ok_and(|v| v == p.configuration))
            && row.rule.map_or_else(
                || row.authorized(controls, p, now),
                |rule| rules::Rule::load(&tx, rule).is_ok_and(|r| r.applies(controls, p, now)),
            )
    });
    let next = if row.state == "proposed" {
        format!(
            "metaphor-factory recovery approve {id} --plan {} --operator NAME",
            row.digest
        )
    } else {
        format!("metaphor-factory watch show {id}")
    };
    Ok(json!({
        "incident":id,"target":target,"state":row.state,"reason":row.reason,"message":super::message(&row.reason),
        "plan":row.plan,"digest":row.digest,"authority":row.authority,
        "verified":verified,"used":row.started.is_some(),"started":row.started,
        "finished":row.finished,"deadline":row.deadline,"events":events,"next":next
    }))
}
