use std::collections::VecDeque;
use std::io::{self, Write};
use std::num::NonZeroU16;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::json;

use metaphor_factory::{
    audit::PublicationStatus,
    dit::{DitError, Tracker},
    gates::GateError,
    queue::{QueueHold, QueueRequest},
    run::{RunId, RunStatus},
    shared_dit::{SharedConfig, SharedTracker},
    store::Store,
    workflow::WorkflowError,
    worktree::WorktreeError,
};

use crate::execution::{Prepared, cancellation};
use crate::{Config, ExecuteArgs, ExecutionSpec, write_json};

#[derive(Subcommand)]
pub(crate) enum View {
    /// Enqueue the scoped inputs for a registered run.
    Enqueue(ExecuteArgs),
    /// Dispatch queued runs in one pass or watch for more work.
    Work {
        /// Maximum independent runs per local pass.
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=16))]
        jobs: u8,
        /// Keep checking for newly queued or ready runs until cancelled.
        #[arg(long)]
        watch: bool,
        /// Seconds between passes when watching. Defaults to 15.
        #[arg(long, requires = "watch")]
        every: Option<NonZeroU16>,
    },
    /// Display queue entries and their current state.
    List,
    /// Display revisions awaiting approval, requested changes, or DIT publication.
    Decisions,
}

#[derive(Deserialize, Serialize)]
struct Request {
    spec: ExecutionSpec,
    fingerprint: [u8; 32],
    tracker_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared: Option<SharedRequest>,
}

#[derive(Deserialize, Serialize)]
struct SharedRequest {
    config: SharedConfig,
    actor: String,
}

impl SharedRequest {
    fn open(&self, name: &str) -> Result<SharedTracker, DitError> {
        SharedTracker::open(self.config.clone(), name.to_owned(), self.actor.clone())
    }
}

pub(crate) fn run(view: View, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    match view {
        View::Enqueue(args) => enqueue(args, config, stdout),
        View::Work { jobs, watch, every } => {
            let interval =
                watch.then(|| Duration::from_secs(u64::from(every.map_or(15, NonZeroU16::get))));
            work(config, usize::from(jobs), interval, stdout)
        }
        View::List | View::Decisions => {
            let path = config.database_path();
            let mut entries = if path.try_exists()? {
                Store::open_for_read(&path)?.queue_items()?
            } else {
                Vec::new()
            };
            if matches!(view, View::Decisions) {
                entries.retain(|item| {
                    item.current
                        && (matches!(
                            item.run.status,
                            RunStatus::AwaitingApproval | RunStatus::ChangesRequired
                        ) || matches!(item.dit_publication, Some(PublicationStatus::Pending)))
                });
            }
            write_json(stdout, &entries)
        }
    }
}

fn enqueue(mut args: ExecuteArgs, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    args.spec.policy = args.spec.policy.canonicalize()?;
    args.spec.task = args.spec.task.canonicalize()?;
    let prepared = Prepared::read(&args.spec, config)?;
    let fingerprint = prepared.fingerprint()?;
    let store = Store::open_for_write(&config.database_path())?;
    let record = store.run(args.id)?;
    let tracker = Tracker::Registered(record.task.tracker());
    let (_, path) = tracker.workspace_location()?;
    let tracker_path = path.canonicalize()?;
    let issue = Tracker::Checkout(&tracker_path).issue_id(record.task.issue())?;
    let prior = store.queue_request(args.id)?;
    let shared = match (prior.as_deref(), &config.shared_dit) {
        (Some(prior), _) => {
            let prior: Request = serde_json::from_str(prior)?;
            require_shared_config(config, &prior)?;
            prior.shared
        }
        (None, Some(config)) => {
            let mut nonce = [0_u8; 16];
            getrandom::fill(&mut nonce)
                .map_err(|error| anyhow::anyhow!("cannot assign a claim identity: {error}"))?;
            let actor = format!("factory-{:032x}", u128::from_be_bytes(nonce));
            Some(SharedRequest {
                config: config.clone(),
                actor,
            })
        }
        (None, None) => None,
    };
    let request = Request {
        spec: args.spec,
        fingerprint,
        tracker_path,
        shared,
    };
    let enqueued = store.enqueue_run(args.id, &issue, &serde_json::to_string(&request)?)?;
    write_json(stdout, &json!({ "run_id": args.id, "enqueued": enqueued }))
}

#[derive(Default)]
struct Resources {
    repository: Option<PathBuf>,
    orcargo: bool,
}

impl Resources {
    fn for_request(config: &Config, request: &QueueRequest) -> Self {
        let selected = serde_json::from_str::<Request>(&request.request)
            .ok()
            .and_then(|request| {
                let selected = request.spec.target.resolve(config).ok()?;
                Some(Self {
                    repository: metaphor_factory::worktree::common_directory(
                        &selected.project_root,
                    )
                    .ok(),
                    orcargo: selected.orcargo_target().is_some(),
                })
            });
        selected.unwrap_or_default()
    }

    fn conflicts(&self, other: &Self) -> bool {
        (self.orcargo && other.orcargo)
            || self
                .repository
                .as_ref()
                .is_some_and(|repo| Some(repo) == other.repository.as_ref())
    }
}

fn work(
    config: &Config,
    jobs: usize,
    interval: Option<Duration>,
    mut stdout: impl Write,
) -> anyhow::Result<()> {
    let store = Store::open_for_write(&config.database_path())?;
    let _worker = store.lock_queue()?;
    let cancel = cancellation(true)?;
    loop {
        let failures = work_pass(config, &store, jobs, &cancel, &mut stdout)?;
        let Some(interval) = interval else {
            anyhow::ensure!(!cancel.load(Ordering::Relaxed), "queue worker cancelled");
            anyhow::ensure!(
                failures == 0,
                "{failures} queued workflow(s) reported an error"
            );
            return Ok(());
        };
        let deadline = Instant::now() + interval;
        while !cancel.load(Ordering::Relaxed) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(100)));
        }
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
    }
}

fn work_pass(
    config: &Config,
    store: &Store,
    jobs: usize,
    cancel: &AtomicBool,
    mut stdout: impl Write,
) -> anyhow::Result<usize> {
    let path = config.database_path();
    let mut pending = store
        .queued_requests()?
        .into_iter()
        .map(|entry| {
            let resources = Resources::for_request(config, &entry);
            (entry, resources)
        })
        .collect::<VecDeque<_>>();

    thread::scope(|scope| -> anyhow::Result<usize> {
        let mut active: Vec<(RunId, Resources)> = Vec::new();
        let mut failures = 0;
        let (sender, receiver) = mpsc::channel();
        loop {
            while active.len() < jobs
                && !cancel.load(Ordering::Relaxed)
                && let Some(index) = pending.iter().position(|(_, resource)| {
                    !active.iter().any(|(_, busy)| resource.conflicts(busy))
                })
            {
                let Some((entry, resources)) = pending.remove(index) else {
                    break;
                };
                let id = entry.run;
                active.push((id, resources));
                let sender = sender.clone();
                let path = &path;
                scope.spawn(move || {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let store = Store::open_for_write(path)?;
                        dispatch(config, &store, &entry, cancel)
                    }))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("queue worker thread stopped")));
                    let _ = sender.send((id, result));
                });
            }
            if active.is_empty() {
                return Ok(failures);
            }
            let (id, result) = receiver.recv()?;
            active.retain(|(running, _)| running.get() != id.get());
            if !report_result(store, &mut stdout, id, result)? {
                failures += 1;
            }
        }
    })
}

fn report_result(
    store: &Store,
    mut stdout: impl Write,
    id: RunId,
    result: anyhow::Result<serde_json::Value>,
) -> anyhow::Result<bool> {
    match result {
        Ok(event) => {
            write_json(stdout, &event)?;
            Ok(true)
        }
        Err(error) => {
            write_json(
                io::stderr().lock(),
                &json!({ "run_id": id, "error": error.to_string() }),
            )?;
            write_json(
                &mut stdout,
                &json!({ "run_id": id, "status": store.run(id)?.status, "error": true }),
            )?;
            Ok(false)
        }
    }
}

fn dispatch(
    config: &Config,
    store: &Store,
    entry: &QueueRequest,
    cancel: &AtomicBool,
) -> anyhow::Result<serde_json::Value> {
    let id = entry.run;
    let request: Request = serde_json::from_str(&entry.request)?;
    if require_shared_config(config, &request).is_err() {
        return hold(store, entry, QueueHold::InputsChanged);
    }
    let record = store.run(id)?;
    let tracker = Tracker::Registered(record.task.tracker());
    let current_path = tracker
        .workspace_location()
        .ok()
        .and_then(|(_, path)| path.canonicalize().ok());
    let prepared = Prepared::read(&request.spec, config)
        .and_then(|prepared| Ok((prepared.fingerprint()?, prepared)));
    let prepared = match (prepared, current_path) {
        (Ok((fingerprint, prepared)), Some(path))
            if fingerprint == request.fingerprint && path == request.tracker_path =>
        {
            prepared
        }
        (Ok(_), Some(_)) => return hold(store, entry, QueueHold::InputsChanged),
        _ => return hold(store, entry, QueueHold::InputsUnavailable),
    };
    let shared = request
        .shared
        .as_ref()
        .map(|request| request.open(record.task.tracker()))
        .transpose()?;
    if entry.resume_review {
        let shared = shared
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing shared DIT request"))?;
        return resume_review(store, entry, &prepared, shared, cancel);
    }
    let tracker = shared
        .as_ref()
        .map_or(Tracker::Checkout(&request.tracker_path), Tracker::Shared);
    match prepared.execute(store, id, cancel, Some(&tracker)) {
        Ok(ready) => Ok(json!({
            "run_id": id,
            "status": store.run(id)?.status,
            "tested_revision": ready.tested,
        })),
        Err(error)
            if matches!(
                error.downcast_ref::<WorkflowError>(),
                Some(WorkflowError::Dit(DitError::NotReady(_)))
            ) =>
        {
            Ok(json!({ "run_id": id, "status": "dit_not_ready" }))
        }
        Err(error)
            if matches!(
                error.downcast_ref::<WorkflowError>(),
                Some(WorkflowError::Dit(DitError::SharedUnavailable))
            ) =>
        {
            Ok(json!({ "run_id": id, "status": "dit_unavailable" }))
        }
        Err(error)
            if matches!(
                error.downcast_ref::<WorkflowError>(),
                Some(WorkflowError::Worktree(WorktreeError::Writer(
                    std::fs::TryLockError::WouldBlock
                )))
            ) =>
        {
            hold(store, entry, QueueHold::RepositoryBusy)
        }
        Err(error) => Err(error),
    }
}

fn resume_review(
    store: &Store,
    entry: &QueueRequest,
    prepared: &Prepared<'_>,
    shared: &SharedTracker,
    cancel: &AtomicBool,
) -> anyhow::Result<serde_json::Value> {
    let id = entry.run;
    match prepared.resume_review(store, id, shared, cancel) {
        Ok(tested) => {
            store.record_review_hold(id, None)?;
            Ok(json!({
                "run_id": id,
                "status": store.run(id)?.status,
                "tested_revision": tested,
                "resumed_review": true,
            }))
        }
        Err(error) => match error.downcast_ref::<WorkflowError>() {
            Some(WorkflowError::Dit(DitError::StaleClaim)) => {
                hold(store, entry, QueueHold::DitClaimLost)
            }
            Some(WorkflowError::Dit(DitError::SharedGit(_))) => {
                hold(store, entry, QueueHold::DitUnavailable)
            }
            Some(WorkflowError::Gate(GateError::StaleRevision)) => {
                hold(store, entry, QueueHold::InputsChanged)
            }
            _ => Err(error),
        },
    }
}

fn hold(
    store: &Store,
    entry: &QueueRequest,
    reason: QueueHold,
) -> anyhow::Result<serde_json::Value> {
    if entry.resume_review {
        store.record_review_hold(entry.run, Some(reason))?;
    } else {
        store.hold_queued(entry.run, reason)?;
    }
    Ok(json!({ "run_id": entry.run, "status": reason }))
}

fn require_shared_config(config: &Config, request: &Request) -> anyhow::Result<()> {
    anyhow::ensure!(
        request.shared.as_ref().map(|shared| &shared.config) == config.shared_dit.as_ref(),
        "shared DIT configuration differs from the queued run"
    );
    Ok(())
}

pub(crate) enum ApprovalTarget {
    Local(PathBuf),
    Shared(SharedTracker),
}

pub(crate) fn approval_target(store: &Store, id: RunId) -> anyhow::Result<Option<ApprovalTarget>> {
    let Some(request) = store.queue_request(id)? else {
        return Ok(None);
    };
    let request: Request = serde_json::from_str(&request)?;
    let record = store.run(id)?;
    let (_, path) = Tracker::Registered(record.task.tracker()).workspace_location()?;
    anyhow::ensure!(
        path.canonicalize()? == request.tracker_path,
        "the registered DIT workspace differs from the queued checkout"
    );
    let target = match request.shared {
        Some(shared) => ApprovalTarget::Shared(shared.open(record.task.tracker())?),
        None => ApprovalTarget::Local(request.tracker_path),
    };
    Ok(Some(target))
}

pub(crate) fn is_shared(store: &Store, id: RunId) -> anyhow::Result<bool> {
    let Some(request) = store.queue_request(id)? else {
        return Ok(false);
    };
    Ok(serde_json::from_str::<Request>(&request)?.shared.is_some())
}
