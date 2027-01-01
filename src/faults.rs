//! Operator-only import of sanitized errors. No provider or queue dispatch.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::{LocalLease, Store};
pub use links::Link;
pub(crate) use links::run_links;

mod history;
mod input;
mod links;
mod publish;
#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    tracker: String,
    service: String,
    error_types: BTreeSet<String>,
    repository: PathBuf,
    last_good: Option<String>,
    folder: Option<PathBuf>,
    command: Option<Vec<String>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Frame {
    file: String,
    line: u32,
}

#[derive(Serialize)]
struct Event {
    service: String,
    error_type: String,
    shape: String,
    frames: Vec<Frame>,
    version: String,
    time: i64,
    count: u32,
}

fn digest(data: &impl Serialize) -> Result<String> {
    Ok(crate::prompts::digest(&serde_json::to_vec(data)?))
}

#[derive(Serialize, Deserialize)]
struct Group {
    fingerprint: String,
    service: String,
    error_type: String,
    shape: String,
    frames: Vec<Frame>,
    first: i64,
    last: i64,
    count: i64,
    versions: BTreeSet<String>,
    first_bad: String,
    latest: String,
    last_good: Option<String>,
    changes: Value,
    originals: BTreeSet<i64>,
}

impl Group {
    fn new(fingerprint: String, event: &Event, last_good: Option<String>) -> Self {
        Self {
            fingerprint,
            service: event.service.clone(),
            error_type: event.error_type.clone(),
            shape: event.shape.clone(),
            frames: event.frames.clone(),
            first: event.time,
            last: event.time,
            count: 0,
            versions: BTreeSet::new(),
            first_bad: event.version.clone(),
            latest: event.version.clone(),
            last_good,
            changes: json!("unknown"),
            originals: BTreeSet::new(),
        }
    }

    fn add(&mut self, event: Event) -> Result<()> {
        if event.time < self.first {
            self.first = event.time;
            self.first_bad.clone_from(&event.version);
        }
        if event.time >= self.last {
            self.last = event.time;
            self.latest.clone_from(&event.version);
        }
        self.versions.insert(event.version);
        self.count = self
            .count
            .checked_add(i64::from(event.count))
            .context("fault count overflow")?;
        Ok(())
    }
}

impl Source {
    /// Import locally. Only an interactive operator may invoke a source or publish.
    ///
    /// # Errors
    /// Returns an error for an unavailable source, database or tracker.
    pub fn run(&self, database: &Path, name: &str, create: bool) -> Result<Value> {
        crate::safety::require_operator()?;
        self.import(&Store::open_for_write(database)?, name, create)
    }

    fn groups(&self, db: &Connection) -> Result<BTreeMap<String, Group>> {
        let mut query = db.prepare(
            "SELECT summary FROM fault_groups
            WHERE tracker=?1 AND json_extract(summary,'$.service')=?2",
        )?;
        let mut groups = BTreeMap::new();
        let mut rows = query.query(params![self.tracker, self.service])?;
        while let Some(row) = rows.next()? {
            let group: Group = serde_json::from_str(&row.get::<_, String>(0)?)?;
            groups.insert(group.fingerprint.clone(), group);
        }
        Ok(groups)
    }

    fn import(&self, store: &Store, name: &str, create: bool) -> Result<Value> {
        crate::safety::check()?;
        let _lease = LocalLease::wait(&store.state_dir()?.join("faults.lock"))?;
        let batch = self.read(name)?;
        let mut groups = self.groups(&store.connection)?;
        let tx = store.connection.unchecked_transaction()?;
        let mut changed = BTreeSet::new();
        for (key, event) in batch.events {
            if tx.execute(
                "INSERT INTO fault_receipts VALUES(?1,?2) ON CONFLICT DO NOTHING",
                params![self.tracker, key],
            )? == 0
            {
                continue;
            }
            // Line numbers move between versions, so only the files identify a fault.
            let files: Vec<_> = event.frames.iter().map(|frame| &frame.file).collect();
            let id = digest(&(&event.service, &event.error_type, &event.shape, files))?;
            changed.insert(id.clone());
            groups
                .entry(id.clone())
                .or_insert_with(|| Group::new(id, &event, self.last_good.clone()))
                .add(event)?;
        }
        for id in changed {
            let group = groups.get_mut(&id).context("missing fault group")?;
            group.suspects(&tx, self)?;
            tx.execute(
                "INSERT INTO fault_groups(tracker,fingerprint,summary) VALUES(?1,?2,?3)
                ON CONFLICT(tracker,fingerprint) DO UPDATE SET summary=excluded.summary",
                params![self.tracker, id, serde_json::to_string(group)?],
            )?;
        }
        tx.commit()?;
        // Publication is retryable even if the source no longer contains the events.
        let mut results = Vec::new();
        for group in groups.values() {
            let (mut issue, published): (Option<String>, i64) = store.connection.query_row(
                "SELECT issue_id,published FROM fault_groups WHERE tracker=?1 AND fingerprint=?2",
                params![self.tracker, group.fingerprint],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let pending = group.last > published;
            let body = group.body()?;
            if create && pending {
                ensure!(
                    self.error_types.contains(&group.error_type),
                    "fault type no longer approved"
                );
                let stable = group.publish(store, &self.tracker, issue.as_deref(), &body)?;
                store.connection.execute(
                    "UPDATE fault_groups SET issue_id=?3,published=?4
                    WHERE tracker=?1 AND fingerprint=?2",
                    params![self.tracker, group.fingerprint, stable, group.last],
                )?;
                issue = Some(stable);
            }
            let mut item = serde_json::to_value(group)?;
            item["issue"] = json!(issue);
            item["fixes"] = json!(links::fixes(
                &store.connection,
                &self.tracker,
                &group.fingerprint
            )?);
            item["pending"] = json!(pending && !create);
            item["body"] = json!(body);
            results.push(item);
        }
        Ok(json!({"groups":results,"rejected":batch.rejected}))
    }
}
