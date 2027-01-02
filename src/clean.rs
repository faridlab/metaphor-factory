//! Retain audit evidence while removing checked, Factory-owned run data.

use std::collections::HashMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use nix::fcntl::{OFlag, openat};
use nix::sys::stat::Mode;
use nix::unistd::{UnlinkatFlags, unlinkat};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::integration::{IntegrationReceipt, PullRequestState};
use crate::run::{RunId, RunStatus};
use crate::store::{RETENTION_VERSION, Store, schema_version};

pub(crate) const EVIDENCE_LIMIT: u64 = 1024 * 1024;

#[derive(Serialize)]
pub struct Report {
    dry_run: bool,
    bytes: u64,
    paths: Vec<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_details: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    summary: Vec<SummaryEntry>,
}

#[derive(Serialize)]
struct Entry {
    run_id: RunId,
    path: PathBuf,
    action: Action,
    reason: String,
    bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Keep,
    Remove,
    Removed,
}

#[derive(Serialize)]
struct SummaryEntry {
    action: Action,
    reason: String,
    paths: usize,
    bytes: u64,
}

fn summarize(paths: &[Entry]) -> Vec<SummaryEntry> {
    let mut summary = Vec::new();
    let mut indices = HashMap::new();
    for entry in paths {
        let index = *indices
            .entry((entry.action, entry.reason.as_str()))
            .or_insert_with(|| {
                let index = summary.len();
                summary.push(SummaryEntry {
                    action: entry.action,
                    reason: entry.reason.clone(),
                    paths: 0,
                    bytes: 0,
                });
                index
            });
        let group = &mut summary[index];
        group.paths += 1;
        group.bytes = group.bytes.saturating_add(entry.bytes);
    }
    summary
}

impl Report {
    fn keep(&mut self, run_id: RunId, path: PathBuf, reason: &str) {
        self.paths.push(Entry {
            run_id,
            path,
            action: Action::Keep,
            reason: reason.to_string(),
            bytes: 0,
        });
    }

    fn selected(&mut self, run_id: RunId, path: PathBuf, reason: &str, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.paths.push(Entry {
            run_id,
            path,
            action: if self.dry_run {
                Action::Remove
            } else {
                Action::Removed
            },
            reason: reason.to_string(),
            bytes,
        });
    }
}

pub(crate) fn record_worktree(store: &Store, run: RunId, path: &Path) -> io::Result<()> {
    let admin = git_directory(path).map_err(io::Error::other)?;
    let identity = worktree_identity(path)?;
    store
        .connection
        .execute(
            "INSERT INTO run_retention (run_id, worktree, git_dir, worktree_identity)
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(run_id) DO UPDATE SET
         worktree = excluded.worktree, git_dir = excluded.git_dir,
         worktree_identity = excluded.worktree_identity",
            params![run.get(), path.to_str(), admin.to_str(), identity],
        )
        .map_err(io::Error::other)?;
    Ok(())
}

pub(crate) fn record_artifacts(store: &Store, run: RunId, path: &Path) -> io::Result<()> {
    store
        .connection
        .execute(
            "UPDATE run_retention SET artifacts_identity = ?2 WHERE run_id = ?1",
            params![run.get(), identity(&fs::symlink_metadata(path)?)],
        )
        .map_err(io::Error::other)?;
    Ok(())
}

// Preserve unfinished work before a fresh dispatch. Only move directories
// whose identities still match those recorded by the previous dispatch.
pub(crate) fn archive_held_work(
    store: &Store,
    id: RunId,
    source: &Path,
    state: &Path,
) -> Result<Option<PathBuf>> {
    held_work(store, id, source, state, HeldWork::ArchiveAll)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeldWork {
    Verify,
    ArchiveTree,
    ArchiveAll,
}

// On a provider retry keep the earlier round evidence at its original paths.
pub(crate) fn held_work(
    store: &Store,
    id: RunId,
    source: &Path,
    state: &Path,
    action: HeldWork,
) -> Result<Option<PathBuf>> {
    let root = state.canonicalize()?;
    let name = format!("run-{}", id.get());
    let paths = Cleanup {
        store,
        root: &root,
        id,
        version: schema_version(&store.connection)?,
        cutoff: None,
        checkout: root.join("worktrees").join(&name),
        artifacts: root.join("artifacts").join(&name),
    };
    let tree = inside(&root, &paths.checkout)?.is_some();
    let artifacts = inside(&root, &paths.artifacts)?;
    if action != HeldWork::ArchiveAll {
        ensure!(tree, "checkpoint worktree missing");
        ensure!(artifacts.is_some(), "checkpoint artifacts missing");
    }
    if !tree && artifacts.is_none() {
        return Ok(None);
    }
    let owner = paths.ownership()?;
    if tree {
        ensure!(
            owner.worktree.as_deref().map(Path::new) == Some(paths.checkout.as_path())
                && owner.git_dir.as_deref().map(Path::new)
                    == Some(git_directory(&paths.checkout)?.as_path())
                && owner.worktree_identity == Some(worktree_identity(&paths.checkout)?),
            "held checkout no longer matches its recorded worktree"
        );
    }
    ensure!(
        artifacts.is_none() || artifacts.as_ref().map(identity) == owner.artifacts_identity,
        "held artifacts no longer match their record"
    );
    if action == HeldWork::Verify {
        return Ok(None);
    }
    let archive = tempfile::Builder::new()
        .prefix(&format!("{name}-held-"))
        .tempdir_in(&root)?
        .keep();
    if tree {
        let destination = archive.join("worktree");
        crate::git::output(
            source,
            &[
                "worktree",
                "move",
                "--",
                paths.checkout.to_str().context("invalid checkout path")?,
                destination.to_str().context("invalid archive path")?,
            ],
        )?;
    }
    if action == HeldWork::ArchiveAll && artifacts.is_some() {
        fs::rename(paths.artifacts, archive.join("artifacts"))?;
        crate::workflow::review_saved::remove_records(&archive.join("artifacts"));
    }
    Ok(Some(archive.strip_prefix(&root)?.to_owned()))
}

/// Preview or apply the configured retention policy to local run data.
///
/// # Errors
/// Returns an error if the state directory or run database cannot be safely read.
pub fn run(state: &Path, days: Option<u32>, apply: bool) -> Result<Report> {
    with_history(state, days, apply, None)
}

/// Include private history documents when the operator configured their retention.
///
/// # Errors
/// Returns an error if cleanup or history cannot be accessed safely.
pub fn with_history(
    state: &Path,
    days: Option<u32>,
    apply: bool,
    settings: Option<&crate::history::Retention>,
) -> Result<Report> {
    let mut history = crate::history::Cleanup::default();
    let mut report = Report {
        history_details: settings.map(|_| 0),
        dry_run: !apply,
        bytes: 0,
        paths: Vec::new(),
        summary: Vec::new(),
    };
    let Some(directory) = metadata(state)? else {
        return Ok(report);
    };
    ensure!(
        directory.is_dir(),
        "Factory state must be a directory, without a symlink"
    );
    let root = state.canonicalize()?;
    let database = root.join("factory.sqlite3");
    let Some(file) = inside(&root, &database)? else {
        return Ok(report);
    };
    ensure!(file.is_file(), "Factory database is not a regular file");
    for name in [
        "factory.sqlite3-journal",
        "factory.sqlite3-wal",
        "factory.sqlite3-shm",
    ] {
        if let Some(file) = inside(&root, &root.join(name))? {
            ensure!(file.is_file(), "invalid SQLite sidecar {name}");
        }
    }
    let store = Store::open_for_cleanup(&database)?;
    let version = schema_version(&store.connection)?;
    let now = SystemTime::now();
    let cutoff =
        days.and_then(|days| now.checked_sub(Duration::from_secs(u64::from(days) * 86_400)));
    let mut query = store
        .connection
        .prepare("SELECT id FROM runs ORDER BY id")?;
    let ids = query
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    drop(query);
    for value in ids {
        let id = RunId::new(value)?;
        let name = format!("run-{value}");
        let cleanup = Cleanup {
            store: &store,
            root: &root,
            version,
            cutoff,
            id,
            checkout: root.join("worktrees").join(&name),
            artifacts: root.join("artifacts").join(name),
        };
        cleanup.process(&mut report, &mut history);
    }
    report.history_details = history.complete(&store, settings, apply)?;
    report.summary = summarize(&report.paths);
    Ok(report)
}

struct Cleanup<'a> {
    store: &'a Store,
    root: &'a Path,
    version: u32,
    cutoff: Option<SystemTime>,
    id: RunId,
    checkout: PathBuf,
    artifacts: PathBuf,
}

#[derive(Default)]
struct Ownership {
    worktree: Option<String>,
    git_dir: Option<String>,
    worktree_identity: Option<String>,
    artifacts_identity: Option<String>,
    changed_at: Option<i64>,
}

struct Eligible {
    reason: &'static str,
    common: Option<PathBuf>,
}

impl Cleanup<'_> {
    fn process(&self, report: &mut Report, history: &mut crate::history::Cleanup) {
        let _lease = match self.store.lock_existing_workflow(self.id) {
            Ok(lease) => lease,
            Err(error) => {
                self.keep_paths(report, &format!("workflow lease unavailable: {error}"));
                return;
            }
        };
        let eligible = match self.inspect() {
            Ok(eligible) => eligible,
            Err(error) => {
                self.keep_paths(report, &error.to_string());
                return;
            }
        };
        let logs = match self.logs() {
            Ok(logs) => logs,
            Err(error) => {
                self.keep_paths(report, &error.to_string());
                return;
            }
        };
        if eligible.common.is_some() {
            let result = self.clean_worktree(report.dry_run, history);
            match result {
                Ok(bytes) => {
                    report.selected(self.id, self.checkout.clone(), eligible.reason, bytes);
                }
                Err(error) => {
                    report.keep(self.id, self.checkout.clone(), &error.to_string());
                    for log in logs {
                        report.keep(self.id, log.path, "worktree cleanup was refused");
                    }
                    return;
                }
            }
        }
        for log in logs {
            match self.clean_log(&log, report.dry_run, history) {
                Ok(bytes) => report.selected(self.id, log.path, eligible.reason, bytes),
                Err(error) => report.keep(self.id, log.path, &error.to_string()),
            }
        }
    }

    fn keep_paths(&self, report: &mut Report, reason: &str) {
        // An unsafe ancestor is itself worth reporting, and must not be traversed.
        if !matches!(inside(self.root, &self.checkout), Ok(None)) {
            report.keep(self.id, self.checkout.clone(), reason);
        }
        if !matches!(inside(self.root, &self.artifacts), Ok(None)) {
            report.keep(self.id, self.artifacts.clone(), reason);
        }
    }

    fn ownership(&self) -> Result<Ownership> {
        if let Some(name) = self.store.open_change_set(self.id)? {
            bail!("run belongs to open change set {name}");
        }
        if self.version < RETENTION_VERSION {
            return Ok(Ownership::default());
        }
        Ok(self
            .store
            .connection
            .query_row(
                "SELECT worktree, git_dir, worktree_identity, artifacts_identity, changed_at
             FROM run_retention WHERE run_id = ?1",
                [self.id.get()],
                |row| {
                    Ok(Ownership {
                        worktree: row.get(0)?,
                        git_dir: row.get(1)?,
                        worktree_identity: row.get(2)?,
                        artifacts_identity: row.get(3)?,
                        changed_at: row.get(4)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    fn inspect(&self) -> Result<Eligible> {
        let cutoff = self
            .cutoff
            .context("retention_days must be set to select paths for cleanup")?;
        ensure!(
            self.version >= 4,
            "this run predates Factory retention evidence"
        );
        let checkout = inside(self.root, &self.checkout)?;
        let artifacts = inside(self.root, &self.artifacts)?;
        let owner = self.ownership()?;
        let db = &self.store.connection;
        let audit = self.store.audit(self.id)?;
        ensure!(
            !audit
                .attempts
                .iter()
                .any(|attempt| attempt.status == "running" || attempt.status == "interrupted"),
            "an unfinished attempt needs recovery"
        );
        ensure!(
            audit.slot.is_none() && audit.held_resources.is_empty(),
            "recorded resources need recovery"
        );
        let worker = self.artifacts.with_extension("worker.json");
        ensure!(
            inside(self.root, &worker)?.is_none(),
            "recorded worker needs recovery"
        );
        let review_path: Option<String> = db
            .query_row(
                "SELECT worktree FROM reviews WHERE run_id = ?1",
                [self.id.get()],
                |row| row.get(0),
            )
            .optional()?;
        let current = owner.worktree.as_deref().or(review_path.as_deref());
        ensure!(
            current.map(Path::new) == Some(self.checkout.as_path()),
            "no matching Factory worktree record"
        );
        if let Some(directory) = artifacts {
            ensure!(directory.is_dir(), "run artifacts path is not a directory");
            if let Some(recorded) = &owner.artifacts_identity {
                ensure!(
                    *recorded == identity(&directory),
                    "run artifacts directory no longer matches its record"
                );
            } else {
                ensure!(
                    owner.worktree.is_none() && review_path.is_some(),
                    "no matching Factory artifacts record"
                );
            }
        }
        let (successor, activity, approval): (bool, Option<i64>, Option<i64>) = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM run_coordination WHERE predecessor = ?1),
                    MAX(unixepoch(finished_at)),
                    (SELECT MAX(unixepoch(recorded_at)) FROM approvals WHERE run_id = ?1)
             FROM attempts WHERE run_id = ?1",
            [self.id.get()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let reason = match audit.run.status {
            RunStatus::Approved => {
                self.check_integration(&audit, cutoff)?;
                "approved and integrated"
            }
            RunStatus::Cancelled => "cancelled",
            RunStatus::ChangesRequired if successor => {
                ensure!(
                    owner.changed_at.is_some(),
                    "supersession date is unavailable for the retention check"
                );
                "superseded"
            }
            _ => bail!("run has no finished status eligible for retention"),
        };
        let latest = activity.max(owner.changed_at).max(approval);
        ensure!(
            latest.is_some_and(|seconds| {
                u64::try_from(seconds)
                    .ok()
                    .and_then(|value| UNIX_EPOCH.checked_add(Duration::from_secs(value)))
                    .is_some_and(|when| when < cutoff)
            }),
            "run activity is within retention or its date is unavailable"
        );
        let common = if let Some(directory) = checkout {
            ensure!(directory.is_dir(), "recorded worktree is not a directory");
            Some(self.check_worktree(
                &owner,
                audit.review.as_ref().map(|review| review.revision.as_str()),
            )?)
        } else {
            None
        };
        Ok(Eligible { reason, common })
    }

    fn check_integration(&self, audit: &crate::audit::RunAudit, cutoff: SystemTime) -> Result<()> {
        let path = self.artifacts.join("integration.json");
        let meta = inside(self.root, &path)?.context("no integration receipt")?;
        ensure!(meta.modified()? < cutoff, "integration is within retention");
        let receipt: IntegrationReceipt = read_json(self.root, &path)?;
        let issue = self.store.issue_binding(self.id)?;
        let review = audit.review.as_ref().context("no current review")?;
        ensure!(
            receipt.revision.as_str() == review.revision
                && issue.as_deref() == Some(receipt.issue.as_str())
                && audit
                    .approvals
                    .iter()
                    .any(|approval| approval.attempt == review.attempt
                        && approval.revision == review.revision
                        && approval.policy == review.policy),
            "integration receipt does not match the approved review"
        );
        ensure!(
            receipt
                .pull_request
                .is_none_or(|pr| matches!(pr.state, PullRequestState::Merged)),
            "integration pull request has not merged"
        );
        ensure!(
            !matches!(
                audit.dit_publication,
                Some(crate::audit::PublicationStatus::Pending)
            ),
            "approval publication is pending"
        );
        Ok(())
    }

    fn check_worktree(&self, owner: &Ownership, tested: Option<&str>) -> Result<PathBuf> {
        let admin = git_directory(&self.checkout)?;
        if owner.worktree.is_some() {
            ensure!(
                owner.git_dir.as_deref().map(Path::new) == Some(admin.as_path())
                    && owner.worktree_identity.as_deref()
                        == Some(worktree_identity(&self.checkout)?.as_str()),
                "worktree no longer matches its Factory record"
            );
        }
        let common = admin
            .parent()
            .filter(|path| path.ends_with("worktrees"))
            .and_then(Path::parent)
            .context("checkout is not a linked worktree")?;
        ensure!(
            inside(Path::new("/"), &admin)?.is_some_and(|directory| directory.is_dir()),
            "Git worktree registration is not a directory"
        );
        ensure!(
            resolve_pointer(&admin, &read_file(&admin.join("commondir"))?).as_deref()
                == Some(common),
            "unexpected Git common directory"
        );
        ensure!(
            resolve_pointer(&admin, &read_file(&admin.join("gitdir"))?).as_deref()
                == Some(self.checkout.join(".git").as_path()),
            "Git registration does not point to the recorded worktree"
        );
        let registered = git(
            self.root,
            common,
            None,
            &["worktree", "list", "--porcelain", "-z"],
        )?;
        ensure!(
            detached_registration(&registered, &self.checkout),
            "Git worktree is not a registered, unlocked detached checkout"
        );

        let checkout = Some(self.checkout.as_path());
        let head = git(
            self.root,
            &admin,
            checkout,
            &["rev-parse", "--verify", "HEAD"],
        )?;
        let revision = std::str::from_utf8(&head)?.trim_end();
        ensure!(
            tested.is_none_or(|tested| tested == revision),
            "worktree HEAD differs from its tested revision"
        );
        let status = git(
            self.root,
            &admin,
            checkout,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
                "--ignore-submodules=all",
                "--no-renames",
            ],
        )?;
        let index = git(
            self.root,
            &admin,
            checkout,
            &["ls-files", "-v", "--stage", "-z"],
        )?;
        ensure!(
            status.is_empty()
                && index
                    .split(|byte| *byte == 0)
                    .filter(|line| !line.is_empty())
                    .all(|line| line.starts_with(b"H ") && !line.starts_with(b"H 160000 ")),
            "worktree contains uncommitted files or index entries requiring manual inspection"
        );
        let branches = git(
            self.root,
            common,
            None,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "--count=1",
                "--contains",
                revision,
                "refs/heads/",
            ],
        )?;
        ensure!(
            !branches.is_empty(),
            "no branch contains the worktree revision"
        );
        Ok(common.to_path_buf())
    }

    fn clean_worktree(&self, dry_run: bool, history: &mut crate::history::Cleanup) -> Result<u64> {
        let device = fs::symlink_metadata(&self.checkout)?.dev();
        let bytes = tree_bytes(&self.checkout, device)?;
        if !dry_run {
            let common = self
                .inspect()?
                .common
                .context("worktree disappeared before cleanup")?;
            history.remove(&self.store.path, || {
                git(
                    self.root,
                    &common,
                    None,
                    &[
                        "worktree",
                        "remove",
                        "--",
                        self.checkout
                            .to_str()
                            .context("worktree path is not UTF-8")?,
                    ],
                )
            })?;
        }
        Ok(bytes)
    }

    fn logs(&self) -> Result<Vec<Log>> {
        let mut logs = Vec::new();
        if inside(self.root, &self.artifacts)?.is_none() {
            return Ok(logs);
        }
        for directory in std::iter::once(self.artifacts.clone())
            .chain(std::iter::once(self.artifacts.join("baseline")))
            .chain((1..=9).map(|round| self.artifacts.join(format!("round-{round}"))))
        {
            if inside(self.root, &directory)?.is_none() {
                continue;
            }
            for entry in fs::read_dir(&directory)? {
                let receipt = entry?.path();
                for path in self.outputs_for(&receipt)? {
                    logs.push(Log {
                        path,
                        receipt: receipt.clone(),
                    });
                }
            }
        }
        logs.sort_unstable_by(|left, right| left.path.cmp(&right.path));
        Ok(logs)
    }

    fn outputs_for(&self, receipt: &Path) -> Result<Vec<PathBuf>> {
        let Some(stem) = receipt.file_stem().and_then(std::ffi::OsStr::to_str) else {
            return Ok(Vec::new());
        };
        let gate = ["gate-", "repeat-", "base-"]
            .iter()
            .find_map(|prefix| stem.strip_prefix(*prefix))
            .is_some_and(|index| {
                !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
            });
        let completion = matches!(stem, "completion" | "slot-prepare" | "slot-remove")
            && receipt.parent() == Some(self.artifacts.as_path());
        if receipt.extension().is_none_or(|ext| ext != "json") || !(gate || completion) {
            return Ok(Vec::new());
        }
        if inside(self.root, receipt)?.is_none() {
            return Ok(Vec::new());
        }
        let value: LogReference = read_json(self.root, receipt)?;
        let mut outputs = Vec::new();
        if gate && let Some(browser) = value.browser {
            let gallery = receipt.with_file_name("browser.html");
            if metadata(&gallery)?.is_some() {
                outputs.push(gallery);
            }
            for shot in browser.screenshots {
                let numbers = shot
                    .file
                    .strip_prefix("browser-after-")
                    .or_else(|| shot.file.strip_prefix("browser-base-"))
                    .and_then(|name| name.strip_suffix(".png"))
                    .and_then(|pair| pair.split_once('-'));
                ensure!(
                    numbers.is_some_and(|(page, width)| [page, width]
                        .iter()
                        .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))),
                    "invalid browser image name"
                );
                let file = receipt.with_file_name(shot.file);
                if metadata(&file)?.is_some() {
                    outputs.push(file);
                }
            }
        }
        let Some(name) = value.output_artifact else {
            return Ok(outputs);
        };
        ensure!(
            Path::new(&name)
                .file_name()
                .is_some_and(|leaf| leaf == name.as_str())
                && Path::new(&name).extension().is_some_and(|ext| ext == "log")
                && name
                    .strip_prefix(stem)
                    .is_some_and(|tail| tail.starts_with('-')),
            "invalid log name in {}",
            receipt.display()
        );
        let log = receipt.with_file_name(name);
        // Report a named symlink as a candidate so the operator can see why it was held.
        if metadata(&log)?.is_some() {
            outputs.push(log);
        }
        Ok(outputs)
    }

    fn clean_log(
        &self,
        log: &Log,
        dry_run: bool,
        history: &mut crate::history::Cleanup,
    ) -> Result<u64> {
        let meta = inside(self.root, &log.path)?.context("named log disappeared")?;
        ensure!(meta.is_file(), "named log is not a regular file");
        ensure!(
            self.cutoff
                .is_some_and(|cutoff| meta.modified().is_ok_and(|when| when < cutoff)),
            "log is within retention or its date is unavailable"
        );
        if !dry_run {
            self.inspect()?;
            ensure!(
                self.outputs_for(&log.receipt)?.contains(&log.path),
                "log receipt changed before cleanup"
            );
            let (folder, name) = open_parent(self.root, &log.path)?;
            let latest = open_file_at(&folder, name)?.metadata()?;
            ensure!(
                latest.is_file()
                    && identity(&latest) == identity(&meta)
                    && latest.modified()? == meta.modified()?,
                "named log changed before cleanup"
            );
            history.remove(&self.store.path, || {
                Ok(unlinkat(&folder, name, UnlinkatFlags::NoRemoveDir)?)
            })?;
        }
        Ok(file_bytes(&meta))
    }
}

struct Log {
    path: PathBuf,
    receipt: PathBuf,
}

#[derive(Deserialize)]
struct LogReference {
    output_artifact: Option<String>,
    browser: Option<BrowserReference>,
}

#[derive(Deserialize)]
struct BrowserReference {
    screenshots: Vec<ImageReference>,
}

#[derive(Deserialize)]
struct ImageReference {
    file: String,
}

fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn inside(root: &Path, path: &Path) -> Result<Option<Metadata>> {
    let mut current = root.to_path_buf();
    let mut result = None;
    for component in path.strip_prefix(root)?.components() {
        let Component::Normal(part) = component else {
            bail!("path is outside Factory state")
        };
        current.push(part);
        let Some(meta) = metadata(&current)? else {
            return Ok(None);
        };
        ensure!(!meta.is_symlink(), "symlink at {}", current.display());
        result = Some(meta);
    }
    Ok(result)
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    evidence_bytes(file, path)
}

fn open_parent<'a>(root: &Path, path: &'a Path) -> Result<(File, &'a std::ffi::OsStr)> {
    let relative = path.strip_prefix(root)?;
    let mut parts = relative.components();
    let Some(Component::Normal(name)) = parts.next_back() else {
        bail!("invalid artifact path")
    };
    let mut folder = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
        .open(root)?;
    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    for part in parts {
        let Component::Normal(directory) = part else {
            bail!("invalid artifact directory")
        };
        folder = File::from(openat(&folder, directory, flags, Mode::empty())?);
    }
    Ok((folder, name))
}

fn open_file_at(folder: &File, name: &std::ffi::OsStr) -> Result<File> {
    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
    Ok(File::from(openat(folder, name, flags, Mode::empty())?))
}

fn evidence_bytes(file: File, path: &Path) -> Result<Vec<u8>> {
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= EVIDENCE_LIMIT,
        "invalid evidence file {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(EVIDENCE_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        u64::try_from(bytes.len())? <= EVIDENCE_LIMIT,
        "evidence file is too large"
    );
    Ok(bytes)
}

pub(crate) fn read_evidence(root: &Path, path: &Path) -> Result<Vec<u8>> {
    let (folder, name) = open_parent(root, path)?;
    evidence_bytes(open_file_at(&folder, name)?, path)
}

fn read_json<T: serde::de::DeserializeOwned>(root: &Path, path: &Path) -> Result<T> {
    serde_json::from_slice(&read_evidence(root, path)?)
        .with_context(|| format!("invalid evidence in {}", path.display()))
}

fn resolve_pointer(parent: &Path, bytes: &[u8]) -> Option<PathBuf> {
    let line = bytes.strip_suffix(b"\n")?;
    if line.is_empty() || line.contains(&0) {
        return None;
    }
    let path = parent.join(std::ffi::OsStr::from_bytes(line));
    let mut resolved = PathBuf::new();
    for component in path.components() {
        if component == Component::ParentDir {
            if !resolved.pop() {
                return None;
            }
        } else {
            resolved.push(component);
        }
    }
    Some(resolved)
}

fn git_directory(checkout: &Path) -> Result<PathBuf> {
    let pointer = read_file(&checkout.join(".git"))?;
    let admin = pointer
        .strip_prefix(b"gitdir: ")
        .and_then(|bytes| resolve_pointer(checkout, bytes))
        .context("checkout has no linked Git registration")?;
    Ok(admin)
}

pub(crate) fn identity(meta: &Metadata) -> String {
    format!("{}:{}", meta.dev(), meta.ino())
}

fn worktree_identity(path: &Path) -> io::Result<String> {
    Ok(format!(
        "{}:{}",
        identity(&fs::symlink_metadata(path)?),
        identity(&fs::symlink_metadata(path.join(".git"))?)
    ))
}

fn file_bytes(meta: &Metadata) -> u64 {
    if meta.is_dir() || meta.nlink() == 1 {
        meta.blocks().saturating_mul(512)
    } else {
        0
    }
}

fn tree_bytes(path: &Path, device: u64) -> Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.dev() == device,
        "worktree contains a separate filesystem at {}",
        path.display()
    );
    let mut bytes = file_bytes(&meta);
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            bytes = bytes.saturating_add(tree_bytes(&entry?.path(), device)?);
        }
    }
    Ok(bytes)
}

fn detached_registration(list: &[u8], checkout: &Path) -> bool {
    list.split(|byte| *byte == 0)
        .collect::<Vec<_>>()
        .split(|line| line.is_empty())
        .any(|record| {
            record
                .first()
                .and_then(|line| line.strip_prefix(b"worktree "))
                == Some(checkout.as_os_str().as_bytes())
                && record.contains(&b"detached".as_slice())
                && !record
                    .iter()
                    .any(|line| line.starts_with(b"locked") || line.starts_with(b"prunable"))
        })
}

fn git(root: &Path, admin: &Path, checkout: Option<&Path>, args: &[&str]) -> Result<Vec<u8>> {
    let make = || {
        let mut command = Command::new("git");
        command.current_dir(root);
        for (key, _) in std::env::vars_os().filter(|(key, _)| key.as_bytes().starts_with(b"GIT_")) {
            command.env_remove(key);
        }
        command
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "--no-optional-locks",
                "--no-replace-objects",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "submodule.recurse=false",
                "--git-dir",
            ])
            .arg(admin);
        if let Some(checkout) = checkout {
            command.arg("--work-tree").arg(checkout);
        }
        command
    };
    let output = crate::git::guarded(make, args)?.output()?;
    ensure!(
        output.status.success(),
        "Git {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(output.stdout)
}
