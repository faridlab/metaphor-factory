use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Job, Operator, Store, fs, git, save, tracker};
use crate::{clean, extensions, secret_scan::Scanner, supervisor, worktree::Worktree};

pub(super) fn inspect(
    job: &Job<'_>,
    store: &Store,
    cancel: &AtomicBool,
    row: &mut Value,
    decisions: &mut Vec<String>,
) {
    match dependencies(job, cancel) {
        Ok(updates) => row["updates"] = json!(updates),
        Err(error) => decisions.push(format!("Dependency report: {error}")),
    }
    match inventory(job) {
        Ok(proposals) => row["cleanup"] = proposals,
        Err(error) => decisions.push(format!("Git inventory: {error}")),
    }
    match tracker::inactive(job, store) {
        Ok(items) => row["inactive"] = json!(items),
        Err(error) => decisions.push(format!("Issue inventory: {error}")),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Update {
    package: String,
    from: String,
    to: String,
    notes: String,
}

fn version(text: &str) -> Option<[u32; 3]> {
    let mut fields = text.split('.');
    let parts = [
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
    ];
    fields.next().is_none().then_some(parts)
}

fn dependencies(job: &Job<'_>, cancel: &AtomicBool) -> Result<Vec<Value>> {
    let Some(args) = &job.repo.dependencies else {
        return Ok(Vec::new());
    };
    job.available()?;
    let (program, arguments) = args.split_first().context("empty dependency command")?;
    let executable = Path::new(program);
    ensure!(
        executable.is_absolute()
            && extensions::operator_file(executable)
            && !matches!(
                executable.file_name().and_then(|p| p.to_str()),
                Some("sh" | "bash" | "dash" | "zsh" | "fish" | "env")
            ),
        "expected an absolute operator-owned dependency tool"
    );
    let temp = tempfile::tempdir_in(&job.directory)?;
    let copy = Worktree::private_copy(&job.source, &job.revision, temp.path(), None)?;
    copy.link_targets(&job.revision, &job.policy.document.write_paths)?;
    let mut cmd = Command::new(program);
    cmd.args(arguments)
        .current_dir(copy.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("CARGO_NET_OFFLINE", "true")
        .env("npm_config_offline", "true")
        .env("GIT_NO_LAZY_FETCH", "1");
    let result = supervisor::capture(cmd, Duration::from_secs(30), cancel)?;
    ensure!(result.status.success(), "dependency command failed");
    Scanner::default().check("dependency output", std::str::from_utf8(&result.stdout)?)?;
    let candidates: Vec<Update> = serde_json::from_slice(&result.stdout)?;
    ensure!(candidates.len() <= 100, "too many dependency candidates");
    let mut updates = Vec::new();
    for (index, item) in candidates.iter().enumerate() {
        let mut proposal = json!({"package":item.package,"from":item.from,"to":item.to,
            "summary":item.notes.lines().next().unwrap_or_default().chars().take(200).collect::<String>()});
        if let (Some(old), Some(new)) = (version(&item.from), version(&item.to))
            && old[..2] == new[..2]
            && old < new
            && !item.notes.trim().is_empty()
        {
            let task = job.directory.join(format!("update-{index}.json"));
            save(
                &task,
                &json!({"action":"dependency_update","base":job.revision,"untrusted_data":item}),
            )?;
            proposal["task"] = json!(task);
        }
        updates.push(proposal);
    }
    Ok(updates)
}

fn inventory(job: &Job<'_>) -> Result<Value> {
    let root = &job.source;
    let revision = job.revision.as_str();
    let mut merged = git::text(
        root,
        &[
            "for-each-ref",
            "--format=%(refname:strip=2)",
            "--merged",
            revision,
            "refs/heads",
        ],
    )?
    .lines()
    .map(str::to_owned)
    .collect::<BTreeSet<_>>();
    merged.remove(&job.repo.branch);
    let mut look = Vec::new();
    let mut trees = Vec::new();
    let listing = git::text(root, &["worktree", "list", "--porcelain", "-z"])?;
    for (index, block) in listing.split("\0\0").filter(|s| !s.is_empty()).enumerate() {
        ensure!(Instant::now() < job.deadline, "time limit");
        let field = |key: &str| block.split('\0').find_map(|s| s.strip_prefix(key));
        let path = Path::new(field("worktree ").context("unreadable Git worktree")?);
        let branch = field("branch refs/heads/");
        if let Some(name) = branch {
            merged.remove(name);
        }
        let status = git::text(
            path,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--ignored",
                "--ignore-submodules=all",
            ],
        );
        let without_submodules = git::text(path, &["ls-files", "--stage", "-z"])
            .is_ok_and(|files| files.split('\0').all(|entry| !entry.starts_with("160000 ")));
        if !status.is_ok_and(|text| text.is_empty()) || !without_submodules {
            look.push(json!({"command":["git","-C",path,"status","--ignored"],"reason":"Uncommitted or ignored work, submodules or unreadable checkout"}));
            continue;
        }
        if index == 0
            || path == root
            || branch == Some(job.repo.branch.as_str())
            || block.contains("\0locked")
        {
            continue;
        }
        if let Some(head) = field("HEAD ")
            && git::output(root, &["merge-base", "--is-ancestor", head, revision]).is_ok()
        {
            trees.push(json!({"command":["git","-C",root,"worktree","remove","--",path],
                "reason":format!("Clean linked worktree at {head}, already included in {revision}")}));
        }
    }
    let branches: Vec<_> = merged
        .iter()
        .map(|name| {
            json!({
                "command":["git","-C",root,"branch","-d","--",name],
                "reason":format!("Merged into {revision} and not checked out")
            })
        })
        .collect();
    Ok(json!({"worktrees":trees,"branches":branches,"look_first":look}))
}

fn images(operator: &Operator<'_>, deadline: Instant) -> Result<Vec<Value>> {
    let Some(worker) = operator.worker else {
        return Ok(Vec::new());
    };
    let timeout = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(10));
    ensure!(!timeout.is_zero(), "time limit");
    let temp = tempfile::tempdir()?;
    let (mut command, pinned, socket) = worker.image_inventory(temp.path())?;
    let runtime = command.get_program().to_owned();
    let endpoint = format!("unix://{}", socket.display());
    command.args([
        "image",
        "ls",
        "--filter",
        "dangling=true",
        "--no-trunc",
        "--quiet",
    ]);
    let output = supervisor::capture(command, timeout, &AtomicBool::new(false))?;
    ensure!(output.status.success(), "image inventory unavailable");
    let mut proposals = Vec::new();
    for id in std::str::from_utf8(&output.stdout)?.lines() {
        if id != pinned
            && id
                .strip_prefix("sha256:")
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            proposals.push(json!({"command":[Path::new(&runtime),"--host",endpoint,"image","rm",id],
                "reason":"Dangling local image outside the worker pin. Check for stopped containers first."}));
        }
    }
    Ok(proposals)
}

pub(super) fn factory(operator: &Operator<'_>, deadline: Instant) -> Result<Value> {
    let images = images(operator, deadline).map_or_else(
        |e| json!({"look_first":e.to_string()}),
        |items| json!(items),
    );
    let retention = clean::run(operator.state, operator.retention_days, false)?;
    let mut previews = Vec::new();
    let root = operator.state.join("previews");
    // The ordinary preview list reclaims abandoned copies. Only read their receipts here.
    if root.try_exists()? {
        for entry in fs::read_dir(root)? {
            let dir = entry?.path();
            if let Some(run) = dir
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<i64>().ok())
                && run > 0
            {
                previews.push(json!({"command":["metaphor-factory","--config",operator.config,"preview","stop",run.to_string()],
                    "reason":"Registered local preview. Confirm it is no longer needed."}));
            }
        }
    }
    Ok(
        json!({"images":images,"retention":retention,"command":["metaphor-factory","--config",operator.config,"clean","--apply"],
        "reason":"Only paths marked remove passed the retention checks","previews":previews}),
    )
}
