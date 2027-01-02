//! An incident pins the inputs of an ordinary bug fix. No watcher can start one.
pub(crate) mod approval;
pub(crate) mod containment;
mod guard;
pub(crate) mod stage;
mod start;
pub(crate) use start::can_start;
#[cfg(test)]
pub(crate) mod tests;

use crate::{
    git,
    handoff::Revision,
    history::{self, Entry},
    limits::clock,
    presence,
    prompts::digest,
    run::RunId,
    safety,
    store::{HOTFIX_VERSION, Store, StoreError, schema_version},
    watch,
    workflow::{
        Inputs, WorkflowError,
        weekly::{deploy, release},
    },
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub workspace: String,
    pub project: String,
    pub environment: String,
    pub policy: PathBuf,
    pub(crate) approval_seconds: u32,
    pub(crate) confirm_seconds: u32,
}

impl Settings {
    pub(crate) fn validate(&self, recover: u32, interval: u32) -> Result<()> {
        ensure!(
            (60..=3600).contains(&self.approval_seconds),
            "hotfix.approval_seconds must be 60 to 3600"
        );
        ensure!(
            (recover.saturating_add(interval)..=86400).contains(&self.confirm_seconds),
            "invalid hotfix.confirm_seconds"
        );
        Ok(())
    }
}

pub struct Controls<'a> {
    pub deployments: &'a BTreeMap<String, deploy::Target>,
    pub releases: &'a BTreeMap<String, release::Settings>,
    pub watch: Option<&'a watch::Settings>,
    pub approval: Option<&'a presence::Settings>,
    pub parent: &'a Path,
}

#[derive(Serialize, Deserialize)]
struct Pins {
    version: guard::Version,
    branch: String,
    policy: PathBuf,
    confirm: u32,
    approval: u32,
}

struct Fix {
    root: i64,
    id: i64,
    run: RunId,
    target: String,
    production: bool,
    repository: String,
    source: PathBuf,
    base: String,
    running: String,
    patch: String,
    policy: String,
    task: String,
    settings: Pins,
    release: Option<String>,
    main: Value,
    cancelled: Option<String>,
    completed: bool,
    revision: Option<String>,
    followup: Option<String>,
}

impl Fix {
    fn load(db: &Connection, root: i64) -> Result<Self> {
        let mut query=db.prepare("SELECT h.incident,x.id,h.target,i.production,h.repository,h.source,h.base,h.running,h.patch,
            h.policy,h.task,h.settings,h.release,h.main,h.cancelled,h.completed IS NOT NULL,
            (SELECT revision FROM approvals WHERE run_id=x.id ORDER BY attempt_id DESC LIMIT 1),h.followup
            FROM hotfixes h JOIN incidents i ON i.id=h.incident JOIN hotfix_runs x ON x.root=h.run
            WHERE h.run=?1 ORDER BY x.id DESC LIMIT 1")?;
        let mut rows = query.query([root])?;
        let r = rows.next()?.context("no hotfix for this run")?;
        Ok(Self {
            root,
            id: r.get(0)?,
            run: RunId::new(r.get(1)?)?,
            target: r.get(2)?,
            production: r.get(3)?,
            repository: r.get(4)?,
            source: PathBuf::from(r.get::<_, String>(5)?),
            base: r.get(6)?,
            running: r.get(7)?,
            patch: r.get(8)?,
            policy: r.get(9)?,
            task: r.get(10)?,
            settings: serde_json::from_str(&r.get::<_, String>(11)?)?,
            release: r.get(12)?,
            main: serde_json::from_str(
                &r.get::<_, Option<String>>(13)?
                    .unwrap_or_else(|| "null".into()),
            )?,
            cancelled: r.get(14)?,
            completed: r.get(15)?,
            revision: r.get(16)?,
            followup: r.get(17)?,
        })
    }

    fn incident(db: &Connection, id: i64) -> Result<Self> {
        let root = db
            .query_row(
                "SELECT run FROM hotfixes WHERE incident=?1 ORDER BY run DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .context("no hotfix for this incident")?;
        Self::load(db, root)
    }

    fn active(&self) -> bool {
        self.cancelled.is_none() && !self.completed
    }

    fn document(&self) -> Result<Value> {
        let bytes = fs::read(&self.settings.policy)?;
        ensure!(digest(&bytes) == self.policy, "hotfix policy changed");
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn rules(&self) -> Result<guard::Rules> {
        guard::Rules::read(&self.document()?, &self.settings.branch)
    }

    fn revision(&self) -> Result<&str> {
        self.revision
            .as_deref()
            .context("approve the hotfix run first")
    }

    fn record(
        &self,
        db: &Connection,
        action: &'static str,
        operator: bool,
        data: Value,
    ) -> Result<()> {
        let entry = if operator {
            Entry::run(action, self.run)
        } else {
            Entry::service(action, &self.target, &self.base, "requested")
        };
        let mut details = json!({"incident":self.id,"run":self.run});
        details["facts"] = data;
        history::append(db, &entry.policy(&self.policy).details(details))?;
        Ok(())
    }
}

impl Store {
    /// Runs that belong to active hotfixes, including successors.
    ///
    /// # Errors
    /// Returns an error if the queue cannot be read.
    pub fn hotfix_queue(&self) -> Result<BTreeSet<i64>, StoreError> {
        if schema_version(&self.connection)? < HOTFIX_VERSION {
            return Ok(BTreeSet::new());
        }
        Ok(self
            .connection
            .prepare(
                "SELECT id FROM hotfix_runs x JOIN hotfixes h ON h.run=x.root
            WHERE h.cancelled IS NULL AND h.completed IS NULL",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn hotfix_root(&self, run: RunId) -> Result<Option<i64>, StoreError> {
        if schema_version(&self.connection)? < HOTFIX_VERSION {
            return Ok(None);
        }
        Ok(self
            .connection
            .query_row(
                "SELECT root FROM hotfix_runs WHERE id=?1",
                [run.get()],
                |r| r.get(0),
            )
            .optional()?)
    }
}

pub(crate) fn pin(
    store: &Store,
    input: &Inputs<'_>,
    policy: &str,
) -> Result<Option<Revision>, WorkflowError> {
    let Some(root) = store.hotfix_root(input.run)? else {
        return Ok(None);
    };
    let check = || -> Result<()> {
        let fix = Fix::load(&store.connection, root)?;
        ensure!(
            fix.active() && fix.run.get() == input.run.get(),
            "inactive hotfix"
        );
        ensure!(
            input.expected_base.as_str() == fix.base
                && input.source.canonicalize()? == fix.source
                && fix.policy == policy
                && digest(input.task.as_bytes()) == fix.task
                && input.brief.is_none(),
            "changed hotfix inputs"
        );
        fix.rules()?;
        Ok(())
    };
    check().map_err(|e| WorkflowError::GateHeld(e.to_string()))?;
    Ok(Some(input.expected_base.clone()))
}

pub(crate) fn guard_change(
    store: &Store,
    run: RunId,
    path: &Path,
    head: &Revision,
) -> Result<(), WorkflowError> {
    if let Some(root) = store.hotfix_root(run)? {
        Fix::load(&store.connection, root)
            .and_then(|fix| fix.guard(path, head.as_str()))
            .map_err(|error| {
                if error.is::<guard::MissingVersion>() {
                    return WorkflowError::GateHeld(error.to_string());
                }
                WorkflowError::GateHeld(format!(
                    "Hotfix refused at {error}. Continue as ordinary work or ask the owner."
                ))
            })?;
    }
    Ok(())
}

fn reason(text: &str) -> Result<&str> {
    ensure!(
        !text.trim().is_empty() && text.len() <= 512 && !text.chars().any(char::is_control),
        "give a short single-line reason"
    );
    crate::secret_scan::Scanner::default().check("hotfix reason", text)?;
    Ok(text)
}

impl Store {
    /// # Errors
    /// Refuses an unreadable hotfix queue.
    pub fn active_hotfixes(&self) -> Result<Vec<Value>> {
        if schema_version(&self.connection)? < HOTFIX_VERSION {
            return Ok(vec![]);
        }
        Ok(self.connection.prepare("SELECT h.incident,h.target,max(x.id) FROM hotfixes h JOIN hotfix_runs x ON h.run=x.root
            WHERE h.cancelled IS NULL AND h.completed IS NULL GROUP BY h.run ORDER BY h.run")?
            .query_map([],|r|Ok(json!({"incident":r.get::<_,i64>(0)?,"target":r.get::<_,String>(1)?,"run":r.get::<_,i64>(2)?})))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

impl Controls<'_> {
    /// # Errors
    /// Refuses cancellation during a pending deployment.
    pub fn cancel(&self, store: &Store, id: i64, operator: &str, why: &str) -> Result<Value> {
        let fix = Fix::incident(&store.connection, id)?;
        let owner = store.approval_operator(operator)?;
        let why = reason(why)?;
        ensure!(fix.active(), "hotfix is no longer active");
        let _lease = store.lock_orcargo()?;
        ensure!(
            !fix.pending(store)?,
            "inspect deploy show before cancelling a pending deployment"
        );
        if store.active_run(fix.run)? {
            store.request_cancel(fix.run, owner)?;
        }
        let tx = history::immediate(&store.connection)?;
        ensure!(tx.execute("UPDATE hotfixes SET cancelled=?2 WHERE run=?1 AND cancelled IS NULL AND completed IS NULL",(fix.root,why))?==1,"inactive hotfix");
        tx.execute("UPDATE runs SET status='cancelled' WHERE id=?1 AND status='registered' AND NOT EXISTS(SELECT 1 FROM queue_entries WHERE run_id=?1 AND dispatched=1)",[fix.run.get()])?;
        fix.record(
            &tx,
            "hotfix-cancel",
            true,
            json!({"operator":owner,"reason":why}),
        )?;
        tx.execute(
            "INSERT INTO hotfix_events(run,stage,reason) VALUES(?1,'cancelled',?2)",
            (fix.root, why),
        )?;
        tx.commit()?;
        self.show(store, id, false)
    }
}
