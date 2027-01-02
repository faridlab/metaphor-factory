//! Evaluate incoming connections against the exact change that passed review.
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::path::Path;

use super::{Store, check_text, overview};
use crate::{
    git,
    handoff::Revision,
    history,
    integration::moved::safe_name,
    run::RunId,
    secret_scan::Scanner,
    workspace_rules::{under, valid_path},
};

pub(super) fn validate(paths: &[String]) -> Result<Vec<String>> {
    ensure!(paths.len() <= 50, "Use at most 50 contract paths.");
    let mut seen = std::collections::BTreeSet::new();
    let mut result = Vec::new();
    for path in paths {
        ensure!(
            path.len() <= 300 && valid_path(path),
            "Use a repository-relative contract path of at most 300 bytes without empty, . or .. components."
        );
        check_text(path)?;
        if seen.insert(path.to_lowercase()) {
            result.push(path.clone());
        }
    }
    Ok(result)
}

pub(super) fn missing(store: &Store, key: &str, paths: &[String]) -> Result<Vec<String>> {
    let space = super::registrations(Some(store))?
        .into_iter()
        .find(|s| s.key() == key)
        .context("unknown space")?;
    super::check_root(std::slice::from_ref(&space), &space.root)?;
    let tree = git::output(&space.root, &["ls-tree", "-rz", "--name-only", "HEAD"])
        .with_context(|| format!("Cannot read HEAD in {key}. Check the checkout and retry."))?;
    let mut missing = paths.to_vec();
    for file in tree.split(|&b| b == 0) {
        let name = String::from_utf8_lossy(file);
        missing.retain(|path| !under(&name, path));
        if missing.is_empty() {
            break;
        }
    }
    Ok(missing)
}

#[derive(Clone, Serialize)]
pub(super) struct File {
    path: String,
    old_path: Option<String>,
    change: &'static str,
}

pub(super) fn parse(bytes: &[u8]) -> Result<Vec<File>> {
    let mut files = Vec::new();
    if bytes.is_empty() {
        return Ok(files);
    }
    let raw = bytes.strip_suffix(&[0]).context("incomplete Git diff")?;
    let mut fields = raw.split(|&b| b == 0);
    while let Some(status) = fields.next() {
        let mut name = || -> Result<String> {
            let value = fields
                .next()
                .filter(|s| !s.is_empty())
                .context("missing Git path")?;
            Ok(String::from_utf8_lossy(value).into_owned())
        };
        let (change, old_path) = match status {
            b"A" => ("added", None),
            b"D" => ("deleted", None),
            b"M" | b"T" => ("changed", None),
            [b'R', ..] => ("renamed", Some(name()?)),
            [b'C', ..] => ("added", Some(name()?)),
            _ => bail!("unexpected Git change kind"),
        };
        files.push(File {
            path: name()?,
            old_path,
            change,
        });
    }
    Ok(files)
}

pub(super) fn matches(files: &[File], paths: &[String]) -> (Vec<File>, i64) {
    let touches = |name: &str| paths.iter().any(|path| under(name, path));
    let clean = |name: &str| safe_name(name, Scanner::default());
    let mut total = 0;
    let mut kept = Vec::new();
    for file in files {
        if touches(&file.path) || file.old_path.as_deref().is_some_and(touches) {
            total += 1;
            if kept.len() < 100 {
                kept.push(File {
                    change: file.change,
                    path: clean(&file.path),
                    old_path: file.old_path.as_deref().map(clean),
                });
            }
        }
    }
    (kept, total)
}

#[derive(Clone)]
struct Incoming {
    workspace: String,
    consumer: String,
    user_identity: String,
    dependency: String,
    used_identity: String,
    reason: String,
    contracts: Vec<String>,
}

const CONNECTIONS: &str = "FROM space_connections c
    JOIN spaces consumer ON consumer.workspace=c.workspace AND consumer.name=c.user_space
    JOIN spaces dependency ON dependency.workspace=c.workspace AND dependency.name=c.used_space";

fn incoming(db: &Connection, run: RunId) -> Result<Vec<Incoming>> {
    if !db
        .prepare("SELECT 1 FROM space_connections WHERE contracts <> '[]'")?
        .exists([])?
    {
        return Ok(Vec::new());
    }
    let Some(identity) = overview::assignments(db)?
        .into_iter()
        .find(|a| a.id.get() == run.get() && !a.conflict)
        .and_then(|a| a.identity)
    else {
        return Ok(Vec::new());
    };
    let mut query = db.prepare(&format!(
        "SELECT c.workspace,c.user_space,consumer.identity,c.used_space,c.reason,c.contracts
        {CONNECTIONS} WHERE dependency.identity=?1 AND c.contracts <> '[]' ORDER BY c.user_space"
    ))?;
    let mut rows = query.query([&identity])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        result.push(Incoming {
            workspace: row.get(0)?,
            consumer: row.get(1)?,
            user_identity: row.get(2)?,
            dependency: row.get(3)?,
            used_identity: identity.clone(),
            reason: row.get(4)?,
            contracts: serde_json::from_str(&row.get::<_, String>(5)?)?,
        });
    }
    Ok(result)
}

#[derive(Clone)]
pub(crate) struct Prepared {
    run: RunId,
    attempt: i64,
    revision: Revision,
    warnings: Vec<(Incoming, Vec<File>, i64)>,
}

pub(crate) fn prepare(
    store: &Store,
    run: RunId,
    attempt: i64,
    root: &Path,
    revision: &Revision,
) -> Result<Option<Prepared>> {
    let db = &store.connection;
    if db
        .prepare("SELECT 1 FROM contract_checks WHERE attempt_id=?1")?
        .exists([attempt])?
    {
        return Ok(None);
    }
    let links = incoming(db, run)?;
    let mut prepared = Prepared {
        run,
        attempt,
        revision: revision.clone(),
        warnings: Vec::new(),
    };
    if !links.is_empty() {
        let base: String = db.query_row(
            r#"SELECT json_extract(inputs,'$."base revision"') FROM run_checkpoints WHERE run_id=?1"#,
            [run.get()],
            |r| r.get(0),
        )?;
        let base = Revision::try_from(base)?;
        let raw = git::output(
            root,
            &[
                "diff-tree",
                "-r",
                "-M",
                "--name-status",
                "-z",
                base.as_str(),
                revision.as_str(),
                "--",
            ],
        )?;
        let files = parse(&raw)?;
        for link in links {
            let (kept, total) = matches(&files, &link.contracts);
            if total > 0 {
                prepared.warnings.push((link, kept, total));
            }
        }
    }
    Ok(Some(prepared))
}

impl Prepared {
    pub(crate) fn record(&self, store: &Store, delivery: &str) -> Result<()> {
        let tx = history::immediate(&store.connection)?;
        if tx.execute(
            "INSERT INTO contract_checks(attempt_id,run_id,checked_at) VALUES(?1,?2,unixepoch())
            ON CONFLICT(attempt_id) DO NOTHING",
            params![self.attempt, self.run.get()],
        )? == 0
        {
            return Ok(());
        }
        if !self.warnings.is_empty() {
            let mut insert = tx.prepare(&format!(
                "INSERT INTO contract_warnings(run_id,attempt_id,workspace,user_space,user_identity,
                 used_space,used_identity,revision,delivery,reason,contracts,files,files_total,
                 highest_attempt_id,warned_at)
                 SELECT ?1,?2,c.workspace,c.user_space,consumer.identity,c.used_space,dependency.identity,
                 ?3,?4,?5,?6,?7,?8,(SELECT max(id) FROM attempts),
                 (SELECT checked_at FROM contract_checks WHERE attempt_id=?2)
                 {CONNECTIONS} WHERE c.workspace=?9 AND c.user_space=?10 AND consumer.identity=?11
                 AND c.used_space=?12 AND dependency.identity=?13"
            ))?;
            for (link, files, total) in &self.warnings {
                insert.execute(params![
                    self.run.get(),
                    self.attempt,
                    self.revision.as_str(),
                    delivery,
                    link.reason,
                    serde_json::to_string(&link.contracts)?,
                    serde_json::to_string(files)?,
                    total,
                    link.workspace,
                    link.consumer,
                    link.user_identity,
                    link.dependency,
                    link.used_identity,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
