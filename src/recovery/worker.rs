use super::{
    Controls, Entry, Observation, Plan, Result, Row, Settings, Step, Store, Target, clock,
    database, ensure, hash, history, rules, safety, watch,
};
use crate::workflow::weekly::deploy::recovery::Locked;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{thread, time::Duration};

pub(crate) fn spawn(
    monitor: &Arc<watch::Monitor>,
    cancel: &Arc<AtomicBool>,
) -> Result<Option<thread::JoinHandle<()>>> {
    if !monitor
        .deployments
        .keys()
        .any(|name| monitor.settings.recovery(name).is_some())
    {
        return Ok(None);
    }
    let config = Arc::clone(monitor);
    let stop = Arc::clone(cancel);
    let store = Store::open_for_write(&config.database)?;
    Ok(Some(
        thread::Builder::new()
            .name("watch-recovery".into())
            .spawn(move || {
                let worker = Worker {
                    store: &store,
                    cancel: &stop,
                    controls: Controls {
                        deployments: &config.deployments,
                        watch: Some(&config.settings),
                        approval: config.approval.as_ref(),
                    },
                };
                while !stop.load(Ordering::Relaxed) {
                    if worker.pass(&config.watchdog).is_err() {
                        eprintln!("Could not record service recovery. Retrying.");
                    }
                    thread::park_timeout(Duration::from_secs(1));
                }
            })?,
    ))
}

pub(super) struct Worker<'a> {
    pub store: &'a Store,
    pub cancel: &'a AtomicBool,
    pub controls: Controls<'a>,
}

fn guarded<T>(
    decision: std::result::Result<T, &'static str>,
) -> std::result::Result<T, &'static str> {
    safety::check().map_err(|_| "emergency-stop")?;
    decision
}

impl Worker<'_> {
    pub fn pass(&self, watchdog: &safety::Watchdog) -> Result<()> {
        let _scope = safety::enter(self.store.state_dir()?, watchdog, None);
        let db = &self.store.connection;
        let ids = db
            .prepare(
                "SELECT i.id,i.target FROM incidents i LEFT JOIN recoveries r ON i.id=r.incident
            WHERE (i.closed_at IS NULL AND r.state IS NULL)
            OR EXISTS(SELECT 1 FROM recovery_waits WHERE incident=i.id)
            OR (r.state='recovered' AND json_extract(i.details,'$.returns')>r.returns)
            OR r.state IN ('approved','running','confirming','proposed') ORDER BY i.id",
            )?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, name) in ids {
            if self.cancel.load(Ordering::Relaxed) {
                break;
            }
            if let Ok((target, settings)) = self.controls.target(&name)
                && self.visit(id, target, settings).is_err()
            {
                eprintln!("Could not check recovery for incident {id}. Retrying.");
            }
        }
        Ok(())
    }

    fn stop(&self, id: i64, reason: &'static str) -> Result<()> {
        let tx = history::immediate(&self.store.connection)?;
        // A first observation may have raced the closing comment.
        if tx.query_row(
            "SELECT closed_at IS NULL OR EXISTS(SELECT 1 FROM recoveries WHERE incident=?1)
            OR EXISTS(SELECT 1 FROM recovery_waits WHERE incident=?1) FROM incidents WHERE id=?1",
            [id],
            |r| r.get::<_, bool>(0),
        )? {
            database::result(&tx, id, reason)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn visit(&self, id: i64, target: &Target, settings: &Settings) -> Result<()> {
        let db = &self.store.connection;
        let row = Row::load(db, id)?;
        let seen = Observation::load(db, id)?;
        let now = clock(db)?;
        if row.as_ref().is_some_and(|r| r.state == "running") {
            return self.stop(id, "outcome-unknown");
        }
        if safety::check().is_err()
            && (row.is_some() || seen.recovered.is_none() || seen.waiting.is_some())
        {
            return self.stop(id, "emergency-stop");
        }
        if row
            .as_ref()
            .is_none_or(|r| matches!(r.state.as_str(), "approved" | "proposed"))
        {
            if seen.recovered.is_some() && (row.is_some() || seen.waiting.is_some()) {
                return self.stop(id, "recovered-first");
            }
            if seen.closed_at.is_some() {
                return self.stop(id, "incident-closed");
            }
            // The stage may already have ended when the worker first sees this incident.
            if db.query_row(
                "SELECT json_extract(deployment,'$.state') IS 'staged' FROM incidents WHERE id=?1",
                [id],
                |r| r.get::<_, bool>(0),
            )? {
                return self.stop(id, "rollout-stage");
            }
            if seen.failing(now) && !target.current_config() {
                return self.stop(id, "configuration-changed");
            }
        }
        if let Some(saved) = &row {
            match saved.state.as_str() {
                "recovered" if seen.returns > saved.returns => {
                    return self.stop(id, "failed-again");
                }
                "stopped" | "recovered" => return Ok(()),
                "confirming" => return self.confirm(id, target, saved, &seen, now),
                "approved" => {
                    let Some(plan) = &saved.plan else {
                        return self.stop(id, "changed");
                    };
                    if !saved.authorized(&self.controls, plan, now) {
                        let tx = history::immediate(db)?;
                        database::propose(&tx, id, plan, "approval-expired")?;
                        tx.commit()?;
                        return Ok(());
                    }
                }
                "proposed" => {
                    let Some(plan) = &saved.plan else {
                        return self.stop(id, "changed");
                    };
                    if seen.production || rules::automatic(db, &self.controls, plan, now)?.is_none()
                    {
                        if seen.waiting.is_some() {
                            db.execute("DELETE FROM recovery_waits WHERE incident=?1", [id])?;
                        }
                        return Ok(());
                    }
                }
                _ => return self.stop(id, "changed"),
            }
        }
        self.attempt(id, target, settings, &seen, row.as_ref(), now)
    }

    fn attempt(
        &self,
        id: i64,
        target: &Target,
        settings: &Settings,
        seen: &Observation,
        row: Option<&Row>,
        now: i64,
    ) -> Result<()> {
        let deadline = seen.opened.saturating_add(i64::from(settings.confirm));
        if seen.waiting.is_some_and(|end| now >= end.min(deadline)) {
            return self.stop(id, "orcargo-busy");
        }
        if !seen.failing(now) || self.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let locked = match Locked::open(self.store, &seen.target, target) {
            Ok(lock) => lock,
            Err("orcargo-busy") if now < deadline => {
                // Locked::open has already dropped the target lease.
                self.store.connection.execute(
                    "INSERT OR IGNORE INTO recovery_waits(incident,deadline)
                    SELECT id,?2 FROM incidents WHERE id=?1 AND closed_at IS NULL",
                    (id, deadline),
                )?;
                return Ok(());
            }
            Err(reason) => return self.stop(id, reason),
        };
        let (plan, before) = match guarded(locked.plan(
            id,
            seen.production,
            seen.started,
            settings.after_release,
            seen.check,
        )) {
            Ok(pair) => pair,
            Err(reason) => return self.stop(id, reason),
        };
        if !self.begin(&plan, &before, row, seen)? {
            return Ok(());
        }
        let outcome = if self.cancel.load(Ordering::Relaxed) {
            Err("watch-stopped")
        } else {
            guarded(locked.perform(&plan, &before, self.cancel))
        };
        self.finish(&plan, outcome, settings)
    }

    fn begin(
        &self,
        plan: &Plan,
        before: &str,
        expected: Option<&Row>,
        seen: &Observation,
    ) -> Result<bool> {
        let id = plan.incident;
        let tx = history::immediate(&self.store.connection)?;
        let saved = Row::load(&tx, id)?;
        let current = Observation::load(&tx, id)?;
        let now = clock(&tx)?;
        if self.cancel.load(Ordering::Relaxed)
            || !current.failing(now)
            || saved.as_ref().map(|r| &r.state) != expected.map(|r| &r.state)
            || current.started != seen.started
            || current.returns != seen.returns
            || plan.target != current.target
            || current.production && !plan.production
            || plan.step == Step::Restart && !current.check
        {
            return Ok(false);
        }
        let revision = hash(plan)?;
        if let Some(row) = &saved {
            if row.started.is_some()
                || row.digest != revision
                || row.plan.as_ref() != Some(plan)
                || row.history.as_deref() != Some(before)
            {
                database::result(&tx, id, "changed")?;
                tx.commit()?;
                return Ok(false);
            }
        } else {
            database::record(&tx, id, plan, before, current.returns)?;
        }
        if let Some(row) = saved.as_ref().filter(|r| r.state == "approved") {
            if !row.authorized(&self.controls, plan, now) {
                database::propose(&tx, id, plan, "approval-expired")?;
                tx.commit()?;
                return Ok(false);
            }
        } else if let Some((rule, authority)) = rules::automatic(&tx, &self.controls, plan, now)? {
            tx.execute(
                "UPDATE recoveries SET rule=?2,authority=?3 WHERE incident=?1",
                (id, rule, authority),
            )?;
        } else {
            if saved.is_none() {
                database::propose(&tx, id, plan, "approval-required")?;
            }
            tx.commit()?;
            return Ok(false);
        }
        if safety::check().is_err() {
            database::result(&tx, id, "emergency-stop")?;
            tx.commit()?;
            return Ok(false);
        }
        ensure!(
            tx.execute(
                "UPDATE recoveries SET started=unixepoch(),returns=?2
             WHERE incident=?1 AND started IS NULL",
                (id, current.returns),
            )? == 1,
            "already started"
        );
        database::event(&tx, id, "running", "started")?;
        history::append(
            &tx,
            &Entry::service(plan.step.action(), &plan.target, &revision, "requested")
                .decision("started"),
        )?;
        tx.commit()?;
        Ok(true)
    }

    fn finish(
        &self,
        plan: &Plan,
        outcome: std::result::Result<String, &'static str>,
        settings: &Settings,
    ) -> Result<()> {
        let tx = history::immediate(&self.store.connection)?;
        let id = plan.incident;
        let outcome = guarded(outcome);
        let decision = if outcome.is_ok() {
            "succeeded"
        } else {
            "failed"
        };
        history::append(
            &tx,
            &Entry::service(
                plan.step.action(),
                &plan.target,
                &hash(plan)?,
                "effect-result",
            )
            .decision(decision),
        )?;
        match outcome {
            Err(reason) => database::result(&tx, id, reason)?,
            Ok(after) => {
                tx.execute(
                    "UPDATE recoveries SET finished=unixepoch(),deadline=unixepoch()+?2,
                     history=?3 WHERE incident=?1",
                    (id, settings.confirm, after),
                )?;
                database::event(&tx, id, "confirming", "awaiting-measurements")?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn confirm(
        &self,
        id: i64,
        target: &Target,
        row: &Row,
        seen: &Observation,
        now: i64,
    ) -> Result<()> {
        if seen.returns > row.returns {
            return self.stop(id, "failed-again");
        }
        let Some(deadline) = row.deadline else {
            return self.stop(id, "receipt-unresolved");
        };
        // Use the watcher's measurement time even if the next pass runs late.
        if seen
            .recovered
            .zip(row.started)
            .is_none_or(|(at, start)| !(start..=deadline).contains(&at))
        {
            if now > deadline || seen.recovered.is_some_and(|at| at > deadline) {
                return self.stop(id, "not-recovered");
            }
            if seen.closed_at.is_some() {
                return self.stop(id, "incident-closed");
            }
            return Ok(());
        }
        let (Some(plan), Some(expected)) = (&row.plan, &row.history) else {
            return self.stop(id, "receipt-unresolved");
        };
        if hash(plan)? != row.digest || plan.incident != id || plan.target != seen.target {
            return self.stop(id, "changed");
        }
        let lock = match Locked::open(self.store, &seen.target, target) {
            Ok(lock) => lock,
            Err("deployment-active" | "orcargo-busy") if now < deadline => return Ok(()),
            Err(reason) => return self.stop(id, reason),
        };
        let reason = match guarded(lock.confirm(plan, expected)) {
            Ok(()) => "confirmed",
            Err("emergency-stop") => "emergency-stop",
            Err("receipt-unresolved") => "receipt-unresolved",
            Err(_) => "changed-outside",
        };
        let tx = history::immediate(&self.store.connection)?;
        let current = Observation::load(&tx, id)?;
        database::result(
            &tx,
            id,
            if current.returns > row.returns {
                "failed-again"
            } else {
                reason
            },
        )?;
        tx.commit()?;
        Ok(())
    }
}
