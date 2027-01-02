use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::causes::{self, Facts};
use super::{Monitor, Reading, follow::Work, now, probe, safety, state::State};
use crate::store::{LocalLease, Store, WATCH_VERSION, schema_version};

fn write(db: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(db, TransactionBehavior::Immediate)
}

fn close(db: &Connection, name: &str, reason: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE incidents SET closed_at=unixepoch(),reason=?2,
        details=json_set(details,'$.recovered_at',NULL),finished=0 WHERE target=?1 AND closed_at IS NULL",(name,reason))?;

    Ok(())
}

fn names(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT name FROM watch_targets")?
        .query_map([], |r| r.get(0))?
        .collect()
}

fn gap(db: &Connection, at: i64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO watch_gaps(started,ended) SELECT beat,?1 FROM watcher
        WHERE off_at IS NULL AND ?1>beat+stale_after
        ON CONFLICT(started) DO UPDATE SET ended=max(ended,excluded.ended)",
        [at],
    )?;
    Ok(())
}

impl Monitor {
    pub(super) fn start(&self, store: &Store) -> Result<(i64, i64)> {
        let tx = write(&store.connection)?;
        let at = now();
        let stale = self
            .timing(
                self.settings
                    .targets
                    .values()
                    .next()
                    .context("no watch targets")?,
            )
            .stale;
        gap(&tx, at)?;
        for name in names(&tx)? {
            if !self.settings.targets.contains_key(&name) {
                close(&tx, &name, "target removed, recovery was not measured")?;
                tx.execute("DELETE FROM watch_targets WHERE name=?1", [name])?;
            }
        }
        for name in self.settings.targets.keys() {
            tx.execute(
                "INSERT INTO watch_targets(name,production,state) VALUES(?1,?2,?3)
                ON CONFLICT(name) DO UPDATE SET production=excluded.production",
                params![
                    name,
                    self.deployments[name].production(),
                    serde_json::to_string(&State::default())?
                ],
            )?;
        }
        crate::recovery::retire(&tx, Some(&self.settings))?;
        let session = tx.query_row(
            "INSERT INTO watcher(singleton,session,started,beat,stale_after) VALUES(1,1,?1,?1,?2)
            ON CONFLICT(singleton) DO UPDATE SET session=session+1,started=?1,
            beat=CASE WHEN ready=0 AND off_at IS NULL THEN beat ELSE ?1 END,
            stale_after=?2,ready=0,off_at=NULL,reason=NULL RETURNING session",
            (at, stale),
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok((session, stale))
    }

    pub(super) fn save(
        &self,
        store: &Store,
        readings: &BTreeMap<&str, Reading>,
        at: i64,
    ) -> Result<bool> {
        let tx = write(&store.connection)?;
        gap(&tx, at)?;
        let mut changed = false;
        for (&name, reading) in readings {
            let rule = &self.settings.targets[name];
            let encoded: String = tx.query_row(
                "SELECT state FROM watch_targets WHERE name=?1",
                [name],
                |r| r.get(0),
            )?;
            let mut state: State = serde_json::from_str(&encoded)?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT details FROM incidents WHERE target=?1 AND closed_at IS NULL",
                    [name],
                    |r| r.get(0),
                )
                .optional()?;
            state.incident = existing.as_deref().map(serde_json::from_str).transpose()?;
            let blind = state.blind_since;
            let returns = state.incident.as_ref().map_or(0, |issue| issue.returns);
            let closed = state.observe(at, reading, self.timing(rule));
            if rule.hotfix.is_some()
                && let Some(issue) = &mut state.incident
                && issue.returns > returns
            {
                issue.last_return_at = Some(at);
            }
            state.check_failed = rule
                .recovery
                .as_ref()
                .map(|_| reading.failures.keys().any(|s| s.starts_with("check:")));
            changed |= blind != state.blind_since || closed.is_some();
            let end = closed.as_ref().map(|_| at);
            if let Some(issue) = closed.or_else(|| state.incident.take()) {
                let details = serde_json::to_string(&issue)?;
                if existing.is_some() {
                    tx.execute("UPDATE incidents SET details=?2,closed_at=?3 WHERE target=?1 AND closed_at IS NULL",
                        params![name,details,end])?;
                } else {
                    let deployment = probe::last(store.state_dir()?, name)
                        .unwrap_or_else(|_| json!("receipt unavailable"));
                    tx.execute(
                        "INSERT INTO incidents(target,production,tracker,details,deployment,marker)
                        VALUES(?1,?2,?3,?4,?5,'factorywatch'||lower(hex(randomblob(16))))",
                        params![
                            name,
                            self.deployments[name].production(),
                            rule.tracker,
                            details,
                            deployment.to_string()
                        ],
                    )?;
                    changed = true;
                }
            }
            tx.execute(
                "UPDATE watch_targets SET state=?2 WHERE name=?1",
                (name, serde_json::to_string(&state)?),
            )?;
        }
        tx.execute(
            "DELETE FROM watch_evidence WHERE incident IN
            (SELECT id FROM incidents WHERE closed_at<=?1-86400*?2)",
            (at, self.retention_days),
        )?;
        tx.execute("UPDATE watcher SET ready=1,beat=unixepoch()", [])?;
        tx.commit()?;
        Ok(changed)
    }
}

impl Store {
    pub(super) fn watch_lock(&self) -> Result<LocalLease> {
        LocalLease::open(&self.state_dir()?.join("watch.lock"))
            .context("watcher already running or lock unavailable")
    }

    /// # Errors
    /// Requires an operator terminal and an idle watcher.
    pub fn watch_off(&self, reason: &str) -> Result<()> {
        safety::require_operator()?;
        ensure!(
            !reason.trim().is_empty()
                && reason.len() <= 512
                && !reason.chars().any(char::is_control),
            "expected one short reason"
        );
        crate::secret_scan::Scanner::default().check("watch off", reason)?;
        self.switch_off(reason)
    }

    pub(super) fn switch_off(&self, reason: &str) -> Result<()> {
        let _lease = self.watch_lock()?;
        let tx = write(&self.connection)?;
        gap(&tx, now())?;
        ensure!(
            tx.execute(
                "UPDATE watcher SET off_at=unixepoch(),reason=?1 WHERE off_at IS NULL",
                [reason]
            )? == 1,
            "watcher never started or already off"
        );
        for name in names(&tx)? {
            close(&tx, &name, "watch off, recovery was not measured")?;
            tx.execute("UPDATE watch_targets SET state=json_set(?2,'$.at',json_extract(state,'$.at')) WHERE name=?1",
                (name,serde_json::to_string(&State::default())?))?;
        }
        crate::recovery::retire(&tx, None)?;
        crate::history::watch_off(&tx, reason)?;
        tx.commit()?;
        Ok(())
    }

    /// # Errors
    /// Returns an error for unreadable watcher metadata or lease.
    pub fn watch_summary(&self) -> Result<Option<Value>> {
        let db = &self.connection;
        if schema_version(db)? < WATCH_VERSION {
            return Ok(None);
        }
        let row = db
            .query_row(
                "SELECT started,beat,stale_after,off_at,reason FROM watcher",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((started, beat, patience, off, reason)) = row else {
            return Ok(None);
        };
        let state = if off.is_some() {
            "off"
        } else if now() <= beat + patience
            && Self::lease_active(&self.state_dir()?.join("watch.lock"))?
        {
            "watching"
        } else {
            "stopped"
        };
        Ok(Some(
            json!({"state":state,"started":started,"beat":beat,"stale_after":patience,"off_at":off,"reason":reason}),
        ))
    }

    /// # Errors
    /// Returns an error for missing incidents or unreadable records.
    pub fn watch_show(&self, id: i64, evidence: bool) -> Result<Value> {
        let db = self.connection.unchecked_transaction()?;
        let mut item = incident(&db, id, true)?;
        if let Some(fix) = self
            .active_hotfixes()?
            .into_iter()
            .find(|fix| fix["incident"] == id)
        {
            item["hotfix"] = fix;
        }
        if evidence {
            item["evidence"] = json!(super::follow::excerpts(&db, id)?);
        }
        Ok(item)
    }

    /// # Errors
    /// Returns an error when readings, delivery metadata or the lease cannot be read.
    pub fn watch_status(&self) -> Result<Value> {
        let db = self.connection.unchecked_transaction()?;
        let Some(mut report) = self.watch_summary()? else {
            return Ok(json!({"state":"never started","ok":false}));
        };
        let live = report["state"] == "watching"
            && db.query_row("SELECT ready FROM watcher", [], |r| r.get::<_, bool>(0))?;
        let mut ok = live;
        let mut targets = serde_json::Map::new();
        for name in names(&db)? {
            let raw: String = db.query_row(
                "SELECT state FROM watch_targets WHERE name=?1",
                [&name],
                |r| r.get(0),
            )?;
            let state: State = serde_json::from_str(&raw)?;
            let health = state
                .health
                .filter(|_| live)
                .unwrap_or(super::state::Health::Unknown);
            ok &= health == super::state::Health::Healthy;
            targets.insert(
                name,
                json!({"health":health,"at":state.at,"blind_since":state.blind_since}),
            );
        }
        let mut incidents = Vec::new();
        let mut pending = Vec::new();
        for id in db
            .prepare("SELECT id FROM incidents WHERE closed_at IS NULL OR finished=0 ORDER BY id")?
            .query_map([], |r| r.get::<_, i64>(0))?
        {
            let item = incident(&db, id?, false)?;
            if item["state"] == "closed" {
                pending.push(item);
            } else {
                incidents.push(item);
            }
        }
        let gaps = db
            .prepare("SELECT started,ended FROM watch_gaps ORDER BY id DESC LIMIT 10")?
            .query_map([], |r| {
                Ok(json!({"started":r.get::<_,i64>(0)?,"ended":r.get::<_,i64>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let notices=db.prepare("SELECT fact,state,attempts FROM notices WHERE closed_at IS NULL AND state NOT IN ('sent','reminded')
            AND kind IN ('incident','incident_closed','watch_blind','watch_stopped','recovery_proposed','recovery_stopped','hotfix_approval','hotfix_owner','hotfix_main')")?
            .query_map([],|r|Ok(json!({"fact":r.get::<_,String>(0)?,"state":r.get::<_,String>(1)?,"attempts":r.get::<_,u32>(2)?})))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        report["ok"] = json!(ok && !targets.is_empty() && incidents.is_empty());
        report["targets"] = Value::Object(targets);
        report["incidents"] = json!(incidents);
        report["pending"] = json!(pending);
        report["gaps"] = json!(gaps);
        report["undelivered"] = json!(notices);
        Ok(report)
    }
}

fn incident(db: &Connection, id: i64, full: bool) -> Result<Value> {
    let (target, details, deployment, closed, reason, raw) = db.query_row(
        "SELECT target,details,deployment,closed_at,reason,work FROM incidents WHERE id=?1",
        [id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
            ))
        },
    )?;
    let saved: Value = serde_json::from_str(&raw)?;
    let mut item = Value::Object(serde_json::from_str(&details)?);
    let receipt: Value = serde_json::from_str(&deployment)?;
    let version = schema_version(db)?;
    if full {
        let actions = crate::recovery::action_records(db, version, Some(id))?;
        let key = id.to_string();
        item["causes"] = causes::list(&Facts {
            details: &item,
            deployment: &receipt,
            work: &saved,
            recovery: &actions["steps"][&key],
            hotfix: &actions["fixes"][&key],
        });
        item["deployment"] = receipt;
    }
    if let Some(fields) = item.as_object_mut() {
        fields.remove("checks");
        if !full {
            fields.remove("causes");
        }
    }
    if version >= crate::store::RECOVERY_VERSION
        && let Some(summary) = db
            .query_row(
                "SELECT state,reason,digest FROM recoveries WHERE incident=?1",
                [id],
                |r| {
                    Ok(json!({
                        "state":r.get::<_,String>(0)?,"reason":r.get::<_,String>(1)?,
                        "digest":r.get::<_,String>(2)?
                    }))
                },
            )
            .optional()?
    {
        item["recovery"] = summary;
    }
    item["id"] = json!(id);
    item["target"] = json!(target);
    item["closed_at"] = json!(closed);
    item["reason"] = json!(reason);
    item["state"] = json!(if closed.is_some() {
        "closed"
    } else if item["recovered_at"].is_number() {
        "settling"
    } else {
        "open"
    });
    let work: Work = serde_json::from_value(saved)?;
    item["ticket"] = json!(work.ticket);
    item["explanation_state"] = if work.status.is_empty() {
        json!("pending")
    } else {
        json!(work.status)
    };
    item["failure"] = json!(work.failure);
    item["evidence_error"] = json!(work.evidence_error);
    item["tries"] = json!(work.tries);
    item["run"] = json!(work.run);
    if full {
        item["explanation"] = json!(work.explanation);
        if work.explanation.is_some() {
            item["warning"] = json!(super::explain::WARNING);
        }
    }
    Ok(item)
}
