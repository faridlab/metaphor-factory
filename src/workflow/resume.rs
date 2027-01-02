//! Check committed rounds, held edits and receipts before restarting.

pub(super) mod lifted;

use crate::isolation::WorkerConfig;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{
    Adapter, Dispatch, Gate, GateOutcome, GateRecord, Inputs, Policy, ReviewReady, Revision, Round,
    RunId, RunStatus, Store, StoreError, Tracker, Worker, WorkflowError, digest, review_repair,
    safety,
};
use crate::{dit::Claim, prompts::TemplateSet};

/// Continue an interrupted dispatch under its original claim.
///
/// # Errors
/// Refuses live processes, changed inputs, missing evidence and lost ownership.
pub fn resume(
    store: &Store,
    tracker: &Tracker<'_>,
    input: &Inputs<'_>,
    implementation: &mut impl Adapter,
    reviewer: &mut impl Adapter,
    cancel: &AtomicBool,
    confirmed_stopped: bool,
) -> Result<ReviewReady, WorkflowError> {
    super::execute_with_dispatch(
        store,
        tracker,
        input,
        implementation,
        reviewer,
        cancel,
        if input.policy.continuing() {
            Dispatch::Substitute
        } else {
            Dispatch::Resume(confirmed_stopped)
        },
    )
}

impl Policy {
    /// Bind the CLI request and the resolved environment to this execution.
    pub fn bind_execution(&mut self, request: String, fingerprint: [u8; 32]) {
        self.execution = Some((request, fingerprint));
    }
}

impl Store {
    // A plan decision, postponed tracker update or integration can reopen a
    // run without going through the interrupted-provider checks below.
    pub(crate) fn check_workflow(
        &self,
        run: RunId,
        policy: &Policy,
    ) -> Result<TemplateSet, WorkflowError> {
        self.verify_workflow(run, policy, false)
    }

    pub(crate) fn check_stored_workflow(
        &self,
        run: RunId,
        policy: &Policy,
    ) -> Result<(), WorkflowError> {
        self.verify_workflow(run, policy, true).map(|_| ())
    }

    fn verify_workflow(
        &self,
        run: RunId,
        policy: &Policy,
        stored_only: bool,
    ) -> Result<TemplateSet, WorkflowError> {
        let saved: Option<String> = self
            .connection
            .query_row(
                "SELECT inputs FROM run_checkpoints WHERE run_id=?1",
                [run.get()],
                |row| row.get(0),
            )
            .optional()
            .map_err(StoreError::from)?;
        if let Some(saved) = saved {
            let inputs: serde_json::Value = serde_json::from_str(&saved)?;
            policy.verify_workspace(&inputs)?;
            let set = check_templates(&inputs, policy, stored_only)?;
            if (inputs.get("route").is_some() || policy.route().is_some())
                && (inputs["policy digest"] != policy.digest
                    || policy
                        .route()
                        .is_some_and(|current| inputs.get("route") != Some(current)))
            {
                return Err(WorkflowError::Resume("route definition changed".into()));
            }
            if inputs["workflow definition"] != policy.flow.text
                || inputs["workflow sha256"] != policy.flow.sha256
            {
                return Err(WorkflowError::Resume("workflow definition changed".into()));
            }
            return Ok(set);
        }
        Ok(TemplateSet::Current)
    }

    /// Read the original direct command's paths without exposing them in the audit.
    ///
    /// # Errors
    /// Returns an error if there is no command to resume.
    pub fn resume_request(&self, run: RunId) -> Result<String, WorkflowError> {
        self.connection
            .query_row(
                "SELECT request FROM run_checkpoints WHERE run_id=?1 AND request IS NOT NULL",
                [run.get()],
                |r| r.get(0),
            )
            .optional()
            .map_err(StoreError::from)?
            .ok_or_else(|| WorkflowError::Resume("missing execution checkpoint".into()))
    }
}

// A linked run uses its root's approved plan. Hash the document itself as
// well as its receipt so a stale stored digest cannot conceal an edit.
fn plan_binding(store: &Store, id: RunId) -> Result<(Option<i64>, Option<String>), WorkflowError> {
    let link = store.slice(id).map_err(StoreError::from)?;
    let root = link
        .as_ref()
        .map_or(Ok(id), |s| RunId::new(s.root))
        .map_err(StoreError::from)?;
    let position = link
        .as_ref()
        .map(|s| i64::try_from(s.position))
        .transpose()
        .map_err(|_| WorkflowError::StalePlan)?;
    let Some(plan) = store.technical_plan(root).map_err(StoreError::from)? else {
        return Ok((position, None));
    };
    let hash = digest(&serde_json::to_vec(&(
        root,
        &plan,
        &plan.document,
        &plan.context_hash,
        &plan.approved_binding,
        &plan.operator,
        link.as_ref().map(|s| (s.previous, s.stopped)),
    ))?);
    Ok((position, Some(hash)))
}

// The first dispatch can create a plan after writing the initial checkpoint.
// Save the binding in the same transaction as the plan and slice rows.
pub(super) fn bind_plan(store: &Store, id: RunId) -> Result<(), WorkflowError> {
    let (position, plan) = plan_binding(store, id)?;
    store
        .connection
        .execute(
            r#"UPDATE run_checkpoints SET inputs=json_set(inputs,
            '$."slice position"', ?2, '$."technical plan"', ?3) WHERE run_id=?1"#,
            params![id.get(), position, plan],
        )
        .map_err(StoreError::from)?;
    Ok(())
}

fn bindings(
    store: &Store,
    input: &Inputs<'_>,
    worker: Option<&WorkerConfig>,
) -> Result<serde_json::Value, WorkflowError> {
    let (position, plan) = plan_binding(store, input.run)?;
    let policy = input.policy;
    let env: Vec<_> = policy
        .document
        .gates
        .iter()
        .map(|gate| {
            gate.environment_variables()
                .fingerprint(gate.allow_sensitive())
        })
        .collect();
    let orcargo = input
        .orcargo
        .map(|(file, target)| Ok::<_, std::io::Error>((file, target, digest(&fs::read(file)?))))
        .transpose()?;
    let mut inputs = serde_json::json!({
        "policy digest": policy.digest,
        "prompt templates": policy.prompt_fingerprint(),
        "slice position": position,
        "technical plan": plan,
        "workflow definition": policy.flow.text,
        "workflow sha256": policy.flow.sha256,
        "base revision": input.expected_base,
        "source worktree": input.source.canonicalize()?,
        "workspace": input.workspace_root.canonicalize()?,
        "scope": input.scope,
        "task digest": digest(input.task.as_bytes()),
        "brief digest": input.brief.map(|s|digest(s.as_bytes())),
        "environment": input.environment,
        "gate environment": digest(&serde_json::to_vec(&env)?),
        "completion environment": policy.document.completion_environment_variables.fingerprint(&[]),
        "worker image": input.worker.map(Worker::image_digest).or_else(||worker.map(WorkerConfig::image_digest)),
        "worker limits": input.worker.map(Worker::limits).or_else(||worker.map(WorkerConfig::limits)),
        "scenario digest": policy.scenario_digest(),
        "orcargo target": orcargo,
        "resolved environment or providers": policy.execution.as_ref().map(|(_,hash)|hash),
    });
    if policy
        .integration()
        .is_some_and(|(p, _)| p.target_moved.is_some())
    {
        inputs["target moved"] = true.into();
    }
    if let Some(hash) = policy.document.morse_fingerprint()? {
        inputs["morse configuration"] = hash.into();
    }
    if let Some(route) = policy.route() {
        inputs["route"] = route.clone();
    }
    if let Some(rules) = &policy.workspace_rules {
        inputs[crate::workspace_rules::KEY] = serde_json::to_value(rules)?;
    }
    Ok(inputs)
}

pub(super) fn start(
    store: &Store,
    input: &Inputs<'_>,
    claim: &Claim,
    keep_progress: bool,
    event: Option<&crate::history::Entry>,
) -> Result<(), WorkflowError> {
    let mut inputs = bindings(store, input, None)?;
    // A released limit can restart the same run with a fresh checkpoint.
    if !keep_progress {
        let set = store.check_workflow(input.run, input.policy)?;
        if set != TemplateSet::Current {
            inputs["prompt templates"] = input.policy.set_fingerprint(set).into();
        }
    }
    let request = input
        .policy
        .execution
        .as_ref()
        .map(|(s, _)| s)
        .filter(|s| !s.is_empty());
    let tx = store
        .connection
        .unchecked_transaction()
        .map_err(StoreError::from)?;
    if let Some(entry) = event {
        crate::history::append(&tx, entry).map_err(StoreError::from)?;
    }
    if keep_progress {
        tx.execute(
            "UPDATE run_checkpoints SET actor=?2,runner=?3 WHERE run_id=?1",
            params![input.run.get(), claim.actor, safety::processes::runner()],
        )
        .map_err(StoreError::from)?;
    } else {
        if input.policy.document.team.is_some() {
            super::team::carry(&tx, input.run, &mut inputs)?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO run_checkpoints(run_id,actor,runner,inputs,request)
        VALUES(?1,?2,?3,?4,?5)",
            params![
                input.run.get(),
                claim.actor,
                safety::processes::runner(),
                inputs.to_string(),
                request
            ],
        )
        .map_err(StoreError::from)?;
    }
    if input.policy.document.metaphor_done {
        store.require_completion(input.run)?;
    }
    store.set_status(input.run, RunStatus::Implementing)?;
    tx.commit().map_err(StoreError::from)?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(super) struct Implementation {
    pub attempt: i64,
    pub tested: Revision,
    pub claims: String,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Repair {
    Gate(String),
    Review,
}

// These guardrails must survive a crash in a repair just as they survive a
// normal loop iteration. Never persist a provider session or a whole prompt.
#[derive(Serialize, Deserialize)]
pub(super) struct Progress {
    #[serde(skip)]
    pub resuming: bool,
    pub number: Option<u8>,
    pub parent: Revision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_tree: Option<Revision>,
    pub implementation: Option<Implementation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bugfix: Option<super::bugfix::Report>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refactor: Option<super::refactor::Report>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scope_repair: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<super::team::State>,
    // Keep digests, never untrusted file names, across a crash or owner answer.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub named_paths: BTreeSet<String>,
    pub gate_repairs: u8,
    pub previous: Option<(String, Option<i32>, String, [u8; 32])>,
    pub protected: BTreeSet<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub corrected_tests: BTreeSet<PathBuf>,
    pub patches: BTreeSet<[u8; 32]>,
    pub trees: safety::Trees,
    pub repair: Option<(Repair, Option<String>)>,
    pub baseline: String,
}

pub(super) type Saved = (Progress, review_repair::History);

impl Progress {
    pub fn revision(&self) -> &Revision {
        self.implementation
            .as_ref()
            .map_or(&self.parent, |i| &i.tested)
    }

    pub fn save(&self, round: &Round<'_>) -> Result<(), WorkflowError> {
        let id = round.input.run;
        let payload = serde_json::to_string(&(self, &round.history))?;
        let tx = round
            .store
            .connection
            .unchecked_transaction()
            .map_err(StoreError::from)?;
        tx.execute(
            "UPDATE run_checkpoints SET progress=?2,receipts='{}' WHERE run_id=?1",
            params![id.get(), payload],
        )
        .map_err(StoreError::from)?;
        let status = if let Some(done) = &self.implementation {
            if round.input.policy.document.remediation.review_rounds > 0
                || round.store.hotfix_root(id)?.is_some()
            {
                crate::store::append_event(
                    &tx,
                    done.attempt,
                    "round_revision",
                    Some(done.tested.as_str()),
                )
                .map_err(StoreError::from)?;
            }
            RunStatus::Checking
        } else {
            RunStatus::Implementing
        };
        if let Some(state) = &self.team {
            state.record(round, &tx)?;
        }
        round.store.set_status(id, status)?;
        tx.commit().map_err(StoreError::from)?;
        Ok(())
    }
}

pub(super) struct Restart {
    pub claim: Claim,
    pub progress: Option<Saved>,
    pub reviewed: bool,
    pub archive: bool,
}

fn check_tree(
    store: &Store,
    input: &Inputs<'_>,
    step: &Progress,
    archive: bool,
) -> Result<bool, WorkflowError> {
    let id = input.run;
    crate::clean::held_work(
        store,
        id,
        input.source,
        input.state_dir,
        crate::clean::HeldWork::Verify,
    )
    .map_err(|e| match e.downcast::<rusqlite::Error>() {
        Ok(error) => WorkflowError::Store(error.into()),
        Err(error) => match error.downcast::<StoreError>() {
            Ok(error) => WorkflowError::Store(error),
            Err(error) => WorkflowError::Resume(
                match error.to_string().as_str() {
                    "checkpoint worktree missing" => "checkpoint worktree missing",
                    "checkpoint artifacts missing" => "checkpoint artifacts missing",
                    _ => "worktree or artifacts changed or unreadable",
                }
                .into(),
            ),
        },
    })?;
    if let Some(done) = &step.implementation {
        let valid: bool = store
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE run_id=?1 AND id=?2
                AND status='completed' AND role='implement')",
                params![id.get(), done.attempt],
                |row| row.get(0),
            )
            .map_err(StoreError::from)?;
        if !valid {
            return Err(WorkflowError::Resume(
                "implementation attempt changed".into(),
            ));
        }
    }
    let path = input.state_dir.join(format!("worktrees/run-{}", id.get()));
    let git = |args: &[&str]| crate::git::text(&path, args).map_err(super::WorktreeError::from);
    let head = git(&["rev-parse", "HEAD"])?;
    if head.trim() != step.revision().as_str() {
        return Err(WorkflowError::Resume(format!(
            "worktree revision changed from {} to {}",
            step.revision().as_str(),
            head.trim()
        )));
    }
    if git(&["rev-parse", "--abbrev-ref", "HEAD"])?.trim() != "HEAD" {
        return Err(WorkflowError::Resume(
            "worktree HEAD is no longer detached".into(),
        ));
    }
    if crate::worktree::common_directory(input.source)? != crate::worktree::common_directory(&path)?
    {
        return Err(WorkflowError::Resume("worktree repository changed".into()));
    }
    Ok(archive
        || !crate::git::is_clean(&path, &[step.revision().as_str()])
            .map_err(super::WorktreeError::from)?)
}

// Before pins existed, checkpoints used the built-in version 2 wording.
pub(super) const ORIGINAL: &str =
    "c88291453b5a0d05105e2e17b38fbb2f5d0648446df6951bcb91d28164fbdae2";

fn check_templates(
    saved: &serde_json::Value,
    policy: &Policy,
    stored_only: bool,
) -> Result<TemplateSet, WorkflowError> {
    let expected = saved
        .get("prompt templates")
        .map_or(Some(ORIGINAL), serde_json::Value::as_str);
    let current = policy.prompt_fingerprint();
    if expected == Some(current.as_str()) {
        return Ok(TemplateSet::Current);
    }
    for set in [TemplateSet::GateOnly, TemplateSet::V3] {
        if expected == Some(policy.set_fingerprint(set).as_str()) {
            return Ok(set);
        }
    }
    if expected != Some(policy.previous_fingerprint().as_str()) {
        return Err(WorkflowError::Resume(
            "prompt templates changed or unavailable".into(),
        ));
    }
    if !stored_only {
        return Err(WorkflowError::Resume("this run was started with the built-in prompts of an earlier Factory version. Finish it with that version or register a new run. Use --supersedes only for a current changes_required run on the same tracker and issue".into()));
    }
    Ok(TemplateSet::V2)
}

fn check_bindings(
    store: &Store,
    input: &Inputs<'_>,
    inputs: &str,
    stored_only: bool,
    worker: Option<&WorkerConfig>,
) -> Result<(), WorkflowError> {
    let saved: serde_json::Value = serde_json::from_str(inputs)?;
    input.policy.verify_workspace(&saved)?;
    check_templates(&saved, input.policy, stored_only)?;
    if saved["policy digest"] != input.policy.digest {
        return Err(WorkflowError::Resume("policy digest changed".into()));
    }
    let now = bindings(store, input, worker)?;
    for (field, value) in now.as_object().ok_or(WorkflowError::Policy)? {
        if field != "resolved environment or providers"
            && field != "prompt templates"
            && saved[field] != *value
        {
            return Err(WorkflowError::Resume(format!("{field} changed")));
        }
    }
    if saved["resolved environment or providers"] != now["resolved environment or providers"] {
        return Err(WorkflowError::Resume(
            "resolved environment or providers changed".into(),
        ));
    }
    Ok(())
}

fn check_source(store: &Store, input: &Inputs<'_>) -> Result<(), WorkflowError> {
    let head = crate::git::text(input.source, &["rev-parse", "HEAD"])
        .map_err(super::WorktreeError::from)?;
    if head.trim() != input.expected_base.as_str() && store.hotfix_root(input.run)?.is_none() {
        return Err(WorkflowError::Resume(format!(
            "source revision changed from {} to {}",
            input.expected_base.as_str(),
            head.trim()
        )));
    }
    Ok(())
}

// An owner answer releases the old claim. Check the same inputs before
// taking a fresh claim, without taking over the previous runner's identity.
pub(super) fn after_answer(
    store: &Store,
    input: &Inputs<'_>,
) -> Result<Option<Saved>, WorkflowError> {
    let id = input.run;
    let Some(record) = store.questions(id)?.pop() else {
        return Ok(None);
    };
    let (inputs, progress): (String, String) = store
        .connection
        .query_row(
            "SELECT inputs,progress FROM run_checkpoints WHERE run_id=?1",
            [id.get()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(StoreError::from)?;
    check_bindings(store, input, &inputs, false, None)?;
    check_source(store, input)?;
    let saved: Saved = serde_json::from_str(&progress)?;
    let step = &saved.0;
    record.check_checkpoint(step, input.policy)?;
    check_tree(store, input, step, true)?;
    if let Some(tree) = &step.held_tree {
        let path = input.state_dir.join(format!("worktrees/run-{}", id.get()));
        super::questions::verify_held(&path, &step.parent, tree.as_str())?;
    }
    Ok(Some(saved))
}

pub(super) fn check(
    store: &Store,
    input: &Inputs<'_>,
    status: RunStatus,
    confirmed: bool,
) -> Result<Restart, WorkflowError> {
    check_dispatch(store, input, status, Dispatch::Resume(confirmed))
}

pub(super) fn check_dispatch(
    store: &Store,
    input: &Inputs<'_>,
    status: RunStatus,
    dispatch: Dispatch,
) -> Result<Restart, WorkflowError> {
    let confirmed = dispatch == Dispatch::Resume(true);
    let id = input.run;
    if !matches!(
        status,
        RunStatus::Implementing
            | RunStatus::Checking
            | RunStatus::Reviewing
            | RunStatus::Interrupted
    ) {
        return Err(WorkflowError::Resume(format!(
            "run status is {}",
            status.as_str()
        )));
    }
    if store.cancel_requested(id)? {
        return Err(WorkflowError::Cancelled);
    }
    let (actor, runner, inputs, progress, reviewed, provider) = store.connection.query_row(
        "SELECT actor,runner,inputs,progress,EXISTS(SELECT 1 FROM reviews WHERE run_id=?1),
                EXISTS(SELECT 1 FROM attempts WHERE run_id=?1 AND status IN ('running','interrupted')
                       AND role IN ('implement','review','plan'))
         FROM run_checkpoints WHERE run_id=?1",
        [id.get()],
        |row| {
            Ok((
                row.get(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, bool>(5)?,
            ))
        },
    ).optional().map_err(StoreError::from)?
        .ok_or_else(|| WorkflowError::Resume("missing checkpoint".into()))?;
    if status == RunStatus::Interrupted && !confirmed {
        return Err(WorkflowError::Resume(
            "cleanup was not confirmed. Check processes and retry with --confirmed-stopped".into(),
        ));
    }
    if dispatch == Dispatch::Substitute && runner.is_some() && runner == safety::processes::runner() {
        safety::processes::check_groups(input.state_dir, id, false)
    } else {
        safety::processes::check_stopped(input.state_dir, id, runner.as_deref(), confirmed)
    }
        .map_err(|e| WorkflowError::Resume(e.to_string()))?;
    // A complete review may only need publication. If verification would
    // reopen it, take_over checks the current prompts before changing state.
    check_bindings(store, input, &inputs, reviewed, None)?;
    check_source(store, input)?;
    let mut progress: Option<Saved> = progress.as_deref().map(serde_json::from_str).transpose()?;
    let claim = Claim {
        actor,
        issue_id: store.issue_binding(id)?.ok_or(StoreError::IssueBinding)?,
    };
    if (reviewed || matches!(status, RunStatus::Checking | RunStatus::Reviewing))
        && progress
            .as_ref()
            .is_none_or(|(step, _)| step.implementation.is_none())
    {
        return Err(WorkflowError::Resume(
            "missing implementation revision".into(),
        ));
    }
    let archive = match &mut progress {
        Some((step, _)) => restore_progress(store, input, step, provider, false)?,
        None => true,
    };
    Ok(Restart {
        claim,
        progress,
        reviewed,
        archive,
    })
}

// Restore only committed state. A partial writer's files stay in the archive.
fn restore_progress(
    store: &Store,
    input: &Inputs<'_>,
    step: &mut Progress,
    provider: bool,
    lifted: bool,
) -> Result<bool, WorkflowError> {
    let (pending, writer_pending) = if input.policy.has_fallback() {
        store.pending_switches(input.run)?
    } else {
        (false, false)
    };
    let archive = step.held_tree.is_some() || step.scope_repair || provider || pending;
    if writer_pending {
        step.named_paths.clear();
    }
    step.scope_repair = false;
    if step.held_tree.is_some() {
        store
            .questions(input.run)?
            .last()
            .ok_or(WorkflowError::InvalidQuestion)?
            .check_checkpoint(step, input.policy)?;
    }
    let move_tree = check_tree(store, input, step, archive)?;
    if move_tree && !archive && !lifted {
        return Err(WorkflowError::Resume(
            "worktree contains uncommitted changes".into(),
        ));
    }
    Ok(move_tree)
}

impl Restart {
    // Publication (and any subsequent completion check) already has its own
    // receipt. Before that boundary a new verification invalidates the review.
    pub(super) fn needs_verification(
        &self,
        store: &Store,
        input: &Inputs<'_>,
        tracker: &Tracker<'_>,
    ) -> Result<bool, WorkflowError> {
        if !self.reviewed {
            return Ok(true);
        }
        let id = input.run.get();
        let (step, _) = self
            .progress
            .as_ref()
            .ok_or(WorkflowError::ReviewMismatch)?;
        if store
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM local_reviews WHERE run_id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(StoreError::from)?
        {
            return Ok(false);
        }
        if let Tracker::Shared(shared) = tracker {
            match shared.verify_approval(store.run(input.run)?.task.issue(), step.revision()) {
                Ok(()) => return Ok(false),
                Err(super::DitError::StaleClaim) => (),
                Err(error) => return Err(error.into()),
            }
        }
        let policy = &input.policy.document;
        if policy.selecting()
            || policy.slot.is_some()
            || policy.browser.is_some()
            || policy.migrations.is_some()
            || policy.hidden_scenarios.is_some()
        {
            return Ok(true);
        }
        let mut folder = input.state_dir.join(format!("artifacts/run-{id}"));
        if let Some(number) = step.number {
            folder.push(format!("round-{number}"));
        }
        for (index, gate) in policy.gates.iter().enumerate() {
            if !gate.reusable() {
                return Ok(true);
            }
            if policy
                .refactor
                .as_ref()
                .is_some_and(|settings| settings.includes(gate))
            {
                if step
                    .refactor
                    .as_ref()
                    .is_none_or(|report| !report.cached_pair(input, gate, step.revision()))
                {
                    return Ok(true);
                }
                continue;
            }
            if policy
                .bugfix
                .as_ref()
                .is_some_and(|settings| settings.gate == gate.name())
            {
                if step
                    .bugfix
                    .as_ref()
                    .is_none_or(|report| !report.cached_pair(input, gate, step.revision()))
                {
                    return Ok(true);
                }
                continue;
            }
            let path = folder.join(format!("gate-{index}.json"));
            if cached(
                store,
                input,
                gate,
                step.revision(),
                &path,
                &format!("$.g{index}"),
                &digest(b"null"),
            )?
            .is_none()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn take_over(
        &mut self,
        store: &Store,
        input: &Inputs<'_>,
        tracker: &Tracker<'_>,
    ) -> Result<(), WorkflowError> {
        let verify = self.needs_verification(store, input, tracker)?;
        if verify {
            if self.reviewed {
                store.check_workflow(input.run, input.policy)?;
            }
            tracker.verify_claim(&self.claim)?;
        } else if input.policy.document.change_size.is_some() {
            // A completed review can go straight to publication without preparing a candidate.
            let (step, _) = self
                .progress
                .as_ref()
                .ok_or(WorkflowError::ReviewMismatch)?;
            let path = input
                .state_dir
                .join(format!("worktrees/run-{}", input.run.get()));
            let changes =
                super::Changes::between(&path, input.expected_base, step.revision().clone())?;
            crate::hotfix::guard_change(store, input.run, &path, &changes.tested)?;
            store.record_size(input, &path, &changes)?;
        }
        let _attempt = store.lock_and_reconcile(input.run)?;
        store.clean_stopped(input.run, safety::worker_config().as_deref())?;
        let tx = store
            .connection
            .unchecked_transaction()
            .map_err(StoreError::from)?;
        let id = input.run.get();
        let implemented = self
            .progress
            .as_ref()
            .is_some_and(|(step, _)| step.implementation.is_some());
        let status = if implemented {
            RunStatus::Checking
        } else {
            RunStatus::Implementing
        };
        store.set_status(input.run, status)?;
        if verify && self.reviewed {
            tx.execute("DELETE FROM reviews WHERE run_id=?1", [id])
                .map_err(StoreError::from)?;
            tx.execute(
                "UPDATE run_acceptance SET attempt_id=NULL,evidence=NULL WHERE run_id=?1",
                [id],
            )
            .map_err(StoreError::from)?;
            tx.execute("UPDATE run_controls SET closed=0 WHERE run_id=?1", [id])
                .map_err(StoreError::from)?;
            self.reviewed = false;
        }
        tx.execute(
            "UPDATE run_checkpoints SET runner=?2 WHERE run_id=?1",
            params![id, safety::processes::runner()],
        )
        .map_err(StoreError::from)?;
        tx.commit().map_err(StoreError::from)?;
        Ok(())
    }
}

// Move incomplete output out of the way of create_new writes. Keep earlier
// rounds and the receipt/log pairs in place for the audit and handoff.
pub(super) fn prepare_artifacts(root: &Path, progress: &Progress) -> Result<(), WorkflowError> {
    let archive = tempfile::Builder::new()
        .prefix("interrupted-")
        .tempdir_in(root)?
        .keep();
    for folder in [
        Some(root.to_owned()),
        progress.number.map(|n| root.join(format!("round-{n}"))),
    ]
    .into_iter()
    .flatten()
    {
        if !folder.try_exists()? {
            continue;
        }
        if !fs::symlink_metadata(&folder)?.is_dir() {
            return Err(WorkflowError::Resume("round directory changed".into()));
        }
        let destination = if folder == root {
            archive.clone()
        } else {
            let p = archive.join("round");
            fs::create_dir(&p)?;
            p
        };
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if (folder == root && super::review_saved::is_record(&text))
                || text.starts_with("interrupted-")
                || text.starts_with("round-")
                || text == "baseline"
                || (text.starts_with("gate-")
                    && matches!(
                        Path::new(&name).extension().and_then(|s| s.to_str()),
                        Some("json" | "log")
                    ))
            {
                continue;
            }
            fs::rename(entry.path(), destination.join(name))?;
        }
    }
    Ok(())
}

fn cached(
    store: &Store,
    input: &Inputs<'_>,
    gate: &Gate,
    tested: &Revision,
    path: &Path,
    key: &str,
    slot: &str,
) -> Result<Option<GateRecord>, WorkflowError> {
    let prior: Option<String> = store
        .connection
        .query_row(
            "SELECT json_extract(receipts,?2) FROM run_checkpoints WHERE run_id=?1",
            params![input.run.get(), key],
            |r| r.get(0),
        )
        .map_err(StoreError::from)?;
    if let Some(prior) = prior {
        let Ok(bytes) = crate::clean::read_evidence(input.state_dir, path) else {
            return Ok(None);
        };
        if prior == format!("{slot}:{}", digest(&bytes)) {
            let record: GateRecord = serde_json::from_slice(&bytes)?;
            if record.name == gate.name()
                && gate.matches_extension(&record)
                && record.bound_to(&input.policy.digest)
                && record.revision == *tested
                && record.outcome == GateOutcome::Passed
                && record.environment == input.environment
                && record.image_digest.as_deref() == input.worker.map(Worker::image_digest)
            {
                return Ok(Some(record));
            }
        }
    }
    Ok(None)
}

impl Round<'_> {
    pub(super) fn cached_gate(
        &self,
        index: usize,
        gate: &Gate,
        tested: &Revision,
        artifact: &Path,
        slot: &str,
    ) -> Result<Option<GateRecord>, WorkflowError> {
        if self.input.policy.document.selecting() || !gate.reusable() {
            return Ok(None);
        }
        let key = format!("$.g{index}");
        let path = self.input.state_dir.join(artifact);
        let saved = cached(self.store, self.input, gate, tested, &path, &key, slot)?;
        if saved.is_some() {
            super::steps::Step::new(self.store, self.input.run, self.checkout.base(), tested)
                .reused(gate)?;
        } else {
            self.store
                .connection
                .execute(
                    "UPDATE run_checkpoints SET receipts=json_remove(receipts,?2) WHERE run_id=?1",
                    params![self.input.run.get(), key],
                )
                .map_err(StoreError::from)?;
        }
        Ok(saved)
    }
}

impl Progress {
    pub fn initial(round: &Round<'_>, baseline: String) -> Result<Self, WorkflowError> {
        let parent = round.checkout.base().clone();
        let mut trees = safety::Trees::default();
        if round.number.is_some() {
            trees.observe(round.checkout.path(), parent.as_str())?;
        }
        let step = Self {
            resuming: false,
            parent,
            held_tree: None,
            trees,
            baseline,
            number: round.number,
            protected: super::repair::definitions(round.input.policy, round.checkout.path()),
            scope_repair: false,
            team: super::team::State::initial(round)?,
            named_paths: BTreeSet::new(),
            gate_repairs: round.input.policy.document.remediation.gate_attempts,
            repair: None,
            implementation: None,
            bugfix: None,
            refactor: None,
            previous: None,
            corrected_tests: BTreeSet::new(),
            patches: BTreeSet::new(),
        };
        step.save(round)?;
        Ok(step)
    }

    pub fn implemented(
        &mut self,
        round: &Round<'_>,
        tested: &Revision,
        report: &super::RecordedAttempt,
    ) -> Result<(), WorkflowError> {
        let criteria = round.input.policy.requires_criteria();
        let explain = round.input.policy.document.explanation.is_some();
        let claims = if criteria || explain {
            crate::acceptance::checkpoint_claims(
                report.output(),
                round.input.scanner(),
                criteria,
                explain,
            )?
        } else {
            String::new()
        };
        self.scope_repair = false;
        self.named_paths.clear();
        self.held_tree = None;
        self.implementation = Some(Implementation {
            attempt: report.id,
            tested: tested.clone(),
            claims,
        });
        self.save(round)?;
        if let Some(state) = &mut self.team {
            state.clear();
        }
        Ok(())
    }
}

impl Restart {
    pub fn publish(
        &self,
        store: &Store,
        tracker: &Tracker<'_>,
        input: &Inputs<'_>,
        cancel: &AtomicBool,
    ) -> Result<ReviewReady, WorkflowError> {
        let root = input
            .state_dir
            .join(format!("artifacts/run-{}", input.run.get()));
        let bytes = crate::clean::read_evidence(input.state_dir, &root.join("review-details.json"))
            .map_err(std::io::Error::other)?;
        let mismatch: Option<String> = store
            .connection
            .query_row(
                "SELECT CASE
                    WHEN c.review_digest IS NOT ?2 THEN 'review details'
                    WHEN r.worktree IS NOT t.worktree THEN 'review worktree'
                    WHEN r.revision IS NOT ?3 THEN 'review revision'
                    WHEN r.policy IS NOT ?4 THEN 'review policy digest'
                    WHEN r.environment IS NOT ?5 THEN 'review environment'
                 END FROM run_checkpoints c JOIN reviews r USING(run_id)
                 JOIN run_retention t USING(run_id) WHERE c.run_id=?1",
                params![
                    input.run.get(),
                    digest(&bytes),
                    self.progress
                        .as_ref()
                        .ok_or(WorkflowError::ReviewMismatch)?
                        .0
                        .revision()
                        .as_str(),
                    input.policy.digest,
                    input.environment
                ],
                |row| row.get(0),
            )
            .map_err(StoreError::from)?;
        if let Some(field) = mismatch {
            return Err(WorkflowError::Resume(format!("{field} changed")));
        }
        let review = serde_json::from_slice(&bytes)?;
        let tested = super::resume_review_locked(store, tracker, input, cancel)?;
        Ok(ReviewReady {
            run: input.run,
            tested,
            review,
            worktree: input
                .state_dir
                .join(format!("worktrees/run-{}", input.run.get())),
            handoff: root.join("handoff.json"),
            draft_decision_for_owner: self
                .progress
                .as_ref()
                .and_then(|(_, history)| history.owner_note()),
            // Publishing the saved review above already recorded its health.
            health: None,
            measurement: None,
        })
    }
}

// A published review can bypass the normal verification loop. Keep its
// original receipts intact and repeat external checks before finishing.
pub(super) fn refresh_external_gates(
    store: &Store,
    input: &Inputs<'_>,
    checkout: &Path,
    tested: &Revision,
    cancel: &AtomicBool,
) -> Result<(), WorkflowError> {
    let mut gates = input
        .policy
        .document
        .gates
        .iter()
        .enumerate()
        .filter(|(_, gate)| {
            gate.is_extension() || matches!(gate.operation, crate::gates::Operation::Ci(_))
        })
        .peekable();
    if gates.peek().is_none() {
        return Ok(());
    }
    let id = input.run;
    let _watch = crate::supervisor::watch_run(store, id, cancel)?;
    // Saving a review normally closes cancellation. Reopen it for this wait.
    let status = store.run(id)?.status;
    store.set_status(id, RunStatus::Checking)?;
    store
        .connection
        .execute(
            "UPDATE run_controls SET closed=0 WHERE run_id=?1",
            [id.get()],
        )
        .map_err(StoreError::from)?;
    for (index, gate) in gates {
        let kind = if gate.is_extension() {
            "extension"
        } else {
            "ci"
        };
        let path = input.state_dir.join(format!(
            "artifacts/run-{}/{kind}-resume-{index}.json",
            id.get()
        ));
        let execute = || {
            let step = super::steps::Step::new(store, id, input.expected_base, tested);
            step.start(&gate.event_name(None))?;
            let result = gate.run_with_worker(
                checkout,
                tested,
                input.environment,
                std::time::Duration::from_secs(input.policy.document.timeout_seconds),
                cancel,
                (input.worker, input.scanner()),
            );
            let finished = step.gate(gate, &result, None);
            let mut record = result?;
            finished?;
            record.bind_policy(&input.policy.digest);
            record.persist(&path)?;
            Ok(record)
        };
        let result = input
            .policy
            .resource_limits
            .run(store, id, gate.resources(), cancel, execute);
        if let Err(error) = &result {
            let held = if error.unconfirmed_stop() {
                RunStatus::Interrupted
            } else if error.cancelled() {
                RunStatus::Cancelled
            } else {
                status
            };
            store.finish_error(input, None, held, error)?;
        }
        let record = result?;
        if record.cancelled() {
            store.finish_result(id, RunStatus::Cancelled)?;
            return Err(WorkflowError::Cancelled);
        }
        if record.outcome != GateOutcome::Passed {
            let error = WorkflowError::GateHeld(record.hold_reason());
            store.stop_workflow(input, RunStatus::GateHeld, &error)?;
            return Err(error);
        }
    }
    if !input.policy.document.metaphor_done && store.close_cancellation(id)? {
        store.finish_result(id, RunStatus::Cancelled)?;
        return Err(WorkflowError::Cancelled);
    }
    if status == RunStatus::TrackerHeld {
        store.wait_for_tracker(id, input.scanner())?;
    } else {
        store.set_status(id, status)?;
    }
    Ok(())
}

pub(super) fn completion_stop(
    store: &Store,
    input: &Inputs<'_>,
    error: WorkflowError,
) -> Result<Revision, WorkflowError> {
    if safety::check().is_err() {
        store.finish_error(
            input,
            None,
            RunStatus::TrackerHeld,
            &WorkflowError::Cancelled,
        )?;
        return Err(WorkflowError::Cancelled);
    }
    let status = if error.cancelled() {
        RunStatus::Cancelled
    } else if error.unconfirmed_stop() {
        RunStatus::Interrupted
    } else if matches!(
        error,
        WorkflowError::GateHeld(_) | WorkflowError::Gate(super::GateError::Secret(_))
    ) {
        RunStatus::GateHeld
    } else {
        RunStatus::TrackerHeld
    };
    store.finish_error(input, None, status, &error)?;
    Err(error)
}
