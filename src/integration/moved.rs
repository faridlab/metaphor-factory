//! One approval turn, from the first target read to the durable delivery receipt.
use std::{fmt::Write as _, fs, path::Path};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    ApprovedRun, IntegrationError, IntegrationPolicy, IntegrationReceipt, Mode, Revision, RunId,
    Store,
};
use crate::{
    dit::Tracker,
    gates::{Gate, Operation},
    handoff::Handoff,
    isolation::WorkerConfig,
    safety,
    secret_scan::Scanner,
    workflow::{Policy, weekly},
};

pub(crate) mod git_steps;
mod history;
mod shared;
#[cfg(test)]
mod tests;
pub(crate) use history::audit;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TargetMoved {
    #[serde(default)]
    merge: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    shared: Vec<shared::Rule>,
}

impl TargetMoved {
    pub(super) fn validate(&self, mode: Mode, gates: &[Gate]) -> Result<(), IntegrationError> {
        if self.merge && mode != Mode::Push {
            return Err(IntegrationError::Recheck(
                "target_moved.merge requires push mode".into(),
            ));
        }
        if gates
            .iter()
            .any(|gate| matches!(gate.operation, Operation::Ci(_)))
        {
            return Err(IntegrationError::Recheck(
                "target_moved cannot use a CI gate because CI requires publication first".into(),
            ));
        }
        shared::validate(&self.shared).map_err(|error| IntegrationError::Recheck(error.to_string()))
    }
}

#[derive(Default, Clone, Copy)]
pub struct Options<'a> {
    pub tracker: Option<&'a Tracker<'a>>,
    pub operator: Option<&'a str>,
    pub worker: Option<&'a WorkerConfig>,
    pub change_set: Option<&'a crate::change_set::Delivery<'a>>,
}

impl Store {
    /// Publish under the workflow lease, using the operator's tracker and worker.
    /// # Errors
    /// Refuses stale approvals, unsafe destinations and failed rechecks.
    pub fn integrate_with_options(
        &self,
        run: RunId,
        execution_policy: &crate::workflow::Policy,
        artifacts: &Path,
        options: Options<'_>,
        presence: Option<&crate::presence::Settings>,
    ) -> Result<IntegrationReceipt, IntegrationError> {
        let _scope = crate::safety::for_store(self)?;
        crate::safety::check()?;
        if let Some(name) = self.open_change_set(run)? {
            if options
                .change_set
                .is_none_or(|step| step.name != name || step.run.get() != run.get())
            {
                return Err(IntegrationError::Recheck(format!(
                    "run belongs to open change set {name}. Use changeset integrate {name}"
                )));
            }
        } else if options.change_set.is_some() {
            return Err(IntegrationError::Approval);
        }
        let (policy, digest) = execution_policy
            .integration()
            .ok_or(IntegrationError::Policy)?;
        self.check_stored_workflow(run, execution_policy)
            .map_err(|_| IntegrationError::Evidence)?;
        let approved = self.approved_integration(run, digest, policy)?;
        if options.change_set.is_some_and(|step| {
            step.revision != &approved.revision || step.attempt != approved.attempt
        }) {
            return Err(IntegrationError::Approval);
        }
        if let Some(settings) = &policy.target_moved {
            return publish(
                self,
                run,
                execution_policy,
                artifacts,
                approved,
                options,
                (settings, presence),
            );
        }
        self.approval_proof(run, &approved.revision, presence)?;
        if options.operator.is_some() {
            return Err(IntegrationError::Policy);
        }
        if let Some(crate::dit::Tracker::Shared(shared)) = options.tracker {
            shared.verify_approval(self.run(run)?.task.issue(), &approved.revision)?;
        }
        let _lease = if let Some(step) = options.change_set {
            let lease = git_steps::lock(&approved.worktree).map_err(retry)?;
            let tip = git_steps::target(&approved.worktree, policy, run, &approved.account)
                .map_err(retry)?;
            step.check_tip(&approved.worktree, &tip).map_err(retry)?;
            Some(lease)
        } else {
            None
        };
        self.deliver(
            run,
            execution_policy,
            artifacts,
            approved,
            None,
            (presence, options.change_set),
        )
    }

    /// Resolve operator inputs against the original workflow checkpoint.
    /// # Errors
    /// Refuses missing inputs, changed isolation or changed hidden scenarios.
    pub fn recheck_policy(
        &self,
        run: RunId,
        worker: Option<&WorkerConfig>,
        load: impl FnOnce(&Path, &str, Option<&Value>) -> Result<Policy>,
    ) -> Result<Policy> {
        let saved: String = self.connection.query_row(
            "SELECT inputs FROM run_checkpoints WHERE run_id=?1",
            [run.get()],
            |row| row.get(0),
        )?;
        let inputs: Value = serde_json::from_str(&saved)?;
        let source = Path::new(
            inputs["source worktree"]
                .as_str()
                .context("missing review source")?,
        );
        let base = inputs["base revision"]
            .as_str()
            .context("missing review base")?;
        let mut policy = load(source, base, inputs.get("route"))?;
        policy.bind_workspace(crate::workspace_rules::Bound::saved(
            inputs.get(crate::workspace_rules::KEY),
        )?)?;
        policy.bind_account(&crate::spaces::Account::for_run(self, run)?)?;
        ensure!(
            inputs["scenario digest"] == json!(policy.scenario_digest())
                && inputs["worker image"] == json!(worker.map(WorkerConfig::image_digest))
                && inputs["worker limits"] == json!(worker.map(WorkerConfig::limits)),
            "recheck inputs changed; restore the approved configuration and repeat run integrate"
        );
        Ok(policy)
    }
}

#[derive(Deserialize)]
struct Decision {
    approved_revision: Revision,
    approved_base: Revision,
    target_revision: Revision,
    final_revision: Option<Revision>,
    outcome: String,
    patch_id: Option<String>,
    detail: Value,
    exception_operator: Option<String>,
    skipped_run: Option<i64>,
    merged_at: Option<String>,
    returned_at: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Proof {
    pub(super) approved_revision: Revision,
    approved_base: Revision,
    target_revision: Revision,
    pub(super) final_revision: Revision,
    outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    pub(super) merged: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    target_moved_since: bool,
    #[serde(skip)]
    pub(super) published_pr: Option<u64>,
}

struct Turn<'a> {
    store: &'a Store,
    run: RunId,
    document: &'a Policy,
    policy: &'a IntegrationPolicy,
    artifacts: &'a Path,
    options: Options<'a>,
}

pub(super) fn retry(error: anyhow::Error) -> IntegrationError {
    let mut message = format!("{error:#}");
    if !message.contains("repeat run integrate") && !message.contains("integrate it first") {
        message.push_str("; resolve this and repeat run integrate");
    }
    IntegrationError::Retry { message, error }
}

fn publish(
    store: &Store,
    run: RunId,
    document: &Policy,
    artifacts: &Path,
    approved: ApprovedRun,
    options: Options<'_>,
    (settings, presence): (&TargetMoved, Option<&crate::presence::Settings>),
) -> Result<IntegrationReceipt, IntegrationError> {
    let (policy, _) = document.integration().ok_or(IntegrationError::Policy)?;
    let turn = Turn {
        store,
        run,
        document,
        policy,
        artifacts,
        options,
    };
    let _lease = git_steps::lock(&approved.worktree).map_err(retry)?;
    // A held outcome that still waits for its return needs no proof: nothing is
    // delivered, the issue only goes back. Everything else is checked before the
    // comparison and its gates start.
    let previous = Decision::load(&store.connection, approved.attempt, None).map_err(retry)?;
    if options.change_set.is_some()
        && previous
            .as_ref()
            .is_some_and(|d| !matches!(d.outcome.as_str(), "unchanged" | "already_merged"))
    {
        return Err(IntegrationError::Recheck(
            "prior recheck requires a new run for this change set".into(),
        ));
    }
    let waiting = previous.as_ref().is_some_and(|last| {
        last.final_revision.is_none() && last.approved_revision == approved.revision
    });
    if !waiting {
        store.approval_proof(run, &approved.revision, presence)?;
    }
    let (decision, moved, number) = turn
        .decide(&approved, settings.merge, previous)
        .map_err(retry)?;
    if options.change_set.is_some()
        && !(decision.outcome == "already_merged"
            || (decision.outcome == "unchanged"
                && decision.final_revision.as_ref() == Some(&approved.revision)))
    {
        return Err(IntegrationError::Evidence);
    }
    if decision.final_revision.is_none() {
        let message = held_message(
            &decision.outcome,
            decision.target_revision.as_str(),
            &decision.detail,
        );
        if let Err(error) = turn.return_issue(&approved, &decision, &message) {
            return Err(IntegrationError::Recheck(format!(
                "{message} Return pending ({error}); repeat run integrate {}.",
                run.get()
            )));
        }
        return Err(IntegrationError::Recheck(message));
    }
    if decision.outcome == "kept" {
        turn.verify_shared(&approved).map_err(retry)?;
    }
    let proof = decision.proof(number)?;
    // The gates of the comparison can run for a long time.
    store.approval_proof(run, &approved.revision, presence)?;
    let mut receipt = if proof.outcome == "already_merged" {
        IntegrationReceipt {
            revision: proof.final_revision.clone(),
            branch: String::new(),
            pull_request: None,
            issue: approved.issue,
            recheck: Some(proof),
        }
        .save(
            artifacts,
            store,
            approved.contracts.as_ref(),
            policy.mode,
            options.change_set,
        )?
    } else {
        store.deliver(
            run,
            document,
            artifacts,
            approved,
            Some(proof),
            (presence, options.change_set),
        )?
    };
    if let Some(record) = &mut receipt.recheck {
        record.target_moved_since = moved;
    }
    Ok(receipt)
}

impl Turn<'_> {
    fn decide(
        &self,
        approved: &ApprovedRun,
        merge: bool,
        previous: Option<Decision>,
    ) -> Result<(Decision, bool, Option<u64>)> {
        let db = &self.store.connection;
        let mut skipped = None;
        let mut operator: Option<String> = None;
        if let Some(last) = &previous {
            ensure!(
                last.approved_revision == approved.revision,
                "recheck approval changed"
            );
            if last.final_revision.is_none() {
                return Ok((previous.context("missing decision")?, false, None));
            }
            skipped = last.skipped_run;
            operator.clone_from(&last.exception_operator);
        } else if let Some(id) = history::earlier(self.store, self.run, approved.attempt)? {
            let Some(name) = self.options.operator else {
                bail!("run {id} was approved earlier for this repository; integrate it first");
            };
            operator = Some(self.store.approval_operator(name)?.to_owned());
            skipped = Some(id);
        }
        self.verify_shared(approved)?;
        let root = &approved.worktree;
        let tip = git_steps::target(root, self.policy, self.run, &approved.account)?;
        if let Some(step) = self.options.change_set {
            step.check_tip(root, &tip)?;
        }
        let file = self.artifacts.join("integration.json");
        if file.try_exists()? {
            let saved: IntegrationReceipt = serde_json::from_slice(&fs::read(file)?)?;
            let receipt = saved.recheck.context("missing integration recheck")?;
            let record =
                Decision::load(db, approved.attempt, Some(receipt.target_revision.as_str()))?
                    .context("missing published decision")?;
            ensure!(
                record.approved_revision == approved.revision
                    && record.final_revision.as_ref() == Some(&saved.revision)
                    && receipt.final_revision == saved.revision
                    && receipt.approved_revision == approved.revision
                    && (self.policy.mode != Mode::PullRequest
                        || saved.pull_request.is_some()
                        || record.outcome == "already_merged"),
                "published revision does not match approval"
            );
            return Ok((
                record,
                tip != receipt.target_revision,
                saved.pull_request.map(|pr| pr.number),
            ));
        }
        if let Some(mut last) = previous {
            // A successful target push or task publication may have lost its response.
            if last.merged_at.is_some()
                || last.outcome == "already_merged"
                || last.target_revision == tip
                || (!merge && self.has_branch(approved, &last)?)
            {
                let moved = last.target_revision != tip;
                return Ok((last, moved, None));
            }
            if merge
                && let Some(head) = &last.final_revision
                && git_steps::ancestor(root, head, &tip)?
            {
                last.merged_at = Some(mark_merged(
                    self.store,
                    approved.attempt,
                    &last.target_revision,
                    head,
                )?);
                return Ok((last, true, None));
            }
            if let Some(saved) = Decision::load(db, approved.attempt, Some(tip.as_str()))? {
                return Ok((saved, false, None));
            }
        }
        let mut record = self.compare(approved, tip)?;
        record.exception_operator = operator;
        record.skipped_run = skipped;
        record.insert(db, self.run, approved.attempt)?;
        Ok((record, false, None))
    }

    fn verify_shared(&self, approved: &ApprovedRun) -> Result<()> {
        if let Some(Tracker::Shared(shared)) = self.options.tracker {
            shared.verify_approval(self.store.run(self.run)?.task.issue(), &approved.revision)?;
        }
        Ok(())
    }

    fn has_branch(&self, approved: &ApprovedRun, last: &Decision) -> Result<bool> {
        let head = last
            .final_revision
            .as_ref()
            .context("missing delivery revision")?;
        let reference = format!(
            "refs/heads/{}{}-{}",
            self.policy.branch_prefix,
            self.run.get(),
            head.as_str()
        );
        let local = crate::git::text(
            &approved.worktree,
            &["for-each-ref", "--format=%(objectname)", &reference],
        )?;
        if !local.is_empty() {
            return Ok(true);
        }
        if self.policy.mode == Mode::LocalBranch {
            return Ok(false);
        }
        let url = self
            .policy
            .destination(&approved.worktree, &approved.account)?;
        Ok(!approved
            .account
            .remote_text(
                &approved.worktree,
                url,
                &["ls-remote", "--refs", "--", url, &reference],
            )?
            .is_empty())
    }

    fn compare(&self, approved: &ApprovedRun, tip: Revision) -> Result<Decision> {
        let handoff = Handoff::decode(&fs::read(self.artifacts.join("handoff.json"))?)?;
        let details = handoff.details();
        let base: String = self.store.connection.query_row(
            r#"SELECT json_extract(inputs,'$."base revision"') FROM run_checkpoints WHERE run_id=?1"#,
            [self.run.get()],
            |row|row.get(0),
        )?;
        ensure!(
            details.run_id == self.run.get()
                && details.tested == approved.revision
                && details.base.as_str() == base,
            "handoff does not match approval"
        );
        let mut record = Decision {
            approved_revision: approved.revision.clone(),
            approved_base: details.base.clone(),
            target_revision: tip,
            final_revision: None,
            outcome: String::new(),
            patch_id: None,
            detail: json!({}),
            exception_operator: None,
            skipped_run: None,
            merged_at: None,
            returned_at: None,
        };
        record.check(self, approved)?;
        crate::approval::verify_checkout(&approved.worktree, approved.revision.as_str())?;
        Ok(record)
    }

    fn return_issue(
        &self,
        approved: &ApprovedRun,
        decision: &Decision,
        message: &str,
    ) -> Result<()> {
        self.store.integration_conflict(self.run, true)?;
        if decision.returned_at.is_none() {
            safety::check()?;
            let task = self.store.run(self.run)?.task;
            let direct = Tracker::Registered(task.tracker());
            let tracker = self.options.tracker.unwrap_or(&direct);
            tracker.cancel_review(
                self.store,
                &approved.issue,
                self.run,
                &approved.revision,
                Some(message),
            )?;
            self.store.connection.execute(
                "UPDATE integration_rechecks SET returned_at=CURRENT_TIMESTAMP
                 WHERE attempt_id=?1 AND target_revision=?2",
                params![approved.attempt, decision.target_revision.as_str()],
            )?;
        }
        Ok(())
    }
}

impl Decision {
    fn check(&mut self, turn: &Turn<'_>, approved: &ApprovedRun) -> Result<()> {
        let root = &approved.worktree;
        let tip = &self.target_revision;
        let base = &self.approved_base;
        let revision = &self.approved_revision;
        let scanner = Scanner::new(turn.store.state_dir()?, &[]);
        if tip == base {
            self.outcome = "unchanged".into();
            self.final_revision = Some(revision.clone());
        } else if git_steps::ancestor(root, revision, tip)? {
            self.outcome = "already_merged".into();
            self.final_revision = Some(tip.clone());
        } else if turn.options.change_set.is_some() {
            bail!("target moved after the set was tested. Start a new run");
        } else if !git_steps::ancestor(root, base, tip)? {
            self.outcome = "rewritten".into();
        } else {
            if let Some(settings) = &turn.policy.target_moved
                && !settings.shared.is_empty()
                && shared::check(self, turn, approved, &settings.shared, scanner)?
            {
                return Ok(());
            }
            let base = &self.approved_base;
            let tip = &self.target_revision;
            let revision = &self.approved_revision;
            let replay = git_steps::rebase(approved, base, tip, turn.store.state_dir()?, turn.run)?;
            let head = match replay {
                git_steps::Replay::Conflict(paths) => {
                    self.outcome = "conflict".into();
                    self.detail = json!({"files":safe_names(&paths,scanner)});
                    return Ok(());
                }
                git_steps::Replay::Head(head) => head,
            };
            if head == *tip {
                self.outcome = "already_merged".into();
                self.final_revision = Some(head);
                return Ok(());
            }
            let original = git_steps::patch_id(root, base.as_str(), revision.as_str())?;
            self.patch_id = git_steps::patch_id(root, tip.as_str(), head.as_str())?;
            let commits = git_steps::commits(root, tip, &head)?;
            if original.is_none()
                || original != self.patch_id
                || commits.len() != git_steps::commits(root, base, revision)?.len()
            {
                let paths = git_steps::files(
                    root,
                    &[
                        "diff",
                        "--no-renames",
                        "--name-only",
                        "-z",
                        base.as_str(),
                        revision.as_str(),
                        "--",
                    ],
                )?;
                self.outcome = "changed".into();
                self.detail = json!({"files":safe_names(&paths,scanner)});
                return Ok(());
            }
            let checks = tempfile::Builder::new()
                .prefix("recheck-")
                .tempdir_in(turn.artifacts)?
                .keep();
            self.recheck(turn, root, head, &checks, scanner)?;
        }
        Ok(())
    }

    fn recheck(
        &mut self,
        turn: &Turn<'_>,
        root: &Path,
        head: Revision,
        checks: &Path,
        scanner: Scanner<'_>,
    ) -> Result<()> {
        if turn.document.protects_paths() {
            let names = git_steps::files(
                root,
                &[
                    "diff",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    self.target_revision.as_str(),
                    head.as_str(),
                    "--",
                ],
            )?;
            let paths = names
                .into_iter()
                .map(std::path::PathBuf::from)
                .collect::<Vec<_>>();
            turn.document.check_workspace_paths(&paths)?;
        }
        let (count, failed) = weekly::recheck(
            turn.store,
            turn.document,
            root,
            &head,
            checks,
            turn.options.worker,
        )?;
        if failed.is_empty() {
            self.outcome = "kept".into();
            self.final_revision = Some(head);
            self.detail["checks"] = json!(count);
        } else {
            self.outcome = "gates_failed".into();
            self.detail["gates"] = json!(safe_names(&failed, scanner));
        }
        Ok(())
    }

    fn proof(self, published_pr: Option<u64>) -> Result<Proof, IntegrationError> {
        let reason = if self.detail.get("rebuilt").is_some() {
            Some(format!(
                "{REBUILT} {} checks passed again on the final commit.",
                self.detail["checks"]
            ))
        } else {
            self.patch_id.map(|id| {
                let count = &self.detail["checks"];
                format!("The reviewed patch is unchanged (patch id {id}); {count} checks passed again on the final commit.")
            })
        };
        Ok(Proof {
            approved_revision: self.approved_revision,
            approved_base: self.approved_base,
            target_revision: self.target_revision,
            final_revision: self.final_revision.ok_or(IntegrationError::Evidence)?,
            outcome: self.outcome,
            reason,
            merged: self.merged_at.is_some(),
            published_pr,
            target_moved_since: false,
        })
    }
}

fn mark_merged(store: &Store, attempt: i64, target: &Revision, head: &Revision) -> Result<String> {
    let tx = store.connection.unchecked_transaction()?;
    let time = tx.query_row(
        "UPDATE integration_rechecks SET merged_at=CURRENT_TIMESTAMP
         WHERE attempt_id=?1 AND target_revision=?2 AND final_revision=?3 RETURNING merged_at",
        params![attempt, target.as_str(), head.as_str()],
        |row| row.get(0),
    )?;
    tx.execute(
        "UPDATE run_explanations SET merged_at=unixepoch(),merge_revision=?2
         WHERE attempt_id=?1 AND merged_at IS NULL",
        params![attempt, head.as_str()],
    )?;
    tx.commit()?;
    Ok(time)
}

impl Proof {
    pub(super) fn delivery(&self, approved: &ApprovedRun) -> ApprovedRun {
        ApprovedRun {
            revision: self.final_revision.clone(),
            ..approved.clone()
        }
    }

    pub(super) fn record_pull_request(
        &mut self,
        store: &Store,
        attempt: i64,
    ) -> Result<(), IntegrationError> {
        store.connection.execute(
            "UPDATE integration_rechecks SET merged_at=coalesce(merged_at,CURRENT_TIMESTAMP)
            WHERE attempt_id=?1 AND target_revision=?2 AND final_revision=?3",
            params![
                attempt,
                self.target_revision.as_str(),
                self.final_revision.as_str()
            ],
        )?;
        self.merged = true;
        Ok(())
    }

    pub(super) fn append(&self, body: &mut String) {
        let _ = write!(
            body,
            "\n\nApproved base `{}`. Target commit `{}`. Final commit `{}`. Outcome `{}`.",
            self.approved_base.as_str(),
            self.target_revision.as_str(),
            self.final_revision.as_str(),
            self.outcome
        );
        if let Some(reason) = &self.reason {
            body.push_str("\n\n");
            body.push_str(reason);
        }
    }

    pub(super) fn merge(
        &mut self,
        store: &Store,
        run: RunId,
        policy: &IntegrationPolicy,
        approved: &ApprovedRun,
        exact: bool,
        verify: impl FnOnce() -> Result<(), IntegrationError>,
    ) -> Result<(), IntegrationError> {
        if approved.explain && self.outcome == "kept" {
            let commits = git_steps::commits(
                &approved.worktree,
                &self.target_revision,
                &self.final_revision,
            )
            .map_err(retry)?;
            let original = git_steps::commits(
                &approved.worktree,
                &self.approved_base,
                &self.approved_revision,
            )
            .map_err(retry)?;
            store.connection.execute(
                "UPDATE run_explanations SET commits=?2 WHERE attempt_id=?1",
                params![
                    approved.attempt,
                    serde_json::to_string(&[original, commits].concat())?
                ],
            )?;
        }
        if !self.merged
            && policy
                .target_moved
                .as_ref()
                .is_some_and(|settings| settings.merge)
        {
            crate::history::delivery(
                store,
                run,
                self.final_revision.as_str(),
                "target-push",
                || {
                    git_steps::push(
                        &approved.worktree,
                        &approved.account,
                        policy,
                        &self.target_revision,
                        &self.final_revision,
                        exact,
                        verify,
                    )
                },
            )
            .map_err(retry)?;
            mark_merged(
                store,
                approved.attempt,
                &self.target_revision,
                &self.final_revision,
            )
            .map_err(retry)?;
            self.merged = true;
        }
        Ok(())
    }
}

fn safe_names(names: &[String], scanner: Scanner<'_>) -> Vec<String> {
    names
        .iter()
        .take(50)
        .map(|name| safe_name(name, scanner))
        .collect()
}

pub(crate) fn safe_name(name: &str, scanner: Scanner<'_>) -> String {
    let mut clean: String = name.chars().filter(|c| !c.is_control()).collect();
    if scanner.check("integration detail", &clean).is_err() {
        return "[redacted]".into();
    }
    clean.truncate(clean.floor_char_boundary(200));
    clean
}

const REBUILT: &str = "The patch is the same outside the rebuilt files. In the rebuilt files the same lock entries or lines changed.";

fn held_message(outcome: &str, target: &str, detail: &Value) -> String {
    let (what, key) = match outcome {
        "conflict" => ("Rebase conflict", "files"),
        "changed" => ("Reviewed patch or commit count changed", "files"),
        "gates_failed" => ("Mandatory checks failed", "gates"),
        _ => ("Target history was rewritten", "files"),
    };
    let what = detail["reason"].as_str().unwrap_or(what);
    let names = detail[key].as_array().map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(crate::commands::public_field)
            .collect::<Vec<_>>()
            .join(", ")
    });
    let list = names.map_or_else(String::new, |text| format!(" ({text})"));
    format!("{what} at target {target:.12}{list}; start a new run from the current target.")
}
