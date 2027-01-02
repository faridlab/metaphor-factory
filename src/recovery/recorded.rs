//! Recorded operational facts. Do not start a worker or read private evidence.
use super::{Controls, Plan, Store, approval, clock, hash, message, rules};
use crate::watch::causes::{self, Facts};
use crate::{
    notify::facts::{self, Kind},
    store::{HOTFIX_VERSION, RECOVERY_VERSION, WATCH_VERSION, schema_version},
};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{Value, json};

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_default()
}

fn incident_kind(value: &str) -> Option<Kind> {
    Some(match value {
        "incident" => Kind::Incident(false),
        "incident_closed" => Kind::IncidentClosed(false),
        "recovery_proposed" => Kind::Proposed(false),
        "recovery_stopped" => Kind::Stopped(false),
        "hotfix_approval" => Kind::Hotfix(false, "hotfix_approval"),
        "hotfix_main" => Kind::Hotfix(false, "hotfix_main"),
        "hotfix_owner" => Kind::Hotfix(false, "hotfix_owner"),
        _ => return None,
    })
}

fn notices(db: &Connection) -> Result<Value> {
    let mut result = json!({});
    let mut query = db.prepare(
        "SELECT fact,kind,state,attempts,created_at,sent_at FROM notices ORDER BY id DESC",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let fact: String = row.get(0)?;
        let Some(id) = fact.split(':').nth(1) else {
            continue;
        };
        let kind: String = row.get(1)?;
        let Some(code) = incident_kind(&kind) else {
            continue;
        };
        let entry = &mut result[id];
        if entry.is_null() {
            *entry = json!([]);
        }
        if let Some(list) = entry.as_array_mut() {
            list.push(json!({"kind":kind,"sentence":code.sentence(),"state":row.get::<_,String>(2)?,
            "attempts":row.get::<_,u32>(3)?,"created":row.get::<_,i64>(4)?,"sent":row.get::<_,Option<i64>>(5)?}));
        }
    }
    Ok(result)
}

fn fixes(db: &Connection, incident: Option<i64>) -> Result<Value> {
    let mut result = json!({});
    let mut query = db.prepare(
        "WITH latest AS (SELECT incident,max(run) root FROM hotfixes WHERE ?1 IS NULL OR incident=?1 GROUP BY incident),
    runs_now AS (SELECT root,max(id) id FROM hotfix_runs GROUP BY root)
    SELECT h.incident,r.id,r.tracker,r.issue,h.followup,e.stage,e.at,
    CASE WHEN e.stage='deploying' THEN (
      SELECT CASE WHEN json_valid(g.statement) THEN CAST(json_extract(g.statement,'$.proof.details.method') AS TEXT) END
      FROM hotfix_grants g WHERE g.run=h.run AND g.statement IS NOT NULL
      AND CASE WHEN json_valid(g.statement) THEN json_extract(g.statement,'$.approval.at_ms')/1000<=e.at END
      ORDER BY g.id DESC LIMIT 1) END,
    h.cancelled IS NULL AND h.completed IS NULL, instr(e.reason,?2)=1
    FROM hotfixes h JOIN latest l ON h.run=l.root JOIN runs_now x ON x.root=h.run
    JOIN runs r ON r.id=x.id LEFT JOIN hotfix_events e ON e.run=h.run ORDER BY e.id DESC",
    )?;
    let mut rows = query.query((incident, crate::hotfix::stage::EARLY))?;
    while let Some(row) = rows.next()? {
        let item = &mut result[row.get::<_, i64>(0)?.to_string()];
        if item.is_null() {
            *item = json!({"run":row.get::<_,i64>(1)?,"tracker":row.get::<_,String>(2)?,"issue":row.get::<_,u32>(3)?,
        "followup":row.get::<_,Option<String>>(4)?,"active":row.get::<_,bool>(8)?,"events":[]});
        }
        if let Some(stage) = row.get::<_, Option<String>>(5)?
            && let Some(events) = item["events"].as_array_mut()
        {
            let method = match row.get::<_, Option<String>>(7)?.as_deref() {
                Some("touch-id") => Some("Touch ID"),
                Some("terminal") => Some("Typed confirmation"),
                _ => None,
            };
            events.push(json!({"stage":stage,"at":row.get::<_,i64>(6)?,"method":method,"early":row.get::<_,bool>(9)?}));
        }
    }
    Ok(result)
}

fn steps(db: &Connection, incident: Option<i64>) -> Result<Value> {
    let mut result = json!({});
    let mut query=db.prepare("WITH times AS (SELECT incident,max(at) FILTER(WHERE state='proposed') prepared,
    max(at) FILTER(WHERE state='approved') approved,max(at) outcome_at FROM recovery_events WHERE ?1 IS NULL OR incident=?1 GROUP BY incident)
    SELECT r.incident,r.state,r.reason,r.digest,r.plan,r.rule,r.approval,r.started,r.finished,t.prepared,t.approved,i.target,i.production,r.deadline,r.returns,t.outcome_at
    FROM recoveries r JOIN incidents i ON i.id=r.incident LEFT JOIN times t ON t.incident=r.incident
    WHERE ?1 IS NULL OR r.incident=?1")?;
    let mut rows = query.query([incident])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let reason: String = r.get(2)?;
        let digest: String = r.get(3)?;
        let raw: Option<String> = r.get(4)?;
        let target: String = r.get(11)?;
        let production: bool = r.get(12)?;
        let plan = raw
            .as_deref()
            .and_then(|v| serde_json::from_str::<Plan>(v).ok())
            .filter(|p| {
                p.incident == id
                    && p.target == target
                    && (!production || p.production)
                    && hash(p).is_ok_and(|s| s == digest)
            });
        let rule: Option<i64> = r.get(5)?;
        let grant: Option<String> = r.get(6)?;
        let authority = if rule.is_some() {
            Some("standing_rule")
        } else if grant.is_some() {
            Some("approval")
        } else {
            None
        };
        let signed = grant
            .as_deref()
            .and_then(|s| parse(s)["signed_at"].as_i64());
        let approved = if grant.is_some() {
            signed.or(r.get::<_, Option<i64>>(10)?)
        } else {
            None
        };
        let known = super::reasons::TABLE
            .iter()
            .any(|&(code, _)| code == reason);
        result[id.to_string()] = json!({"state":r.get::<_,String>(1)?,"reason":if known{reason.as_str()}else{"unknown"},
        "message":message(&reason),"digest":digest,"damaged":raw.is_some() && plan.is_none(),"plan":plan,
        "authority":authority,"started":r.get::<_,Option<i64>>(7)?,"finished":r.get::<_,Option<i64>>(8)?,
        "deadline":r.get::<_,Option<i64>>(13)?,"returns":r.get::<_,i64>(14)?,"outcome_at":r.get::<_,Option<i64>>(15)?,
        "prepared":r.get::<_,Option<i64>>(9)?,"approved":approved});
    }
    Ok(result)
}

pub(crate) fn action_records(
    db: &Connection,
    version: u32,
    incident: Option<i64>,
) -> Result<Value> {
    let mut data = json!({});
    if version >= RECOVERY_VERSION {
        data["steps"] = steps(db, incident)?;
    }
    if version >= HOTFIX_VERSION {
        data["fixes"] = fixes(db, incident)?;
    }
    Ok(data)
}

fn incidents(db: &Connection, data: &Value, scope: Option<&str>) -> Result<Vec<Value>> {
    let mut query=db.prepare("WITH recent AS (SELECT *,row_number() OVER(PARTITION BY closed_at IS NULL ORDER BY
    coalesce(closed_at,CASE WHEN json_valid(details) THEN json_extract(details,'$.opened_at') END) DESC,id DESC) pos,
    count(*) OVER(PARTITION BY closed_at IS NULL) total FROM incidents
    WHERE (closed_at IS NULL OR closed_at>=unixepoch('now','-7 days'))
    AND (?1 IS NULL OR target IN (SELECT value FROM json_each(?1))))
    SELECT id,target,production,details,work,closed_at,reason,total,deployment FROM recent WHERE pos<=100 ORDER BY pos")?;
    let rows = query.query_map([scope], |r| {
        let id = r.get::<_, i64>(0)?;
        let key = id.to_string();
        let details = parse(&r.get::<_, String>(3)?);
        let work = parse(&r.get::<_, String>(4)?);
        let causes = causes::list(&Facts {
            details: &details,
            work: &work,
            deployment: &parse(&r.get::<_, String>(8)?),
            recovery: &data["steps"][&key],
            hotfix: &data["fixes"][&key],
        });
        Ok(
            json!({"id":id,"target":r.get::<_,String>(1)?,"production":r.get::<_,bool>(2)?,
            "details":details,"work":work,"closed":r.get::<_,Option<i64>>(5)?,"causes":causes,
            "reason":r.get::<_,Option<String>>(6)?,"total":r.get::<_,u32>(7)?}),
        )
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Store {
    /// Limit service readings and incident totals to the selected targets.
    ///
    /// # Errors
    /// Returns an error if the watcher history cannot be read.
    pub fn production_records(
        &self,
        controls: &Controls<'_>,
        targets_in_scope: Option<&[&str]>,
    ) -> Result<Value> {
        let db = self.connection.unchecked_transaction()?;
        let version = schema_version(&db)?;
        if version < WATCH_VERSION {
            return Ok(Value::Null);
        }
        let now = clock(&db)?;
        let summary = self.watch_summary()?;
        let ready: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM watcher WHERE ready)",
            [],
            |r| r.get(0),
        )?;
        let scope = targets_in_scope.map(serde_json::to_string).transpose()?;
        let mut targets = json!({});
        let mut query =
            db.prepare("SELECT name,production,state FROM watch_targets WHERE ?1 IS NULL OR name IN (SELECT value FROM json_each(?1)) ORDER BY name")?;
        let mut rows = query.query([scope.as_deref()])?;
        while let Some(r) = rows.next()? {
            let name: String = r.get(0)?;
            targets[&name] = json!({"production":r.get::<_,bool>(1)?,"state":crate::watch::saved_reading(&r.get::<_,String>(2)?)});
        }
        let gaps=db.prepare("SELECT started,ended,count(*) OVER() FROM watch_gaps ORDER BY started DESC LIMIT 100")?
        .query_map([],|r|Ok([r.get::<_,i64>(0)?,r.get(1)?,r.get(2)?]))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut data = action_records(&db, version, None)?;
        data["incidents"] = json!(incidents(&db, &data, scope.as_deref())?);
        data["notices"] = notices(&db)?;
        data["spaces"] = self.saved_spaces(version)?;
        data["summary"] = json!(summary);
        data["ready"] = json!(ready);
        data["now"] = json!(now);
        data["targets"] = targets;
        data["gaps"] = json!(gaps);
        if version >= RECOVERY_VERSION {
            for name in controls.deployments.keys() {
                if let Ok(Some(rule)) = rules::Rule::active(&db, name) {
                    let view = rule.view(controls, now);
                    if view["applies"] == true {
                        data["rules"][name] = view["expires"].clone();
                    }
                }
            }
        }
        Ok(data)
    }

    /// # Errors
    /// Returns an error if pending service decisions cannot be read.
    pub fn service_decisions(&self, controls: &Controls<'_>) -> Result<Vec<Value>> {
        let db = &self.connection;
        let version = schema_version(db)?;
        let mut items = Vec::new();
        if version < WATCH_VERSION {
            return Ok(items);
        }
        if let Some((beat, true)) = facts::heartbeat(db, clock(db)?)? {
            let busy = Self::lease_active(&self.state_dir()?.join("watch.lock")).unwrap_or(true);
            items.push(json!({"kind":"watcher_stopped","at":beat,"busy":busy}));
        }
        if version < RECOVERY_VERSION {
            return Ok(items);
        }
        let offline = self
            .watch_summary()?
            .is_none_or(|s| s["state"] != "watching");
        let mut query=db.prepare("SELECT i.id,i.target,i.production,r.digest,
        (SELECT max(at) FROM recovery_events WHERE incident=i.id AND state='proposed')
        FROM incidents i JOIN recoveries r ON r.incident=i.id WHERE r.state='proposed' AND r.started IS NULL
        AND i.closed_at IS NULL AND CASE WHEN json_valid(i.details) THEN json_extract(i.details,'$.recovered_at') IS NULL ELSE 0 END")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let digest: String = row.get(3)?;
            let proposal = approval::proposal(self, controls, id, &digest);
            let changed = matches!(
                proposal
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<super::Refused>()),
                Some(super::Refused::Evidence("plan changed"))
            );
            let production = row.get::<_, bool>(2)?
                || controls
                    .deployments
                    .get(&name)
                    .is_some_and(super::Target::production);
            let fix = version >= HOTFIX_VERSION
                && controls.watch.is_some_and(|w| w.hotfix(&name).is_some())
                && crate::hotfix::can_start(self, id);
            items.push(
                json!({"kind":"recovery_approval","incident":id,"name":name,"production":production,
            "offline":offline,"changed":changed,"digest":proposal.is_ok().then_some(digest),"fix":fix,"at":row.get::<_,Option<i64>>(4)?}),
            );
        }
        Ok(items)
    }
}
