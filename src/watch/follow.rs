//! One worker owns the follow-up record. The polling thread owns measurements.
//! Neither keeps a database transaction open across an external call.
mod recovery;
mod text;

use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Monitor, Store, explain, now, redact, safety};
use crate::dit::{DitError, Tracker, short_reference};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Work {
    pub ticket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_event: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hotfix_event: Option<i64>,
    pub status: String,
    pub failure: Option<String>,
    pub explanation: Option<Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    patterns: super::causes::Patterns,
    pub tries: u32,
    pub run: Option<i64>,
    pub evidence_error: Option<String>,
    collected: bool,
    posted: bool,
    retry: i64,
    evidence_retry: i64,
    next_call: i64,
}

struct Job {
    id: i64,
    target: String,
    production: bool,
    tracker: String,
    marker: String,
    details: super::state::Incident,
    deployment: Value,
    closed: Option<i64>,
    reason: Option<String>,
    work: Work,
}

pub(super) fn excerpts(db: &Connection, id: i64) -> rusqlite::Result<BTreeMap<String, String>> {
    db.prepare("SELECT source,excerpt FROM watch_evidence WHERE incident=?1")?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

pub(super) fn spawn(
    monitor: &Arc<Monitor>,
    cancel: &Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    let config = Arc::clone(monitor);
    let stop = Arc::clone(cancel);
    let store = Store::open_for_write(&config.database)?.with_limits(config.limits.clone());
    Ok(thread::Builder::new()
        .name("watch-follow".into())
        .spawn(move || {
            Tracker::bound_worker(&stop);
            while !stop.load(Ordering::Relaxed) {
                if pass(&store, &config, &stop).is_err() {
                    eprintln!("Could not save incident follow-up. Retrying.");
                }
                thread::park_timeout(Duration::from_secs(1));
            }
        })?)
}

fn pass(store: &Store, config: &Monitor, cancel: &AtomicBool) -> Result<()> {
    let db = &store.connection;
    let ids = db
        .prepare(
            "SELECT id FROM incidents WHERE finished=0
        ORDER BY json_extract(work,'$.collected') IS NULL DESC, id",
        )?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for &id in &ids {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let mut job = Job::load(db, id)?;
        if !job.work.collected && job.work.evidence_retry <= now() {
            job.collect(store, config, cancel)?;
        }
    }
    // Give every incident a chance to get a ticket before asking the model.
    let newest = ids.iter().copied().max().unwrap_or_default();
    for tickets_only in [true, false] {
        for &id in &ids {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let mut job = Job::load(db, id)?;
            if job.work.ticket.is_none() != tickets_only || job.work.retry > now() {
                continue;
            }
            let before = serde_json::to_string(&job.work)?;
            let tries = job.work.tries;
            let finished = job.advance(store, config, cancel)?;
            if finished || before != serde_json::to_string(&job.work)? {
                job.save(db, finished)?;
            }
            // Recheck for new incidents before another potentially long call.
            if job.work.tries != tries
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM incidents WHERE id>?1)",
                    [newest],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Ok(());
            }
        }
    }
    Ok(())
}

impl Job {
    fn load(db: &Connection, id: i64) -> Result<Self> {
        let mut query=db.prepare("SELECT target,production,tracker,marker,details,deployment,closed_at,reason,work FROM incidents WHERE id=?1")?;
        let mut rows = query.query([id])?;
        let r = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        Ok(Self {
            id,
            target: r.get(0)?,
            production: r.get(1)?,
            tracker: r.get(2)?,
            marker: r.get(3)?,
            details: serde_json::from_str(&r.get::<_, String>(4)?)?,
            deployment: serde_json::from_str(&r.get::<_, String>(5)?)?,
            closed: r.get(6)?,
            reason: r.get(7)?,
            work: serde_json::from_str(&r.get::<_, String>(8)?)?,
        })
    }

    fn save(&self, db: &Connection, finished: bool) -> Result<()> {
        db.execute(
            "UPDATE incidents SET work=?2,finished=?3 WHERE id=?1",
            params![self.id, serde_json::to_string(&self.work)?, finished],
        )?;
        Ok(())
    }

    fn collect(&mut self, store: &Store, config: &Monitor, cancel: &AtomicBool) -> Result<()> {
        let Some(rule) = config
            .settings
            .targets
            .get(&self.target)
            .filter(|_| self.closed.is_none())
        else {
            self.work.collected = true;
            return self.save(&store.connection, false);
        };
        let (sources, missing) = redact::collect(
            &config.deployments[&self.target],
            &excerpts(&store.connection, self.id)?,
            rule,
            cancel,
        );
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let tx = store.connection.unchecked_transaction()?;
        for (source, text) in sources {
            if tx.execute(
                "INSERT INTO watch_evidence VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",
                params![self.id, source, text],
            )? == 1
            {
                super::causes::count(&mut self.work.patterns, &source, &text);
            }
        }
        self.work.collected = missing.is_empty();
        self.work.evidence_error = (!missing.is_empty()).then(|| "evidence unavailable".into());
        self.work.evidence_retry = now() + 60;
        self.save(&tx, false)?;
        tx.commit()?;
        Ok(())
    }

    fn measurements(&self) -> Value {
        json!({"target":self.target,"incident":self.id,"observations":self.details,"last_deployment":self.deployment})
    }

    fn create(&self, store: &Store) -> Result<String> {
        let tracker = Tracker::Registered(&self.tracker);
        let _lease = tracker.lock_mutation()?;
        let body = self.body(&store.connection)?;
        let title = format!("Investigate service failure on {}", self.target);
        let handle = tracker.backlog_bug(store, &self.marker, &title, &body, self.production)?;
        let issue = tracker.issue_context(&handle)?;
        ensure!(short_reference(&issue.id).is_some(), "invalid ticket");
        self.verified(&tracker, &issue.id)?;
        Ok(issue.id)
    }

    fn verified(&self, tracker: &Tracker<'_>, id: &str) -> Result<String> {
        let text = String::from_utf8(tracker.invoke(None, "issue", &["show", id])?)?;
        ensure!(
            text.lines().any(|s| s == self.marker),
            "ticket marker missing"
        );
        Ok(text)
    }

    fn comment(&self, kind: &str, text: &str) -> Result<()> {
        let tracker = Tracker::Registered(&self.tracker);
        let _lease = tracker.lock_mutation()?;
        let id = self.work.ticket.as_deref().ok_or(DitError::IssueIdentity)?;
        ensure!(
            tracker.issue_context(id)?.id == id,
            "ticket identity changed"
        );
        let shown = self.verified(&tracker, id)?;
        let marker = format!("{}{kind}", self.marker);
        if !shown
            .lines()
            .any(|line| line.strip_prefix("  ") == Some(marker.as_str()))
        {
            tracker.invoke(
                None,
                "issue",
                &["comment", id, &format!("{marker}\n{text}")],
            )?;
        }
        Ok(())
    }

    fn failed(&mut self, reason: &str) {
        self.work.failure = Some(reason.into());
        self.work.retry = now() + 60;
    }

    fn advance(&mut self, store: &Store, config: &Monitor, cancel: &AtomicBool) -> Result<bool> {
        let state = store.state_dir()?;
        if safety::reason(state).is_some() {
            self.work.failure = Some("emergency stop".into());
            return Ok(false);
        }
        self.work.failure = None;
        if self.work.ticket.is_none() {
            let _scope = safety::enter(state, &config.watchdog, None);
            let Ok(id) = self.create(store) else {
                self.failed("ticket unavailable");
                return Ok(false);
            };
            self.work.ticket = Some(id);
            return Ok(false);
        }
        {
            let _scope = safety::enter(state, &config.watchdog, None);
            if !self.recovery_comments(store)? {
                return Ok(false);
            }
        }
        let follow = {
            let _scope = safety::enter(state, &config.watchdog, None);
            let Ok(follow) = self.hotfix_comments(store, config) else {
                self.failed("hotfix follow-up unavailable");
                return Ok(false);
            };
            follow
        };
        if self.work.explanation.is_none() {
            self.estimate(store, config, cancel)?;
        }
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let _scope = safety::enter(state, &config.watchdog, None);
        if !self.recovery_comments(store)? {
            return Ok(false);
        }
        if !self.work.posted
            && let Some(reply) = &self.work.explanation
        {
            let text = explain::comment(reply)?;
            if self.comment("estimate", &text).is_err() {
                self.failed("estimate comment unavailable");
                return Ok(false);
            }
            self.work.posted = true;
            self.save(&store.connection, false)?;
        }
        if let Some(at) = self.closed
            && follow.complete
            && self.recovery_complete(store)?
        {
            let mut text = self.closure(&store.connection, at)?;
            if let Some(review) = follow.review {
                text.push('\n');
                text.push_str(&review);
            }
            if self.comment("closed", &text).is_ok() {
                return Ok(true);
            }
            self.failed("closure comment unavailable");
        }
        Ok(false)
    }

    fn hotfix_comments(
        &mut self,
        store: &Store,
        config: &Monitor,
    ) -> Result<crate::hotfix::stage::Follow> {
        let follow = crate::hotfix::stage::follow(
            store,
            config,
            self.id,
            &self.marker,
            self.work.hotfix_event.unwrap_or_default(),
        )?;
        for (event, text) in &follow.events {
            self.comment(&format!("hotfix{event}"), text)?;
            self.work.hotfix_event = Some(*event);
            self.save(&store.connection, false)?;
        }
        Ok(follow)
    }

    fn estimate(&mut self, store: &Store, config: &Monitor, cancel: &AtomicBool) -> Result<()> {
        let Some(agent) = &config.settings.agent else {
            "disabled".clone_into(&mut self.work.status);
            return Ok(());
        };
        if !explain::open(store, self.id)? {
            if self.work.tries == 0 {
                "not open".clone_into(&mut self.work.status);
            }
            return Ok(());
        }
        if self.work.tries >= 3 || self.work.next_call > now() {
            return Ok(());
        }
        if store.queue_stopped()? {
            "queue stopped".clone_into(&mut self.work.status);
            return Ok(());
        }
        // Reuse the local run across retries so the per-run budget also applies.
        let tx = store.connection.unchecked_transaction()?;
        let run = if let Some(id) = self.work.run {
            crate::run::RunId::new(id)?
        } else {
            let number = u32::try_from(self.id)?.try_into()?;
            let task = crate::run::TaskRef::new("factory-watch".into(), number)?;
            let run = store.register(task)?.id;
            self.work.run = Some(run.get());
            run
        };
        self.work.tries += 1;
        self.work.next_call = now() + 300;
        "attempt started".clone_into(&mut self.work.status);
        self.save(&tx, false)?;
        tx.commit()?;
        let call = explain::Call {
            monitor: config,
            store,
            id: self.id,
            measurements: self.measurements(),
            sources: excerpts(&store.connection, self.id)?,
            cancel,
        };
        let attempts = store.attempts(run)?.len();
        match call.ask(agent, run) {
            Ok(value) => {
                self.work.explanation = Some(value);
                "estimate ready".clone_into(&mut self.work.status);
            }
            Err(error) => {
                if matches!(
                    error.downcast_ref::<crate::workflow::WorkflowError>(),
                    Some(crate::workflow::WorkflowError::Store(
                        crate::store::StoreError::Paused { .. }
                    ))
                ) && store.attempts(run)?.len() == attempts
                {
                    self.work.tries -= 1;
                }
                explain::reason(&error).clone_into(&mut self.work.status);
                self.work.next_call = now() + 300;
            }
        }
        self.save(&store.connection, false)
    }
}
