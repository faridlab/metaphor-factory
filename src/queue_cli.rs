use std::collections::VecDeque;
use std::io::{self, Write};
use std::num::{NonZeroU16, NonZeroUsize};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::json;

use metaphor_factory::{
    dit::{DitError, Tracker},
    gates::GateError,
    handoff::Revision,
    isolation::IsolationError,
    overlap::{Inspector, Mode, Work},
    queue::{Decision, QueueHold, QueueItem, QueueRequest},
    run::{RunId, RunStatus},
    safety,
    shared_dit::{SharedConfig, SharedTracker},
    store::{Store, StoreError},
    workflow::WorkflowError,
    worktree::WorktreeError,
};

mod health;

use crate::execution::{Prepared, cancellation};
use crate::{Config, ExecuteArgs, ExecutionSpec, write_json};

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct DecisionLimits {
    pub(crate) total: NonZeroUsize,
    pub(crate) per_project: NonZeroUsize,
}

impl Default for DecisionLimits {
    fn default() -> Self {
        let three = NonZeroUsize::new(3).expect("three is positive");
        Self {
            total: three,
            per_project: three,
        }
    }
}

#[derive(Serialize)]
struct Blockers {
    total: NonZeroUsize,
    per_project: NonZeroUsize,
    total_reached: bool,
    blocking_runs: Vec<RunId>,
}

type Project = (String, String);

impl DecisionLimits {
    pub(crate) fn full(&self, decisions: &[Decision], project: Option<&Project>) -> bool {
        decisions.len() >= self.total.get()
            || project.is_some_and(|target| {
                decisions
                    .iter()
                    .filter(|decision| decision.project.as_ref() == Some(target))
                    .count()
                    >= self.per_project.get()
            })
    }

    fn blockers(&self, decisions: &[Decision]) -> Option<Blockers> {
        let blocking_runs: Vec<_> = decisions
            .iter()
            .filter(|decision| self.full(decisions, decision.project.as_ref()))
            .map(|decision| decision.item.run.id)
            .collect();
        (!blocking_runs.is_empty()).then_some(Blockers {
            total: self.total,
            per_project: self.per_project,
            total_reached: decisions.len() >= self.total.get(),
            blocking_runs,
        })
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum WaitReason {
    Question,
    Exception,
}

#[derive(Subcommand)]
pub(crate) enum View {
    /// Enqueue the scoped inputs for a registered run.
    Enqueue(ExecuteArgs),
    /// Print a catalog draft for one scoped task.
    Draft(crate::intake::DraftArgs),
    /// List local drafts awaiting inspection.
    Drafts,
    /// Register and enqueue tasks from an approved local catalog.
    Import { catalog: PathBuf },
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
        /// Import approved tasks from this catalog before each pass.
        #[arg(long)]
        intake: Option<PathBuf>,
        /// Run one serial pass for the continuation supervisor.
        #[arg(long, requires = "intake", conflicts_with = "watch")]
        scheduled: bool,
        /// Run only this verified P0 despite the decision limit, for this pass.
        #[arg(long, requires = "operator", conflicts_with_all = ["scheduled", "watch", "intake"])]
        allow_p0: Option<RunId>,
        #[arg(long, requires = "allow_p0")]
        operator: Option<String>,
    },
    /// Stop new dispatches until queue start, optionally cancelling running jobs.
    Stop {
        #[arg(long)]
        now: bool,
        #[arg(long)]
        operator: Option<String>,
    },
    /// Allow queue workers to dispatch again.
    Start,
    /// Hold a queued run for an owner decision until queue resume.
    Wait { id: RunId, reason: WaitReason },
    /// Allow one early check of a limited provider account.
    CheckLimit {
        provider: String,
        #[arg(long)]
        operator: String,
    },
    /// Pause a queued run before dispatch or automatic limit release.
    Pause { id: RunId },
    /// Resume a paused queued run.
    Resume { id: RunId },
    /// Allow one queued run to overlap a specific reviewed revision.
    OverrideOverlap {
        id: RunId,
        other: RunId,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        operator: String,
        #[arg(long)]
        reason: String,
    },
    /// Show local worker activity and queue counts.
    Status,
    /// Display queue entries and their current state.
    List,
    /// Show owner decisions by risk and age, with estimated review time.
    Decisions,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Request {
    pub(crate) spec: ExecutionSpec,
    pub(crate) fingerprint: [u8; 32],
    tracker_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared: Option<SharedRequest>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SharedRequest {
    config: SharedConfig,
    actor: String,
}

impl SharedRequest {
    pub(crate) fn create(config: &Config) -> anyhow::Result<Option<Self>> {
        config
            .shared_dit
            .as_ref()
            .map(|shared| {
                let mut nonce = [0_u8; 16];
                getrandom::fill(&mut nonce)
                    .map_err(|error| anyhow::anyhow!("cannot assign a claim identity: {error}"))?;
                Ok(Self {
                    config: shared.clone(),
                    actor: format!("factory-{:032x}", u128::from_be_bytes(nonce)),
                })
            })
            .transpose()
    }

    fn open(&self, store: &Store, name: &str, run: RunId) -> anyhow::Result<SharedTracker> {
        Ok(SharedTracker::open(
            metaphor_factory::spaces::Account::for_run(store, run)?,
            self.config.clone(),
            name.to_owned(),
            self.actor.clone(),
            run,
        )?)
    }
}

pub(crate) fn operator_name(name: Option<String>) -> anyhow::Result<String> {
    let name = name
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_default();
    anyhow::ensure!(
        !name.trim().is_empty() && !name.chars().any(char::is_control),
        "supply an operator name with --operator"
    );
    Ok(name)
}

pub(crate) fn run(view: View, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    match view {
        View::Enqueue(args) => enqueue(args, config, stdout),
        View::Drafts => crate::mcp_cli::draft::list(config, crate::console::Terminal(stdout)),
        View::Draft(args) => crate::intake::draft(args, config, stdout),
        View::Import { catalog } => {
            let store = config.limited_store(Store::open_for_write(&config.database_path())?)?;
            let failures = crate::intake::import(&catalog, config, &store, stdout, true)?;
            anyhow::ensure!(
                failures == 0,
                "{failures} catalog entries could not be imported"
            );
            Ok(())
        }
        View::Work {
            jobs,
            watch,
            every,
            intake,
            scheduled,
            allow_p0,
            operator,
        } => {
            if let Some(reason) = safety::reason(config.state_dir()) {
                return write_json(stdout, &json!({"stopped":true,"stop_reason":reason}));
            }
            anyhow::ensure!(
                !scheduled || jobs == 1,
                "scheduled queue work must be serial"
            );
            if scheduled || watch {
                anyhow::ensure!(
                    config.unattended_worker.is_some(),
                    "unattended queue work requires an isolated worker"
                );
            }
            let interval =
                watch.then(|| Duration::from_secs(u64::from(every.map_or(15, NonZeroU16::get))));
            work(
                config,
                usize::from(jobs),
                interval,
                intake.as_deref(),
                allow_p0.zip(operator.as_deref()),
                stdout,
            )
        }
        View::Stop { now, operator } => {
            let store = Store::open_for_write(&config.database_path())?;
            let missing = store.stop_queue(&operator_name(operator)?, now)?;
            write_json(
                stdout,
                &json!({"stopped": true, "now": now, "worker_active": store.queue_worker_active()?}),
            )?;
            anyhow::ensure!(
                missing.is_empty(),
                "worker gone for runs {missing:?}. Verify processes before run recover <id> --confirmed-stopped"
            );
            Ok(())
        }
        View::CheckLimit { provider, operator } => {
            crate::limit_cli::grant(config, &provider, &operator, stdout)
        }
        View::Start => {
            Store::open_for_write(&config.database_path())?.start_queue()?;
            if let Some(reason) = safety::reason(config.state_dir()) {
                return write_json(stdout, &json!({"stopped":true,"stop_reason":reason}));
            }
            write_json(stdout, &json!({"stopped": false}))
        }
        View::Wait { id, reason } => {
            let store = Store::open_for_write(&config.database_path())?;
            store.wait_for_owner(id, matches!(reason, WaitReason::Exception))?;
            write_json(stdout, &json!({"run_id": id, "waiting": true}))
        }
        View::Pause { id } | View::Resume { id } => {
            let paused = matches!(view, View::Pause { .. });
            let store = Store::open_for_write(&config.database_path())?;
            store.set_queue_paused(id, paused)?;
            write_json(stdout, &json!({ "run_id": id, "paused": paused }))
        }
        View::OverrideOverlap {
            id,
            other,
            revision,
            operator,
            reason,
        } => {
            let store = Store::open_for_write(&config.database_path())?;
            store.override_overlap(id, other, &revision, &operator, &reason)?;
            write_json(
                stdout,
                &json!({"run_id":id, "other_run":other,"revision":revision,
                "operator":operator,"reason":reason}),
            )
        }
        View::Status => status(config, stdout),
        View::List | View::Decisions => list(config, matches!(view, View::Decisions), stdout),
    }
}

fn list(config: &Config, decisions: bool, stdout: impl Write) -> anyhow::Result<()> {
    let path = config.database_path();
    if !path.try_exists()? {
        return write_json(stdout, &json!([]));
    }
    let store = config.configure_limits(Store::open_for_read(&path)?);
    store.read_snapshot(|| list_snapshot(config, decisions, &store, stdout))
}

fn list_snapshot(
    config: &Config,
    decisions: bool,
    store: &Store,
    stdout: impl Write,
) -> anyhow::Result<()> {
    let health = health::preview(config, store)?;
    if decisions {
        let decisions = store.queue_decisions_with_presence(config.approval.as_ref())?;
        if config.overlap.mode == Mode::Off && health.is_empty() {
            return write_json(stdout, &decisions);
        }
        let mut rows: Vec<_> = decisions
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?;
        let estimates = if config.overlap.mode == Mode::Off {
            Vec::new()
        } else {
            store.overlap_estimates(None)?
        };
        for report in estimates {
            if let Some(row) = rows
                .iter_mut()
                .find(|row| row["run"]["id"] == report["run_id"])
            {
                row["overlap_estimate"] = report;
            } else {
                rows.push(json!({
                    "reason":"overlap_estimate",
                    "run_id":report["run_id"],
                    "overlap_estimate":report
                }));
            }
        }
        rows.extend(health);
        write_json(stdout, &rows)
    } else {
        let mut items = store.queue_items_with_presence(config.approval.as_ref())?;
        for report in health {
            if report["held"] == true
                && let Some(item) = items
                    .iter_mut()
                    .find(|item| report["run_id"] == item.run.id.get())
            {
                item.hold_reason
                    .get_or_insert_with(|| "health_limit".into());
            }
        }
        write_json(stdout, &crate::remaining_cli::list(config, store, &items)?)
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Status {
    #[serde(skip_serializing_if = "Option::is_none")]
    watch: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    provider_waits: Vec<serde_json::Value>,
    pub(crate) worker_active: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) stopped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_reason: Option<String>,
    pub(crate) running: usize,
    pub(crate) pending: usize,
    pub(crate) paused: usize,
    pub(crate) held: usize,
    pub(crate) decisions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_limit: Option<Blockers>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    overlap_estimates: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    health: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    hotfixes: Vec<serde_json::Value>,
}

fn status(config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    let mut summary = Status::recorded(config);
    if let Err(error) = queue_counts(config, &mut summary) {
        if let Some(reason) = summary.stop_reason {
            return write_json(
                stdout,
                &json!({
                    "stopped": true, "stop_reason": reason, "queue_error": error.to_string()
                }),
            );
        }
        return Err(error);
    }
    write_json(stdout, &summary)
}

impl Status {
    pub(crate) fn recorded(config: &Config) -> Self {
        let stop_reason = safety::reason(config.state_dir());
        Self {
            stopped: stop_reason.is_some(),
            stop_reason,
            ..Self::default()
        }
    }
    /// Whether a code health limit keeps this queued run from dispatch.
    pub(crate) fn health_held(&self, id: i64) -> bool {
        self.health
            .iter()
            .any(|report| report["run_id"] == id && report["held"] == true)
    }
}

pub(crate) fn queue_counts(
    config: &Config,
    summary: &mut Status,
) -> anyhow::Result<Vec<QueueItem>> {
    let path = config.database_path();
    if path.try_exists()? {
        let store = config.configure_limits(Store::open_for_read(&path)?);
        let decisions = store.queue_decisions_with_presence(config.approval.as_ref())?;
        if config.overlap.mode != Mode::Off {
            summary.overlap_estimates = store.overlap_estimates(None)?;
        }
        summary.health = health::preview(config, &store)?;
        summary.decisions = decisions.len();
        summary.decision_limit = config.decision_limits.blockers(&decisions);
        summary.stopped |= store.queue_stopped()?;
        summary.worker_active = store.queue_worker_active()?;
        summary.watch = store.watch_summary()?;
        summary.hotfixes = store.active_hotfixes()?;
        summary.provider_waits = store.provider_waits(config.limit_checks)?;
        let items = store.queue_items_with_presence(config.approval.as_ref())?;
        summary.count(&items);
        return Ok(items);
    }
    Ok(Vec::new())
}

impl Status {
    pub(crate) fn count(&mut self, items: &[QueueItem]) {
        for item in items.iter().filter(|item| item.current) {
            match (
                item.dispatched,
                item.hold_reason.as_deref(),
                item.run.status,
            ) {
                (false, None, _) if self.health_held(item.run.id.get()) => {
                    self.held += 1;
                }
                (false, None, _) => self.pending += 1,
                (_, Some("operator_paused"), _) => self.paused += 1,
                (
                    true,
                    _,
                    RunStatus::Implementing
                    | RunStatus::Checking
                    | RunStatus::Reviewing
                    | RunStatus::Cancelling,
                ) if self.worker_active => {
                    self.running += 1;
                }
                (false, Some("question" | "exception"), _) => {}
                (false, Some(_), _)
                | (
                    true,
                    _,
                    RunStatus::Registered
                    | RunStatus::Implementing
                    | RunStatus::Checking
                    | RunStatus::Reviewing
                    | RunStatus::TrackerHeld
                    | RunStatus::NeedsInput
                    | RunStatus::GateHeld
                    | RunStatus::Cancelling
                    | RunStatus::Interrupted,
                ) => {
                    self.held += 1;
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn resume(
    config: &Config,
    id: RunId,
    confirmed: bool,
    stdout: impl Write,
) -> anyhow::Result<()> {
    let store = config.limited_store(Store::open_for_write(&config.database_path())?)?;
    store.check_schedule()?;
    let cancel = cancellation(false)?;
    let saved = store.saved_route(id)?;
    let result = if let Some(request) = store.queue_request(id)? {
        let _queue = store.lock_queue()?;
        anyhow::ensure!(!store.queue_stopped()?, "queue is stopped");
        let request: Request = serde_json::from_str(&request)?;
        require_shared_config(config, &request)?;
        let record = store.run(id)?;
        let name = record.task.tracker();
        anyhow::ensure!(
            Tracker::Registered(name)
                .workspace_location()?
                .1
                .canonicalize()?
                == request.tracker_path,
            "tracker path changed"
        );
        let shared = request
            .shared
            .as_ref()
            .map(|s| s.open(&store, name, id))
            .transpose()?;
        let tracker = shared
            .as_ref()
            .map_or(Tracker::Checkout(&request.tracker_path), Tracker::Shared);
        let prepared = Prepared::read_saved(&request.spec, config, saved.as_ref())?;
        let _monitor = prepared.monitor(&store, id, false);
        prepared.execute(&store, id, &cancel, Some(&tracker), Some(confirmed))
    } else {
        anyhow::ensure!(
            config.shared_dit.is_none(),
            "shared DIT configuration changed"
        );
        let spec: ExecutionSpec = serde_json::from_str(&store.resume_request(id)?)?;
        let prepared = Prepared::read_saved(&spec, config, saved.as_ref())?;
        let _monitor = prepared.monitor(&store, id, false);
        prepared.execute(&store, id, &cancel, None, Some(confirmed))
    };
    match result {
        Err(error)
            if matches!(
                error.downcast_ref::<WorkflowError>(),
                Some(WorkflowError::NeedsInput { .. })
            ) =>
        {
            write_json(stdout, &crate::question_hold(config, &store, id)?)
        }
        result => write_json(stdout, &result?),
    }
}

fn enqueue(mut args: ExecuteArgs, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    args.spec.policy = args.spec.policy.canonicalize()?;
    args.spec.task = args.spec.task.canonicalize()?;
    let mut prepared = Prepared::read(&args.spec, config)?;
    let store = config.limited_store(Store::open_for_write(&config.database_path())?)?;
    prepared.bind_rules(&store, Some(args.id), false)?;
    let fingerprint = prepared.fingerprint()?;
    let _intake = store.lock_intake()?;
    let record = store.run(args.id)?;
    prepared.guard(&store, record.task.tracker())?;
    let (tracker_path, issue) = identify_issue(&record.task)?;
    let prior = store.queue_request(args.id)?;
    let shared = match (prior.as_deref(), &config.shared_dit) {
        (Some(prior), _) => {
            let prior: Request = serde_json::from_str(prior)?;
            require_shared_config(config, &prior)?;
            prior.shared
        }
        (None, _) => SharedRequest::create(config)?,
    };
    let warning = prepared.review_access_warning();
    let request = Request::new(args.spec, fingerprint, tracker_path, shared);
    let enqueued = store.enqueue_run(args.id, &issue, &serde_json::to_string(&request)?)?;
    if enqueued && let Some(warning) = warning {
        crate::workflow_cli::review_access_warning(&warning, Some(args.id));
    }
    write_json(stdout, &json!({ "run_id": args.id, "enqueued": enqueued }))
}

impl Request {
    pub(crate) fn new(
        spec: ExecutionSpec,
        fingerprint: [u8; 32],
        tracker_path: PathBuf,
        shared: Option<SharedRequest>,
    ) -> Self {
        Self {
            spec,
            fingerprint,
            tracker_path,
            shared,
        }
    }
}

pub(crate) fn identify_issue(
    task: &metaphor_factory::run::TaskRef,
) -> anyhow::Result<(PathBuf, String)> {
    let (_, path) = Tracker::Registered(task.tracker()).workspace_location()?;
    let checkout = path.canonicalize()?;
    let id = Tracker::Checkout(&checkout).issue_id(task.issue())?;
    Ok((checkout, id))
}

#[derive(Default)]
struct Resources {
    repository: Option<PathBuf>,
    project: Option<Project>,
    orcargo: bool,
    work: Option<Work>,
}

impl Resources {
    fn for_request(config: &Config, request: &QueueRequest) -> Self {
        let id = request.run;
        let selected = serde_json::from_str::<Request>(&request.request)
            .ok()
            .and_then(|request| {
                let selected = request.spec.target.resolve(config).ok()?;
                let repository =
                    metaphor_factory::worktree::common_directory(&selected.project_root).ok();
                let orcargo = selected.orcargo_target().is_some();
                let target = request.spec.target;
                let project = (target.workspace, target.project);
                let work = (config.overlap.mode != Mode::Off).then(|| {
                    Work::planned(
                        id,
                        project.clone(),
                        repository.clone(),
                        &request.spec.policy,
                        &request.spec.task,
                        &request.spec.base,
                    )
                });
                Some(Self {
                    repository,
                    orcargo,
                    work,
                    project: Some(project),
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
    intake: Option<&Path>,
    priority: Option<(RunId, &str)>,
    mut stdout: impl Write,
) -> anyhow::Result<()> {
    let store = config.limited_store(Store::open_for_write(&config.database_path())?)?;
    let _worker = store.lock_queue()?;
    let cancel = cancellation(true)?;
    let mut inspector = Inspector::new(&config.overlap, &cancel);
    loop {
        if store.queue_stopped()? {
            return Ok(());
        }
        if let Err(error) = store.check_schedule() {
            if let Some(reason) = safety::reason(config.state_dir()) {
                return write_json(stdout, &json!({"stopped":true,"stop_reason":reason}));
            }
            return Err(error);
        }
        let intake_failures = match intake {
            Some(catalog) => {
                match crate::intake::import(catalog, config, &store, &mut stdout, false) {
                    Ok(failures) => failures,
                    Err(error) => {
                        write_json(
                            io::stderr().lock(),
                            &json!({ "source": "intake", "error": error.to_string() }),
                        )?;
                        1
                    }
                }
            }
            None => 0,
        };
        let results = work_pass(
            config,
            &store,
            jobs,
            &cancel,
            priority,
            &mut inspector,
            &mut stdout,
        )?;
        let _ = store.record_queue_result(&results, intake.map(|_| intake_failures == 0));
        let failures = results.iter().filter(|(_, success)| !success).count();
        if let Some(reason) = safety::reason(config.state_dir()) {
            return write_json(stdout, &json!({"stopped":true,"stop_reason":reason}));
        }
        if interval.is_none() {
            anyhow::ensure!(
                intake_failures == 0,
                "{intake_failures} catalog imports failed"
            );
        }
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
            if let Some(reason) = safety::reason(config.state_dir()) {
                return write_json(stdout, &json!({"stopped":true,"stop_reason":reason}));
            }
            if store.queue_stopped()? {
                return Ok(());
            }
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

fn pending_requests(
    config: &Config,
    store: &Store,
    priority: Option<(RunId, &str)>,
) -> anyhow::Result<VecDeque<(QueueRequest, Resources)>> {
    let mut pending = store
        .queued_requests()?
        .into_iter()
        .map(|entry| {
            let resources = Resources::for_request(config, &entry);
            (entry, resources)
        })
        .collect::<VecDeque<_>>();

    if let Some((id, operator)) = priority {
        pending.retain(|(entry, _)| entry.run.get() == id.get() && !entry.resume_publication);
        anyhow::ensure!(
            !pending.is_empty(),
            "P0 exception requires a pending queue entry"
        );
        anyhow::ensure!(
            !operator.trim().is_empty() && !operator.chars().any(char::is_control),
            "invalid operator"
        );
    }

    Ok(pending)
}

fn refresh_hotfixes(
    config: &Config,
    store: &Store,
    pending: &mut VecDeque<(QueueRequest, Resources)>,
) -> anyhow::Result<()> {
    pending.retain(|(entry, _)| !entry.hotfix);
    let urgent = store.hotfix_queue()?;
    if urgent.is_empty() {
        return Ok(());
    }
    for entry in store
        .queued_requests()?
        .into_iter()
        .rev()
        .filter(|e| e.hotfix)
    {
        let resources = Resources::for_request(config, &entry);
        pending.push_front((entry, resources));
    }
    Ok(())
}

#[cfg(test)]
#[path = "hotfix/queue_tests.rs"]
mod hotfix_tests;

fn next_request(
    pending: &VecDeque<(QueueRequest, Resources)>,
    active: &[(RunId, Resources)],
    seen: &std::collections::BTreeSet<i64>,
    full: impl Fn(&Resources) -> bool,
) -> Option<usize> {
    pending.iter().position(|(entry, resource)| {
        if seen.contains(&entry.run.get())
            || active.iter().any(|(_, busy)| resource.conflicts(busy))
        {
            return false;
        }
        entry.hotfix
            || (!pending.iter().any(|(waiting, r)| {
                waiting.hotfix && !seen.contains(&waiting.run.get()) && resource.conflicts(r)
            }) && (entry.resume_publication || entry.repair || !full(resource)))
    })
}

fn dispatch_allowed(store: &Store, cancel: &AtomicBool) -> Result<bool, StoreError> {
    Ok(!cancel.load(Ordering::Relaxed) && safety::check().is_ok() && !store.queue_stopped()?)
}

fn work_pass(
    config: &Config,
    store: &Store,
    jobs: usize,
    cancel: &AtomicBool,
    priority: Option<(RunId, &str)>,
    inspector: &mut Inspector<'_>,
    mut stdout: impl Write,
) -> anyhow::Result<Vec<(RunId, bool)>> {
    let path = config.database_path();
    config.checker(cancel).queue(store)?;
    let mut pending = pending_requests(config, store, priority)?;
    inspector.begin();
    inspector.refresh(store)?;
    thread::scope(|scope| -> anyhow::Result<Vec<(RunId, bool)>> {
        let mut seen = std::collections::BTreeSet::new();
        let mut active: Vec<(RunId, Resources)> = Vec::new();
        let mut results = Vec::new();
        let (sender, receiver) = mpsc::channel();
        loop {
            while active.len() < jobs && dispatch_allowed(store, cancel)? {
                refresh_hotfixes(config, store, &mut pending)?;
                if pending.is_empty() {
                    break;
                }
                let decisions = store.queue_decisions_with_presence(config.approval.as_ref())?;
                let Some(index) = next_request(&pending, &active, &seen, |resource| {
                    priority.is_none()
                        && config
                            .decision_limits
                            .full(&decisions, resource.project.as_ref())
                }) else {
                    break;
                };
                let Some((entry, resources)) = pending.remove(index) else {
                    break;
                };
                let id = entry.run;
                seen.insert(id.get());
                if let Some(report) = health::choice(config, store, &entry, true)? {
                    write_json(&mut stdout, &report)?;
                    if report["held"] == true {
                        continue;
                    }
                }
                if !entry.resume_publication
                    && let Some(work) = &resources.work
                {
                    let (held, estimate) = inspector.check(
                        store,
                        work,
                        active.iter().filter_map(|(_, r)| r.work.as_ref()),
                    )?;
                    write_json(&mut stdout, &estimate)?;
                    if held {
                        continue;
                    }
                }
                active.push((id, resources));
                let sender = sender.clone();
                let path = &path;
                scope.spawn(move || {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let _scope = config.monitor();
                        safety::check()?;
                        let store = config.limited_store(Store::open_for_write(path)?)?;
                        dispatch(
                            config,
                            &store,
                            &entry,
                            cancel,
                            priority
                                .filter(|(run, _)| run.get() == id.get() && !entry.hotfix)
                                .map(|(_, operator)| operator),
                        )
                    }))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("queue worker thread stopped")));
                    let _ = sender.send((id, result));
                });
            }
            if active.is_empty() {
                return Ok(results);
            }
            preview_busy(&pending, &active, inspector, store)?;
            let (id, result) = receiver.recv()?;
            active.retain(|(running, _)| running.get() != id.get());
            results.push((id, report_result(store, &mut stdout, id, result)?));
            inspector.refresh(store)?;
        }
    })
}

// A repository lease always wins. Show the estimate while the first run is
// active and reassess its real patch before dispatch.
fn preview_busy(
    pending: &VecDeque<(QueueRequest, Resources)>,
    active: &[(RunId, Resources)],
    inspector: &mut Inspector<'_>,
    store: &Store,
) -> anyhow::Result<()> {
    for (entry, resource) in pending.iter().take(32) {
        if !entry.resume_publication
            && let Some(work) = &resource.work
            && active.iter().any(|(_, busy)| {
                resource.repository.is_some() && resource.repository == busy.repository
            })
        {
            inspector.check(
                store,
                work,
                active.iter().filter_map(|(_, r)| r.work.as_ref()),
            )?;
        }
    }
    Ok(())
}

fn report_result(
    store: &Store,
    mut stdout: impl Write,
    id: RunId,
    result: anyhow::Result<serde_json::Value>,
) -> anyhow::Result<bool> {
    if let Err(reason) = safety::check() {
        let status = store.run(id)?.status;
        write_json(
            stdout,
            &json!({"run_id":id,"status":status,"stop_reason":reason.to_string()}),
        )?;
        if status == RunStatus::Interrupted {
            let _ = result?;
            anyhow::bail!("run {} cleanup is unconfirmed", id.get());
        }
        return Ok(true);
    }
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
    override_operator: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    store.check_schedule()?;
    let id = entry.run;
    let request: Request = serde_json::from_str(&entry.request)?;
    if require_shared_config(config, &request).is_err() {
        return hold(store, entry, QueueHold::InputsChanged);
    }
    let record = store.run(id)?;
    let shared = request
        .shared
        .as_ref()
        .map(|request| request.open(store, record.task.tracker(), id))
        .transpose()?;
    let tracker = shared
        .as_ref()
        .map_or(Tracker::Checkout(&request.tracker_path), Tracker::Shared);
    if entry.resume_publication && store.pending_failure(id)? {
        let result = metaphor_factory::workflow::resume_failure(store, &tracker, id, cancel)
            .map(|()| None)
            .map_err(anyhow::Error::from);
        return publication_result(config, store, entry, result);
    }
    let registered = Tracker::Registered(record.task.tracker());
    let current_path = registered
        .workspace_location()
        .ok()
        .and_then(|(_, path)| path.canonicalize().ok());
    let prepared = Prepared::read(&request.spec, config).and_then(|prepared| {
        prepared.guard(store, record.task.tracker())?;
        Ok((prepared.fingerprint()?, prepared))
    });
    let prepared = match (prepared, current_path) {
        (Ok((fingerprint, prepared)), Some(path))
            if fingerprint == request.fingerprint && path == request.tracker_path =>
        {
            prepared
        }
        (Err(error), _)
            if matches!(
                error.downcast_ref::<IsolationError>(),
                Some(IsolationError::Space(_))
            ) =>
        {
            hold(store, entry, QueueHold::IsolationRequired)?;
            return Err(error);
        }
        (Ok(_), Some(_)) => return hold(store, entry, QueueHold::InputsChanged),
        _ => return hold(store, entry, QueueHold::InputsUnavailable),
    };
    if entry.resume_publication {
        let result = if matches!(record.status, RunStatus::Checking | RunStatus::Reviewing) {
            prepared
                .execute(store, id, cancel, Some(&tracker), Some(false))
                .map(|ready| Some(ready.tested))
        } else {
            prepared
                .resume_review(store, id, &tracker, cancel)
                .map(Some)
        };
        return publication_result(config, store, entry, result);
    }
    if let Some(operator) = override_operator {
        anyhow::ensure!(
            tracker.is_p0(record.task.issue(), &entry.issue)?,
            "decision limit override requires a todo P0 issue"
        );
        store.record_override(id, operator)?;
    }
    let result = prepared.execute(store, id, cancel, Some(&tracker), None);
    if let Err(error) = &result {
        if matches!(
            error.downcast_ref::<WorkflowError>(),
            Some(WorkflowError::PlanPending | WorkflowError::NeedsInput { .. })
        ) {
            return crate::question_hold(config, store, id);
        }
        if let Some(StoreError::Paused {
            until, provider, ..
        }) = error.downcast_ref::<StoreError>()
        {
            return Ok(
                json!({"run_id":id,"status":"rate_limited","provider":provider,"until":until}),
            );
        }
        if matches!(
            error.downcast_ref::<WorkflowError>(),
            Some(WorkflowError::Store(
                StoreError::Limit(_) | StoreError::Paused { .. }
            ))
        ) {
            return Ok(
                json!({"run_id":id,"status":store.run(id)?.status,"hold_reason":error.to_string()}),
            );
        }
    }
    execution_result(store, entry, result)
}

fn execution_result(
    store: &Store,
    entry: &QueueRequest,
    result: anyhow::Result<metaphor_factory::workflow::ReviewReady>,
) -> anyhow::Result<serde_json::Value> {
    let id = entry.run;
    match result {
        Ok(ready) => {
            let mut output = json!({
                "run_id": id,
                "status": store.run(id)?.status,
                "tested_revision": ready.tested,
            });
            if let Some(health) = ready.health {
                output["health"] = health;
            }
            if let Some(note) = ready.draft_decision_for_owner {
                output["draft_decision_for_owner"] = json!(note);
            }
            Ok(output)
        }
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
        Err(error)
            if matches!(
                error.downcast_ref::<WorkflowError>(),
                Some(WorkflowError::Store(StoreError::QueuePaused(_)))
            ) =>
        {
            Ok(json!({ "run_id": id, "status": QueueHold::OperatorPaused }))
        }
        Err(error)
            if matches!(
                error.downcast_ref::<WorkflowError>(),
                Some(WorkflowError::Store(StoreError::QueueStopped))
            ) =>
        {
            Ok(json!({"run_id": id, "status": "queue_stopped"}))
        }
        Err(error)
            if error.is::<metaphor_factory::workspace_rules::Unavailable>()
                || error.is::<crate::execution::WorkspaceRefusal>() =>
        {
            let mut event = hold(store, entry, QueueHold::WorkspaceRules)?;
            event["problem"] = error.to_string().into();
            Ok(event)
        }
        Err(error) if error.downcast_ref::<IsolationError>().is_some() => {
            hold(store, entry, QueueHold::IsolationRequired)?;
            Err(error)
        }
        Err(error) => Err(error),
    }
}

fn publication_result(
    config: &Config,
    store: &Store,
    entry: &QueueRequest,
    result: anyhow::Result<Option<Revision>>,
) -> anyhow::Result<serde_json::Value> {
    let id = entry.run;
    match result {
        Ok(tested) => {
            let status = store.run(id)?.status;
            if status == RunStatus::NeedsInput
                || (status == RunStatus::GateHeld && {
                    let audit = config.audit(store, id)?;
                    audit
                        .technical_plan
                        .is_some_and(|plan| plan.decision == "pending")
                        || audit
                            .questions
                            .last()
                            .is_some_and(|q| q.answered_at.is_none())
                })
            {
                return crate::question_hold(config, store, id);
            }
            store.record_review_hold(id, None)?;
            Ok(match tested {
                Some(revision) => json!({
                    "run_id": id,
                    "status": status,
                    "tested_revision": revision,
                    "resumed_review": true,
                }),
                None if status == RunStatus::Cancelled => {
                    json!({"run_id":id,"status":status,"published_cancellation":true})
                }
                None => json!({"run_id": id, "status": status, "published_failure": true}),
            })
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
    if entry.resume_publication {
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
        Some(shared) => ApprovalTarget::Shared(shared.open(store, record.task.tracker(), id)?),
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
