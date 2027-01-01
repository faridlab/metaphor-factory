//! Local workspaces only. Never refresh or push a shared tracker here.
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Job, LocalLease, Store, model_policy};
use crate::{dit, limits, secret_scan::Scanner, supervisor, worktree};

fn command(job: &Job<'_>, args: &[&str]) -> Result<String> {
    let name = job
        .repo
        .tracker
        .as_deref()
        .context("no weekly tracker configured")?;
    ensure!(model_policy::valid_id(name), "invalid weekly tracker");
    let timeout = job
        .deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(15));
    ensure!(!timeout.is_zero(), "weekly time limit");
    let mut child = Command::new("dit");
    child
        .args(["-W", name])
        .args(args)
        .env_remove("DIT_WORKSPACE")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR");
    let result = supervisor::capture(child, timeout, &AtomicBool::new(false))?;
    ensure!(result.status.success(), "DIT command failed");
    Ok(String::from_utf8(result.stdout)?)
}

pub(super) fn publish(job: &Job<'_>, store: &Store, row: &mut Value) {
    let mut errors = Vec::new();
    if let Some(failures) = row["failures"].as_array_mut() {
        for failure in failures {
            match file(job, store, failure) {
                Ok(handle) => failure["issue"] = json!(handle),
                Err(error) => errors.push(json!(format!("DIT filing needs attention: {error}"))),
            }
        }
    }
    if let Some(decisions) = row["decisions"].as_array_mut() {
        for error in errors {
            if !decisions.contains(&error) {
                decisions.push(error);
            }
        }
    }
}

fn file(job: &Job<'_>, store: &Store, failure: &Value) -> Result<String> {
    store.check_schedule()?;
    let location = command(job, &["workspace", "current"])?;
    let (_, path) = location
        .trim_end()
        .split_once(' ')
        .context("unknown tracker location")?;
    let root = Path::new(path.trim_start()).canonicalize()?;
    ensure!(
        root.join(".dit/config.yaml").is_file()
            && !root.starts_with(&job.source)
            && worktree::common_directory(&root)? != worktree::common_directory(&job.source)?,
        "weekly DIT writes require a separate tracker"
    );
    let _lease =
        LocalLease::open(&worktree::common_directory(&root)?.join("metaphor-factory-dit.lock"))?;
    let key = failure["fingerprint"]
        .as_str()
        .context("missing fingerprint")?;
    ensure!(
        key.len() == 64 && key.bytes().all(|ch| ch.is_ascii_hexdigit()),
        "invalid fingerprint"
    );
    let marker = format!("FactoryWeekly{key}");
    let occurrence = format!("Occurrence week {}", job.batch.week);
    let title = format!(
        "Weekly failure in {} / {}",
        job.name,
        failure["gate"].as_str().context("missing gate")?
    );
    let detail = format!(
        "{occurrence}\nTested {}. First bad commit {}.",
        job.revision.as_str(),
        failure["first_bad"].as_str().context("missing diagnosis")?
    );
    Scanner::default().check("weekly title", &title)?;
    Scanner::default().check("weekly occurrence", &detail)?;
    let listing = command(job, &["list", &format!("~ \"{marker}\"")])?;
    let mut lines = listing.lines();
    match (lines.next(), lines.next(), lines.next()) {
        (Some("0 issues"), None, None) => {
            let created = command(
                job,
                &[
                    "issue",
                    "new",
                    "--status",
                    "backlog",
                    "--body",
                    &format!("{marker}\n{detail}"),
                    &title,
                ],
            )?;
            store.created_issue(limits::clock(&store.connection)?)?;
            Ok(dit::proposal_handle(&created)?)
        }
        (Some(hit), Some("1 issue"), None) => {
            let handle = dit::proposal_handle(hit)?;
            let page = command(job, &["issue", "show", &handle])?;
            ensure!(
                page.lines().any(|s| s.trim() == marker),
                "unconfirmed DIT marker"
            );
            if !page.contains(&occurrence) {
                command(job, &["issue", "comment", &handle, &detail])?;
            }
            Ok(handle)
        }
        _ => anyhow::bail!("ambiguous DIT marker search"),
    }
}

pub(super) fn inactive(job: &Job<'_>, store: &Store) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let Some(name) = &job.repo.tracker else {
        return Ok(items);
    };
    let listing = command(job, &["list"])?;
    for line in listing
        .lines()
        .filter(|line| line.split_whitespace().any(|word| word == "in_progress"))
    {
        let handle = dit::proposal_handle(line)?;
        let page = command(job, &["issue", "show", &handle])?;
        let updated = page
            .lines()
            .find_map(|line| line.split_once("updated:"))
            .and_then(|(_, tail)| tail.split_whitespace().next())
            .context("missing DIT activity date")?;
        let stale: bool = store.connection.query_row(
            "SELECT coalesce(unixepoch(?1)<unixepoch('now','-7 days'),0)",
            [updated],
            |row| row.get(0),
        )?;
        if stale {
            items.push(json!({"command":["dit","-W",name,"issue","show",handle],
                "reason":"In progress without an update for seven days. Check with the assignee."}));
        }
    }
    Ok(items)
}
