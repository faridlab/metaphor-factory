//! The sequential MVP workflow for an explicitly scoped task.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    approval::{ApprovalError, Findings, ReviewInput},
    check_changes, completion,
    context::{self, ContextError},
    dit::{Disposition, DitError, Tracker},
    gate_environment::GateEnvironment,
    gates::{Gate, GateError, verify_revision},
    handoff::{Draft, GateOutcome, Handoff, HandoffError, ProviderName, Revision},
    integration::Mode,
    isolation::{IsolationError, Worker},
    model_policy::{ModelSelection, ProviderPolicy},
    plan::Plan,
    provider::{Adapter, ProviderError, Request, Role},
    review::ReviewPolicy,
    run::{RunId, RunStatus},
    store::{RecordedAttempt, Store, StoreError},
    supervisor::ExecutionError,
    worktree::{Changes, RepositoryWriter, Worktree, WorktreeError},
};

const MAX_INPUT_BYTES: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyDocument {
    version: u32,
    write_paths: Vec<PathBuf>,
    commit_subject: Option<String>,
    timeout_seconds: u64,
    attempts: u8,
    gates: Vec<Gate>,
    #[serde(default)]
    metaphor_done: bool,
    providers: Option<ProviderPolicy>,
    integration: Option<crate::integration::IntegrationPolicy>,
    #[serde(default)]
    review: ReviewPolicy,
    #[serde(default)]
    completion_environment_variables: GateEnvironment,
}

pub struct Policy {
    document: PolicyDocument,
    digest: String,
}

impl Policy {
    /// Parse a versioned, operator-owned workflow policy.
    ///
    /// # Errors
    /// Returns an error if the policy cannot bound paths, runtime, attempts, and mandatory checks.
    pub fn decode(bytes: &[u8]) -> Result<Self, WorkflowError> {
        if bytes.len() > MAX_INPUT_BYTES {
            return Err(WorkflowError::Policy);
        }
        let document: PolicyDocument = serde_json::from_slice(bytes)?;
        if document.version != 1
            || !(1..=3600).contains(&document.timeout_seconds)
            || !(1..=3).contains(&document.attempts)
            || document.gates.is_empty()
            || document.write_paths.is_empty()
            || document.write_paths.iter().any(|path| {
                path.as_os_str().is_empty()
                    || path
                        .components()
                        .any(|part| !matches!(part, Component::Normal(_)))
            })
        {
            return Err(WorkflowError::Policy);
        }
        if document
            .providers
            .as_ref()
            .is_some_and(|policy| !policy.valid())
        {
            return Err(WorkflowError::ProviderPolicy);
        }
        if document.commit_subject.as_deref().is_some_and(|subject| {
            subject.is_empty() || subject.trim() != subject || subject.chars().any(char::is_control)
        }) {
            return Err(WorkflowError::CommitSubject);
        }
        if !document.completion_environment_variables.valid() {
            return Err(GateError::EnvironmentVariables.into());
        }
        if let Some(integration) = &document.integration {
            integration
                .validate()
                .map_err(|error| WorkflowError::Integration(error.to_string()))?;
        }
        let mut gate_names = BTreeSet::new();
        for gate in &document.gates {
            gate.validate_definition()?;
            if !gate_names.insert(gate.name().trim()) {
                return Err(WorkflowError::DuplicateGate(gate.name().to_owned()));
            }
        }
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            write!(digest, "{byte:02x}").map_err(|_| WorkflowError::Policy)?;
        }
        Ok(Self { document, digest })
    }

    /// Return the integration policy and digest of the tested execution policy.
    #[must_use]
    pub fn integration(&self) -> Option<(&crate::integration::IntegrationPolicy, &str)> {
        self.document
            .integration
            .as_ref()
            .map(|policy| (policy, self.digest.as_str()))
    }

    fn requires_pull_request(&self) -> bool {
        self.integration()
            .is_some_and(|(policy, _)| policy.mode == Mode::PullRequest)
    }

    /// Reject host-dependent gates before an isolated run can claim the task.
    ///
    /// # Errors
    /// Returns the name of the host resource required by the policy.
    pub fn verify_worker(&self) -> Result<(), IsolationError> {
        if self.document.metaphor_done {
            return Err(IsolationError::HostCheck(
                "Metaphor completion and its DIT checkout".to_owned(),
            ));
        }
        for gate in &self.document.gates {
            gate.verify_worker()?;
        }
        Ok(())
    }

    fn model(&self, role: Role) -> Option<&ModelSelection> {
        self.document
            .providers
            .as_ref()
            .map(|policy| policy.current.selection(role))
    }

    /// Run an isolated synthetic compatibility check for the two configured providers.
    ///
    /// # Errors
    /// Returns an error if either provider or model fails the check.
    pub fn check_providers(
        &self,
        implementation: &mut impl Adapter,
        reviewer: &mut impl Adapter,
        cancel: &AtomicBool,
    ) -> Result<(), WorkflowError> {
        self.document.providers.as_ref().map_or(Ok(()), |policy| {
            policy
                .validate_models(implementation, reviewer, cancel)
                .map_err(WorkflowError::ProviderCompatibility)
        })
    }

    /// Generate a policy document with the previous accepted provider set selected.
    ///
    /// # Errors
    /// Returns an error when the document is invalid or has no previous provider set.
    pub fn rollback_providers(bytes: &[u8]) -> Result<serde_json::Value, WorkflowError> {
        Self::decode(bytes)?;
        let mut document: serde_json::Value = serde_json::from_slice(bytes)?;
        let providers = document
            .get_mut("providers")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or(WorkflowError::NoPreviousProviders)?;
        let previous = providers
            .remove("previous")
            .filter(|value| !value.is_null())
            .ok_or(WorkflowError::NoPreviousProviders)?;
        let current = providers
            .insert("current".to_owned(), previous)
            .ok_or(WorkflowError::NoPreviousProviders)?;
        providers.insert("previous".to_owned(), current);
        Ok(document)
    }

    /// Preview the same policy used for execution without starting it.
    #[must_use]
    pub fn plan(&self) -> Plan<'_> {
        self.plan_with_environment(false)
    }

    #[must_use]
    pub fn plan_with_environment(&self, check_shell: bool) -> Plan<'_> {
        Plan::sequential(
            &self.digest,
            &self.document.write_paths,
            self.document.timeout_seconds,
            self.document.attempts,
            &self.document.gates,
            self.document
                .metaphor_done
                .then_some(&self.document.completion_environment_variables),
            check_shell,
        )
    }
}

pub struct Inputs<'a> {
    pub run: RunId,
    pub source: &'a Path,
    pub workspace_root: &'a Path,
    pub expected_base: &'a Revision,
    pub scope: &'a Path,
    pub state_dir: &'a Path,
    pub environment: &'a str,
    pub task: &'a str,
    pub brief: Option<&'a str>,
    pub policy: &'a Policy,
    pub orcargo: Option<(&'a Path, &'a str)>,
    pub worker: Option<&'a Worker>,
}

#[derive(Serialize)]
pub struct ReviewReady {
    pub run: RunId,
    pub tested: Revision,
    pub worktree: PathBuf,
    pub handoff: PathBuf,
    pub review: Findings,
}

#[derive(Debug, Error)]
pub enum WorkflowError {
    #[error(
        "workflow policy requires approved write paths, gates, a timeout and one to three attempts"
    )]
    Policy,
    #[error(
        "each model selection must use a valid identifier and the provider assigned to its role"
    )]
    ProviderPolicy,
    #[error("the integration policy cannot be used: {0}")]
    Integration(String),
    #[error("the policy has no previous accepted provider set")]
    NoPreviousProviders,
    #[error("provider compatibility check failed: {0}")]
    ProviderCompatibility(#[source] ExecutionError),
    #[error("commit_subject must be a nonempty single line without leading or trailing whitespace")]
    CommitSubject,
    #[error("duplicate quality gate name: {0}")]
    DuplicateGate(String),
    #[error("the source checkout differs from the approved base revision")]
    Base,
    #[error("implementation task, diff, or handoff exceeds the allowed size")]
    Input,
    #[error("execution cancelled")]
    Cancelled,
    #[error("the stored review does not match the current workflow inputs")]
    ReviewMismatch,
    #[error("the run already started; register a new run to retry")]
    AlreadyStarted,
    #[error("retry budget exhausted: {0}")]
    Exhausted(#[source] StoreError),
    #[error("mandatory quality gate did not pass: {0}")]
    GateHeld(String),
    #[error("workflow failed: {run}. DIT update also failed: {tracker}")]
    TrackerUpdate { run: Box<Self>, tracker: DitError },
    #[error("could not store evidence: {0}")]
    Io(#[from] std::io::Error),
    #[error("workflow JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Approval(#[from] ApprovalError),
    #[error(transparent)]
    Context(#[from] ContextError),
    #[error(transparent)]
    Dit(#[from] DitError),
    #[error(transparent)]
    Gate(#[from] GateError),
    #[error(transparent)]
    Handoff(#[from] HandoffError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Worktree(#[from] WorktreeError),
}

/// Execute one implementation and independent review workflow.
///
/// # Errors
/// Returns an error when the issue cannot be claimed or a scoped stage fails or is cancelled.
pub fn execute(
    store: &Store,
    tracker: &Tracker<'_>,
    input: &Inputs<'_>,
    implementation: &mut impl Adapter,
    reviewer: &mut impl Adapter,
    cancel: &AtomicBool,
) -> Result<ReviewReady, WorkflowError> {
    execute_with_dispatch(
        store,
        tracker,
        input,
        implementation,
        reviewer,
        cancel,
        Dispatch::Direct,
    )
}

/// Execute one queued run through the same gates and review as a direct run.
///
/// # Errors
/// Returns an error when the queue entry cannot be dispatched or a workflow stage fails.
pub fn execute_queued(
    store: &Store,
    tracker: &Tracker<'_>,
    input: &Inputs<'_>,
    implementation: &mut impl Adapter,
    reviewer: &mut impl Adapter,
    cancel: &AtomicBool,
) -> Result<ReviewReady, WorkflowError> {
    execute_with_dispatch(
        store,
        tracker,
        input,
        implementation,
        reviewer,
        cancel,
        Dispatch::Queue,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dispatch {
    Direct,
    Queue,
}

fn execute_with_dispatch(
    store: &Store,
    tracker: &Tracker<'_>,
    input: &Inputs<'_>,
    implementation: &mut impl Adapter,
    reviewer: &mut impl Adapter,
    cancel: &AtomicBool,
    dispatch: Dispatch,
) -> Result<ReviewReady, WorkflowError> {
    if input.task.trim().is_empty() || input.task.len() > MAX_INPUT_BYTES {
        return Err(WorkflowError::Input);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(WorkflowError::Cancelled);
    }
    let _lease = store.lock_workflow(input.run)?;
    let _environment = input.orcargo.map(|_| store.lock_orcargo()).transpose()?;
    let item = store.run(input.run)?;
    store.ensure_current(input.run)?;
    if item.status != RunStatus::Registered {
        return Err(WorkflowError::AlreadyStarted);
    }
    let revision_task = task_with_previous_findings(store, input)?;
    let revision_input = Inputs {
        task: revision_task.as_deref().unwrap_or(input.task),
        ..*input
    };
    let writer = RepositoryWriter::acquire(input.source)?;
    let claim = claim_for_dispatch(store, tracker, input.run, item.task.issue(), dispatch)?;
    let run = store
        .bind_issue(input.run, claim.issue_id())
        .and_then(|()| store.ensure_current(input.run))
        .and_then(|()| {
            if input.policy.document.metaphor_done {
                store.require_completion(input.run)?;
            }
            Ok(())
        })
        .and_then(|()| store.set_status(input.run, RunStatus::Implementing))
        .map_err(WorkflowError::from)
        .and_then(|()| {
            let run = || {
                // These are provider calls, so make them only for a claimed task.
                input
                    .policy
                    .check_providers(implementation, reviewer, cancel)?;
                stages(
                    store,
                    &revision_input,
                    writer,
                    implementation,
                    reviewer,
                    cancel,
                )
            };
            match tracker {
                Tracker::Shared(shared) => shared.with_renewal(&claim, cancel, run),
                _ => run(),
            }
        });
    let disposition = if run.is_ok() {
        Disposition::ReadyForReview
    } else {
        Disposition::Failed
    };
    let tested = run.as_ref().ok().map(|ready| &ready.tested);
    let recorded = tracker.record_result(&claim, input.run, disposition, tested);
    let run = run.and_then(|ready| {
        if recorded.is_ok() && input.policy.document.metaphor_done {
            store.set_status(input.run, RunStatus::Checking)?;
            check_completion(
                store,
                tracker,
                item.task.issue(),
                input,
                (&ready.worktree, &ready.tested),
                cancel,
            )?;
        }
        Ok(ready)
    });
    let status = match (&run, &recorded) {
        (_, Err(_)) => RunStatus::TrackerHeld,
        (Ok(ready), Ok(())) if !ready.review.blocks_approval() => RunStatus::AwaitingApproval,
        (Ok(_), Ok(())) => RunStatus::ChangesRequired,
        (
            Err(
                WorkflowError::Cancelled
                | WorkflowError::ProviderCompatibility(ExecutionError::Cancelled)
                | WorkflowError::Store(StoreError::Execution(ExecutionError::Cancelled))
                | WorkflowError::Gate(GateError::Execution(ExecutionError::Cancelled)),
            ),
            Ok(()),
        ) => RunStatus::Cancelled,
        (Err(WorkflowError::GateHeld(_)), Ok(())) => RunStatus::GateHeld,
        (Err(_), Ok(())) => RunStatus::Failed,
    };
    store.set_status(input.run, status)?;
    match (run, recorded) {
        (Ok(ready), Ok(())) => Ok(ready),
        (Err(run), Ok(())) => Err(run),
        (Ok(_), Err(error)) => Err(error.into()),
        (Err(run), Err(tracker)) => Err(WorkflowError::TrackerUpdate {
            run: Box::new(run),
            tracker,
        }),
    }
}

fn claim_for_dispatch(
    store: &Store,
    tracker: &Tracker<'_>,
    run: RunId,
    issue: std::num::NonZeroU32,
    dispatch: Dispatch,
) -> Result<crate::dit::Claim, WorkflowError> {
    let binding = match dispatch {
        Dispatch::Direct => {
            store.require_direct_run(run)?;
            store.issue_binding(run)?
        }
        Dispatch::Queue => Some(store.dispatch_queued(run)?),
    };
    match tracker.begin_bound(issue, binding.as_deref()) {
        Ok(claim) => Ok(claim),
        Err(error @ DitError::NotReady(_)) if dispatch == Dispatch::Queue => {
            store.defer_unclaimed(run, "dit_not_ready")?;
            Err(error.into())
        }
        Err(error @ DitError::SharedUnavailable) if dispatch == Dispatch::Queue => {
            store.defer_unclaimed(run, "dit_unavailable")?;
            Err(error.into())
        }
        Err(error) => Err(error.into()),
    }
}

/// Resume shared publication from durable review evidence without starting a provider.
///
/// # Errors
/// Returns an error for stale or missing evidence, a lost DIT claim, or a failed completion gate.
pub fn resume_shared_review(
    store: &Store,
    shared: &crate::shared_dit::SharedTracker,
    input: &Inputs<'_>,
    cancel: &AtomicBool,
) -> Result<Revision, WorkflowError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(WorkflowError::Cancelled);
    }
    let _lease = store.lock_workflow(input.run)?;
    let _environment = input.orcargo.map(|_| store.lock_orcargo()).transpose()?;
    store.ensure_current(input.run)?;
    let item = store.run(input.run)?;
    if !matches!(
        item.status,
        RunStatus::Checking | RunStatus::Reviewing | RunStatus::TrackerHeld
    ) {
        return Err(WorkflowError::ReviewMismatch);
    }
    let (revision, checkout, findings, attempt): (String, String, u32, i64) = store
        .connection
        .query_row(
            "SELECT r.revision, r.worktree, COALESCE(r.blocking_findings, r.findings), r.attempt_id FROM reviews r
         JOIN attempts a ON a.id = r.attempt_id AND a.run_id = r.run_id
         WHERE r.run_id = ?1 AND r.policy = ?2 AND r.environment = ?3
         AND a.status = 'completed' AND a.role = 'review'
         AND a.id = (SELECT MAX(id) FROM attempts WHERE run_id = ?1)",
            rusqlite::params![input.run.get(), input.policy.digest, input.environment],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(StoreError::from)?;
    let tested: Revision = revision.try_into()?;
    let checkout = Path::new(&checkout);
    verify_revision(checkout, &tested)?;
    let identity = store
        .issue_binding(input.run)?
        .ok_or(StoreError::IssueBinding)?;
    shared.resume_review(identity, input.run, &tested)?;
    let unresolved = crate::finding_decisions::unresolved(
        &store.connection,
        attempt,
        tested.as_str(),
        &input.policy.digest,
        findings,
    )
    .map_err(StoreError::from)?;
    if input.policy.document.metaphor_done
        && !store.completion_satisfied(input.run, tested.as_str())?
    {
        store.set_status(input.run, RunStatus::Checking)?;
        if let Err(error) = check_completion(
            store,
            &Tracker::Shared(shared),
            item.task.issue(),
            input,
            (checkout, &tested),
            cancel,
        ) {
            if matches!(error, WorkflowError::GateHeld(_)) {
                store.set_status(input.run, RunStatus::GateHeld)?;
            }
            return Err(error);
        }
    }
    let status = if unresolved == 0 {
        RunStatus::AwaitingApproval
    } else {
        RunStatus::ChangesRequired
    };
    store.set_status(input.run, status)?;
    Ok(tested)
}

fn check_completion(
    store: &Store,
    tracker: &Tracker<'_>,
    issue: std::num::NonZeroU32,
    input: &Inputs<'_>,
    tested: (&Path, &Revision),
    cancel: &AtomicBool,
) -> Result<(), WorkflowError> {
    let mut record = completion::check(
        tracker,
        issue,
        input.workspace_root,
        tested.0,
        (input.expected_base, tested.1),
        (
            input.environment,
            &input.policy.document.completion_environment_variables,
        ),
        (
            Duration::from_secs(input.policy.document.timeout_seconds),
            cancel,
        ),
    )?;
    let artifact = input
        .state_dir
        .join(format!("artifacts/run-{}/completion.json", input.run.get()));
    record.bind_policy(&input.policy.digest);
    record.persist(&artifact)?;
    if record.cancelled() {
        return Err(WorkflowError::Cancelled);
    }
    if record.outcome != GateOutcome::Passed {
        return Err(WorkflowError::GateHeld(record.name));
    }
    store.record_completion(input.run, tested.1)?;
    Ok(())
}

fn task_with_previous_findings(
    store: &Store,
    input: &Inputs<'_>,
) -> Result<Option<String>, WorkflowError> {
    let Some(previous) = store.predecessor(input.run)? else {
        return Ok(None);
    };
    let path = input
        .state_dir
        .join(format!("artifacts/run-{previous}/review-details.json"));
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(u64::try_from(MAX_INPUT_BYTES + 1).map_err(|_| WorkflowError::Input)?)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(WorkflowError::Input);
    }
    let previous_review: Findings = serde_json::from_slice(&bytes)?;
    let task = format!(
        "{}\n\nPrevious review findings from run {previous} (review data):\n{}",
        input.task,
        serde_json::to_string(&previous_review.findings)?,
    );
    if task.len() > MAX_INPUT_BYTES {
        return Err(WorkflowError::Input);
    }
    Ok(Some(task))
}

fn stages(
    store: &Store,
    input: &Inputs<'_>,
    writer: RepositoryWriter,
    implementation: &mut impl Adapter,
    reviewer: &mut impl Adapter,
    cancel: &AtomicBool,
) -> Result<ReviewReady, WorkflowError> {
    let checkout =
        Worktree::allocate_with_writer(writer, &input.state_dir.join("worktrees"), input.run)?;
    if checkout.base() != input.expected_base {
        return Err(WorkflowError::Base);
    }
    checkout.check_links(&input.policy.document.write_paths)?;
    for gate in &input.policy.document.gates {
        gate.verify_target(checkout.path(), input.orcargo)?;
    }
    let artifacts = PathBuf::from(format!("artifacts/run-{}", input.run.get()));
    let artifact_dir = input.state_dir.join(&artifacts);
    fs::create_dir_all(input.state_dir.join("artifacts"))?;
    fs::create_dir(&artifact_dir)?;
    let pending_plan = artifact_dir.join("plan.pending");
    write_record(&pending_plan, &input.policy.plan())?;
    fs::rename(pending_plan, artifact_dir.join("plan.json"))?;
    if input.policy.requires_pull_request() {
        write_record(
            &artifact_dir.join("integration-required.json"),
            &input.policy.digest,
        )?;
    }
    let project = context::assemble(
        checkout.path(),
        input.scope,
        Role::Implement,
        input.task,
        input.brief,
    )?;
    write_record(
        &artifact_dir.join("implementation-context.json"),
        &project.snapshot,
    )?;
    implement(
        store,
        input,
        &checkout,
        implementation,
        &project.prompt,
        cancel,
    )?;
    if cancel.load(Ordering::Relaxed) {
        return Err(WorkflowError::Cancelled);
    }
    let allowed = &input.policy.document.write_paths;
    let changes = match &input.policy.document.commit_subject {
        Some(subject) => checkout.commit_with_subject(allowed, subject)?,
        None => checkout.commit(allowed)?,
    };
    store.set_status(input.run, RunStatus::Checking)?;
    verify_and_review(
        store, input, &checkout, &changes, &artifacts, reviewer, cancel,
    )
}

fn implement(
    store: &Store,
    input: &Inputs<'_>,
    checkout: &Worktree,
    adapter: &mut impl Adapter,
    prompt: &str,
    cancel: &AtomicBool,
) -> Result<RecordedAttempt, WorkflowError> {
    let request = Request {
        role: Role::Implement,
        checkout: checkout.path(),
        prompt,
    };
    let timeout = Duration::from_secs(input.policy.document.timeout_seconds);
    let limit = input.policy.document.attempts;
    for attempt in 1..=limit {
        match store.execute_selected(
            input.run,
            adapter,
            &request,
            timeout,
            cancel,
            input.policy.model(Role::Implement),
        ) {
            Ok(result) => return Ok(result),
            Err(StoreError::Execution(ExecutionError::Cancelled)) => {
                return Err(WorkflowError::Cancelled);
            }
            Err(
                error @ StoreError::Execution(
                    ExecutionError::TimedOut | ExecutionError::Protocol(ProviderError::Failed),
                ),
            ) => {
                if attempt == limit || input.worker.is_some() {
                    return Err(WorkflowError::Exhausted(error));
                }
                if !checkout
                    .capture()
                    .is_ok_and(|changes| &changes.tested == checkout.base())
                {
                    return Err(error.into());
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(WorkflowError::Policy)
}

fn verify_and_review(
    store: &Store,
    input: &Inputs<'_>,
    checkout: &Worktree,
    changes: &Changes,
    artifacts: &Path,
    reviewer: &mut impl Adapter,
    cancel: &AtomicBool,
) -> Result<ReviewReady, WorkflowError> {
    let timeout = Duration::from_secs(input.policy.document.timeout_seconds);
    let mut records = Vec::new();
    let mut evidence = Vec::new();
    for (index, gate) in input.policy.document.gates.iter().enumerate() {
        let artifact = artifacts.join(format!("gate-{index}.json"));
        let mut record = gate.run_with_worker(
            checkout.path(),
            &changes.tested,
            input.environment,
            timeout,
            cancel,
            input.worker,
        )?;
        record.bind_policy(&input.policy.digest);
        record.persist(&input.state_dir.join(&artifact))?;
        if record.cancelled() {
            return Err(WorkflowError::Cancelled);
        }
        if record.outcome != GateOutcome::Passed {
            return Err(WorkflowError::GateHeld(record.name));
        }
        evidence.push(record.evidence(artifact));
        records.push(record);
    }
    let handoff = Handoff::try_from(Draft {
        version: 1,
        run_id: input.run.get(),
        source: ProviderName::Codex,
        reviewer: ProviderName::Claude,
        base: changes.base.clone(),
        tested: changes.tested.clone(),
        environment: input.environment.to_owned(),
        changed_files: changes.files.clone(),
        evidence,
        remaining_work: Vec::new(),
    })?;
    let handoff_path = input.state_dir.join(artifacts).join("handoff.json");
    write_record(&handoff_path, &handoff)?;
    let patch = checkout.patch(&changes.tested)?;
    let checks = assess_checks(input, checkout, changes, artifacts)?;
    let body = format!(
        "Acceptance criteria:\n{}\n\nValidated handoff:\n{}\n\nRead test and check changes first.\nIndependent check assessment:\n{}\n\nGit patch:\n{patch}",
        input.task,
        serde_json::to_string(&handoff)?,
        serde_json::to_string(&checks)?,
    );
    if body.len() > MAX_INPUT_BYTES {
        return Err(WorkflowError::Input);
    }
    let review = context::assemble(checkout.path(), input.scope, Role::Review, &body, None)?;
    write_record(
        &input.state_dir.join(artifacts).join("review-context.json"),
        &review.snapshot,
    )?;
    store.set_status(input.run, RunStatus::Reviewing)?;
    let result = store.execute_selected(
        input.run,
        reviewer,
        &Request {
            role: Role::Review,
            checkout: checkout.path(),
            prompt: &review.prompt,
        },
        timeout,
        cancel,
        input.policy.model(Role::Review),
    )?;
    let review = store.record_review_with_checks(
        input.run,
        &ReviewInput {
            checkout: checkout.path(),
            policy: &input.policy.digest,
            handoff: &handoff,
            gates: &records,
            result: &result,
            blocking_severity: input.policy.document.review.blocking_severity,
            reviewed_context: &review.snapshot.instructions,
        },
        checks,
        input.policy.requires_pull_request(),
    )?;
    write_record(
        &input.state_dir.join(artifacts).join("review-status.json"),
        &serde_json::json!({"findings": review.findings.len()}),
    )?;
    write_record(
        &input.state_dir.join(artifacts).join("review-details.json"),
        &review,
    )?;
    Ok(ReviewReady {
        run: input.run,
        tested: changes.tested.clone(),
        worktree: checkout.path().to_path_buf(),
        handoff: handoff_path,
        review,
    })
}

fn assess_checks(
    input: &Inputs<'_>,
    checkout: &Worktree,
    changes: &Changes,
    artifacts: &Path,
) -> Result<check_changes::Assessment, WorkflowError> {
    let checks = check_changes::assess(checkout.path(), &changes.base, &changes.tested)
        .map_err(ApprovalError::from)?;
    write_record(
        &input
            .state_dir
            .join(artifacts)
            .join("check-assessment.json"),
        &checks,
    )?;
    Ok(checks)
}

fn write_record(path: &Path, record: &impl Serialize) -> Result<(), WorkflowError> {
    use std::os::unix::fs::OpenOptionsExt;

    let bytes = serde_json::to_vec_pretty(record)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(&bytes)?;
    Ok(())
}
