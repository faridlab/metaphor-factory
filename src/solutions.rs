//! Local solution records. Only an operator can change their audience.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::handoff::Revision;
use crate::prompts::digest;
use crate::spaces::{self, identity};
use crate::store::Store;

mod command;
mod screening;
pub use command::Command;
use screening::screen;
#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    root: PathBuf,
    label: String,
    #[serde(default)]
    never: bool,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    projects: Vec<Project>,
    #[serde(default)]
    forbidden_words: Vec<String>,
    #[serde(default)]
    fault_runs: BTreeSet<i64>,
}

impl Group {
    fn read(database: &Path) -> Result<Self> {
        let path = database.with_file_name("solutions.json");
        ensure!(
            crate::extensions::operator_file(database),
            "solutions require a private database outside Git"
        );
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        ensure!(
            crate::extensions::operator_file(&path),
            "invalid solutions operator file"
        );
        let group: Self = serde_json::from_slice(&crate::agent::read(&path)?)
            .map_err(|_| anyhow::anyhow!("invalid solutions operator file"))?;
        let mut roots = BTreeSet::new();
        let mut labels = BTreeSet::new();
        for entry in &group.projects {
            ensure!(
                entry.root.is_absolute()
                    && roots.insert(&entry.root)
                    && labels.insert(&entry.label)
                    && crate::model_policy::valid_id(&entry.label)
                    && entry.label.len() <= 48,
                "invalid solution project"
            );
        }
        ensure!(
            group.forbidden_words.iter().all(|s| !s.trim().is_empty()),
            "empty forbidden word"
        );
        Ok(group)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    problem: String,
    solution: String,
    files: Vec<String>,
    applies: String,
}

impl Draft {
    fn check(&self, words: &[String]) -> Result<()> {
        screen("problem", &self.problem, words)?;
        screen("solution", &self.solution, words)?;
        screen("applies", &self.applies, words)?;
        for (index, file) in self.files.iter().enumerate() {
            screen(&format!("file {}", index + 1), file, words)?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub struct Suggestion {
    id: i64,
    source: String,
    commit: String,
    date: String,
    state: &'static str,
    #[serde(flatten)]
    draft: Draft,
}

#[derive(Clone, Serialize)]
pub struct Receipt {
    id: i64,
    source: String,
    commit: String,
    date: String,
    digest: String,
}

impl Suggestion {
    pub(crate) fn receipt(&self) -> serde_json::Result<Receipt> {
        Ok(Receipt {
            id: self.id,
            source: self.source.clone(),
            commit: self.commit.clone(),
            date: self.date.clone(),
            digest: digest(&serde_json::to_vec(self)?),
        })
    }
}

struct Record {
    id: i64,
    project: String,
    revision: String,
    run: Option<i64>,
    date: String,
    draft: String,
    level: String,
    recipients: String,
    withdrawn: bool,
}

impl Record {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            project: row.get("project")?,
            revision: row.get("revision")?,
            run: row.get("source_run")?,
            date: row.get("created")?,
            draft: row.get("draft")?,
            level: row.get("level")?,
            recipients: row.get("recipients")?,
            withdrawn: row.get("withdrawn")?,
        })
    }
}

struct Book<'a> {
    store: &'a Store,
    db: &'a Connection,
    root: PathBuf,
    project: String,
    members: BTreeMap<String, Project>,
    words: Vec<String>,
    faults: BTreeSet<i64>,
}

fn head(root: &Path) -> Result<Revision> {
    Ok(crate::git::text(root, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

fn reachable(root: &Path, revision: &str) -> bool {
    crate::git::output(
        root,
        &[
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            revision,
            "HEAD",
        ],
    )
    .is_ok()
        || crate::git::output(
            root,
            &[
                "--no-replace-objects",
                "for-each-ref",
                "--count=1",
                "--contains",
                revision,
                "--format=%(objectname)",
            ],
        )
        .is_ok_and(|refs| !refs.is_empty())
}

impl<'a> Book<'a> {
    fn open(store: &'a Store, root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        let all = spaces::registrations(Some(store))?;
        spaces::check_root(&all, &root)?;
        let group = Group::read(&store.path)?;
        // Runs that a production error points to, in addition to the operator's list.
        let mut faults = group.fault_runs;
        faults.extend(fault_originals(&store.connection)?);
        let members = group
            .projects
            .into_iter()
            .filter(|p| !p.never && p.root.canonicalize().is_ok_and(|path| path == p.root))
            .filter(|p| spaces::check_root(&all, &p.root).is_ok())
            .map(|p| Ok((identity(&store.connection, &p.root)?, p)))
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            store,
            db: &store.connection,
            project: identity(&store.connection, &root)?,
            root,
            members,
            words: group.forbidden_words,
            faults,
        })
    }

    fn owned(&self, id: i64) -> Result<Record> {
        Ok(self.db.query_row(
            "SELECT * FROM solutions WHERE id=?1 AND project=?2",
            params![id, self.project],
            Record::read,
        )?)
    }

    fn query(&self, id: Option<i64>) -> Result<Vec<Record>> {
        let approved = self
            .members
            .keys()
            .filter(|key| spaces::memory(self.store, key, &self.project).is_ok())
            .collect::<Vec<_>>();
        let mut stmt = self.db.prepare(
            "WITH members AS (SELECT value FROM json_each(?3))
             SELECT * FROM solutions WHERE withdrawn=0 AND (?1 IS NULL OR id=?1)
             AND (project=?2 OR (project IN members AND ?2 IN members AND
                 (level='own' OR (level='named' AND ?2 IN (SELECT value FROM json_each(recipients))))))
             ORDER BY id DESC")?;
        let rows = stmt.query_map(
            params![id, self.project, serde_json::to_string(&approved)?],
            Record::read,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn describe(&self, row: &Record) -> Result<Suggestion> {
        if row.project != self.project {
            spaces::memory(self.store, &row.project, &self.project)?;
            ensure!(
                !row.withdrawn
                    && self.members.contains_key(&self.project)
                    && self.members.contains_key(&row.project)
                    && (row.level == "own"
                        || (row.level == "named"
                            && serde_json::from_str::<Vec<String>>(&row.recipients)?
                                .contains(&self.project))),
                "solution unavailable"
            );
        }
        let (source, root) = self
            .members
            .get(&row.project)
            .map_or(("project", self.root.as_path()), |p| {
                (p.label.as_str(), p.root.as_path())
            });
        let draft: Draft = serde_json::from_str(&row.draft)?;
        if row.project != self.project {
            screen("source", source, &self.words)?;
            draft.check(&self.words)?;
        }
        let state = if row.withdrawn {
            "withdrawn"
        } else if row.run.is_some_and(|id| self.faults.contains(&id))
            || !reachable(root, &row.revision)
        {
            "check"
        } else {
            "active"
        };
        Ok(Suggestion {
            id: row.id,
            source: source.into(),
            commit: row.revision.clone(),
            date: row.date.clone(),
            state,
            draft,
        })
    }
}

/// A record that has not been withdrawn, with who was given it.
pub struct Recorded {
    pub id: i64,
    /// The checkout's identity, as registrations record it.
    pub project: String,
    pub revision: String,
    pub run: Option<i64>,
    pub created: String,
    /// The problem and its solution, or `None` when the saved text cannot be read.
    pub text: Option<(String, String)>,
    /// A production error or the operator points to the run it came from.
    pub faulted: bool,
    /// The recorded role of each attempt that was given the record.
    pub uses: Vec<Option<String>>,
}

impl Store {
    /// Every active record of this machine's operator, newest first. A damaged
    /// record is returned without its text. Reading runs no Git, so whether a
    /// commit can still be reached is not checked.
    ///
    /// # Errors
    /// Returns an error if the records cannot be read.
    pub fn recorded_solutions(&self) -> Result<Vec<Recorded>> {
        if crate::store::schema_version(&self.connection)? < crate::store::SOLUTIONS_VERSION {
            return Ok(Vec::new());
        }
        let db = &self.connection;
        // An unusable operator file adds no run to the list.
        let mut faults = Group::read(&self.path).map_or_else(|_| BTreeSet::new(), |g| g.fault_runs);
        faults.extend(fault_originals(db)?);
        let mut given = BTreeMap::<i64, Vec<Option<String>>>::new();
        let mut uses = db.prepare(
            "SELECT u.solution_id,a.role FROM solution_uses u
             JOIN attempts a ON a.id=u.attempt_id
             JOIN solutions s ON s.id=u.solution_id WHERE s.withdrawn=0",
        )?;
        for row in uses.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (id, role) = row?;
            given.entry(id).or_default().push(role);
        }
        let mut query = db.prepare("SELECT * FROM solutions WHERE withdrawn=0 ORDER BY id DESC")?;
        let rows = query.query_map([], Record::read)?;
        let mut result = Vec::new();
        for row in rows {
            let row = row?;
            let text = serde_json::from_str::<Draft>(&row.draft)
                .ok()
                .map(|draft| (draft.problem, draft.solution));
            result.push(Recorded {
                id: row.id,
                project: row.project,
                revision: row.revision,
                run: row.run,
                created: row.date,
                text,
                faulted: row.run.is_some_and(|id| faults.contains(&id)),
                uses: given.remove(&row.id).unwrap_or_default(),
            });
        }
        Ok(result)
    }
}

/// Runs that a production error points to.
fn fault_originals(db: &Connection) -> rusqlite::Result<Vec<i64>> {
    db.prepare("SELECT DISTINCT value FROM fault_groups, json_each(summary,'$.originals')")?
        .query_map([], |row| row.get(0))?
        .collect()
}

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(str::to_lowercase)
        .collect()
}

fn extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_str()?.to_ascii_lowercase())
}

impl Store {
    /// Rank visible solutions by distinct words and file extensions.
    ///
    /// # Errors
    /// Returns an error for invalid operator settings or unavailable history.
    pub fn suggestions(
        &self,
        root: &Path,
        task: &str,
        paths: &[PathBuf],
    ) -> Result<Vec<Suggestion>> {
        if crate::store::schema_version(&self.connection)? < crate::store::SOLUTIONS_VERSION {
            return Ok(Vec::new());
        }
        let mut terms = words(task);
        for path in paths {
            terms.extend(words(&path.to_string_lossy()));
        }
        let types: BTreeSet<_> = paths.iter().filter_map(|p| extension(p)).collect();
        let book = Book::open(self, root)?;
        let mut matches = Vec::new();
        for row in book.query(None)? {
            let draft: Draft = serde_json::from_str(&row.draft)?;
            let mut keys = words(&draft.problem);
            keys.extend(words(&draft.applies));
            keys.extend(words(&draft.solution));
            for file in &draft.files {
                keys.extend(words(file));
            }
            let same_type = draft
                .files
                .iter()
                .filter_map(|p| extension(Path::new(p)))
                .any(|ext| types.contains(&ext));
            let score = 2 * keys.intersection(&terms).count() + usize::from(same_type);
            if score > 0 {
                matches.push(std::cmp::Reverse((score, row.id)));
            }
        }
        matches.sort_unstable();
        let current = Book::open(self, root)?;
        let mut result = Vec::new();
        for std::cmp::Reverse((_, id)) in matches {
            if let Some(row) = current.query(Some(id))?.first()
                && let Ok(record) = current.describe(row)
            {
                result.push(record);
                if result.len() == 3 {
                    break;
                }
            }
        }
        Ok(result)
    }
}

pub(crate) fn verify(store: &Store, root: &Path, receipts: &[Receipt]) -> Result<()> {
    let book = Book::open(store, root)?;
    for receipt in receipts {
        let row = book
            .query(Some(receipt.id))?
            .pop()
            .context("solution unavailable")?;
        ensure!(
            book.describe(&row)?.receipt()?.digest == receipt.digest,
            "solution changed"
        );
    }
    Ok(())
}

pub(crate) fn record(db: &Connection, attempt: i64, receipts: &[Receipt]) -> rusqlite::Result<()> {
    for item in receipts {
        db.execute(
            "INSERT INTO solution_uses(attempt_id,solution_id,digest) VALUES(?1,?2,?3)",
            params![attempt, item.id, item.digest],
        )?;
    }
    Ok(())
}
