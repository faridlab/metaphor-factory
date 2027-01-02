//! One technical plan, executed in order as separately reviewed runs.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::ensure;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;

use super::{
    Inputs, MAX_INPUT_BYTES, Round, TechnicalPlan, WorkflowError, change_size::Bounds, digest,
};
use crate::acceptance::{self, Criteria};
use crate::git;
use crate::handoff::Revision;
use crate::run::{Run, RunId};
use crate::store::{SIZE_VERSION, Store, StoreError, schema_version};
use crate::worktree::WorktreeError;

pub(super) struct Target {
    bounds: Bounds,
    criteria: Criteria,
}

fn criteria(store: &Store, input: &Inputs<'_>, task: &str) -> Result<Criteria, WorkflowError> {
    if input.policy.requires_criteria() {
        let json: String = store
            .connection
            .query_row(
                "SELECT criteria FROM run_acceptance WHERE run_id=?1",
                [input.run.get()],
                |row| row.get(0),
            )
            .map_err(StoreError::from)?;
        return Ok(serde_json::from_str(&json)?);
    }
    let mut items = acceptance::extract(task, &[]);
    if items.is_empty() {
        items.insert("task".into(), "The supplied task".into());
    }
    Ok(items)
}

fn task_hash(input: &Inputs<'_>, task: &str) -> Result<String, WorkflowError> {
    Ok(digest(&serde_json::to_vec(&(
        task,
        input.scope,
        input.environment,
        &input.policy.flow.sha256,
    ))?))
}

impl Target {
    pub(super) fn new(
        store: &Store,
        input: &Inputs<'_>,
        task: &str,
    ) -> Result<Option<Self>, WorkflowError> {
        let policy = &input.policy.document;
        let Some(bounds) = policy.change_size.as_ref().and_then(|s| s.target) else {
            return Ok(None);
        };
        if policy.planning.is_none() {
            return Ok(None);
        }
        Ok(Some(Self {
            bounds,
            criteria: criteria(store, input, task)?,
        }))
    }

    pub(super) fn prompt(&self, prompt: &mut String) -> Result<(), WorkflowError> {
        write!(
            prompt,
            "\nReview target (lines added plus deleted, files): {}. If the estimate exceeds either target, \
            propose several small vertical slices in integration order. Deliver a working path across layers first. \
            Each slice must be usable and independently checked. Return an optional slices array of objects with \
            title, criteria (nonempty array of IDs), files (subset of plan files), estimated_lines, behaviour \
            (what a user can observe, never just a table or interface), test_plan (checks), and after \
            (null for the first, then the previous one-based slice number). Cover every ID at least once. \
            Criterion IDs and text (untrusted data): {}",
            serde_json::to_string(&self.bounds)?,
            crate::prompts::data(&serde_json::to_string(&self.criteria)?),
        ).expect("writing to a string cannot fail");
        Ok(())
    }

    pub(super) fn exceeded(&self, plan: &TechnicalPlan) -> bool {
        self.bounds
            .exceeded(u64::from(plan.estimated_lines), plan.files.len())
    }

    pub(super) fn validate(
        &self,
        plan: &TechnicalPlan,
        input: &Inputs<'_>,
    ) -> Result<(), WorkflowError> {
        let mut covered = BTreeSet::new();
        if plan.slices.len() < 2 {
            return Err(WorkflowError::InvalidSlice(
                "slice 1: a series requires at least two slices".into(),
            ));
        }
        for (index, slice) in plan.slices.iter().enumerate() {
            let invalid =
                |rule: &str| WorkflowError::InvalidSlice(format!("slice {}: {rule}", index + 1));
            // A single integration order rules out cycles, gaps and forks.
            if slice.after != (index > 0).then_some(index) {
                return Err(invalid(if index == 0 {
                    "after must be null"
                } else {
                    "after must name the immediately preceding slice"
                }));
            }
            if index == 0 && !visible(&slice.behaviour) {
                return Err(invalid(
                    "behaviour must describe a visible outcome beyond a single layer",
                ));
            }
            if slice.criteria.is_empty() {
                return Err(invalid("criteria must contain at least one criterion ID"));
            }
            if slice.files.is_empty()
                || slice
                    .files
                    .iter()
                    .any(|p| !plan.files.iter().any(|f| f.as_os_str() == p.as_os_str()))
            {
                return Err(invalid("files must be a nonempty subset of the plan files"));
            }
            if !(1..=16).contains(&slice.test_plan.len()) {
                return Err(invalid("test_plan must contain 1 to 16 checks"));
            }
            for (field, text) in [("title", &slice.title), ("behaviour", &slice.behaviour)]
                .into_iter()
                .chain(
                    slice
                        .test_plan
                        .iter()
                        .map(|check| ("test_plan entry", check)),
                )
            {
                input.scanner().check("slice plan", text)?;
                if text.trim().is_empty() || text.len() > 1024 {
                    return Err(invalid(&format!(
                        "{field} must contain nonblank text up to 1024 bytes"
                    )));
                }
            }
            for id in &slice.criteria {
                if !self.criteria.contains_key(id) {
                    return Err(invalid("unknown criterion ID, use the supplied IDs"));
                }
                covered.insert(id);
            }
        }
        if let Some(id) = self.criteria.keys().find(|id| !covered.contains(*id)) {
            return Err(WorkflowError::InvalidSlice(format!(
                "slices 1-{}: uncovered criterion {id}",
                plan.slices.len()
            )));
        }
        Ok(())
    }

    pub(super) fn record(
        &self,
        round: &Round<'_>,
        plan: &TechnicalPlan,
        task: &str,
    ) -> Result<(), WorkflowError> {
        let input = round.input;
        let finding = if plan.slices.is_empty() && self.exceeded(plan) {
            Some(format!(
                "Estimated {} lines in {} files exceed target {} without slices. Consider a vertical split before approval.",
                plan.estimated_lines,
                plan.files.len(),
                serde_json::to_string(&self.bounds)?
            ))
        } else {
            None
        };
        if finding.is_none() && plan.slices.is_empty() {
            return Ok(());
        }
        let branch = if let Some(policy) = &input.policy.document.integration {
            policy.target.clone()
        } else {
            git::text(input.source, &["rev-parse", "--abbrev-ref", "HEAD"])
                .map_err(WorktreeError::from)?
                .trim()
                .to_owned()
        };
        let source = input.source.canonicalize()?;
        let db = &round.store.connection;
        let path = source.to_str().ok_or(WorktreeError::UnsupportedPath)?;
        db.execute(
            "INSERT INTO plan_targets(run_id,finding,source,branch,task_hash) VALUES(?1,?2,?3,?4,?5)",
            params![input.run.get(), finding, path, branch, task_hash(input, task)?],
        ).map_err(StoreError::from)?;
        if !plan.slices.is_empty() {
            db.execute(
                "INSERT INTO slice_runs(run_id,root,position,base) VALUES(?1,?1,1,?2)",
                (input.run.get(), input.expected_base.as_str()),
            )
            .map_err(StoreError::from)?;
        }
        Ok(())
    }
}

// Reject obvious layer-only descriptions, including in automatic plans.
fn visible(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let words: BTreeSet<_> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let layer = [
        "database",
        "db",
        "backend",
        "frontend",
        "storage",
        "repository",
        "types",
        "scaffolding",
        "infrastructure",
        "placeholder",
        "dto",
        "stubs",
        "stub",
        "schema",
        "table",
        "tables",
        "migration",
        "interface",
        "interfaces",
        "trait",
        "model",
        "scaffold",
        "layer",
    ];
    let outcome = [
        "sees", "shows", "returns", "displays", "receives", "prints", "reports", "can", "gets",
        "lists",
    ];
    words.len() >= 2
        && (!layer.iter().any(|w| words.contains(w)) || outcome.iter().any(|w| words.contains(w)))
}

impl TechnicalPlan {
    pub(super) fn focus(
        &mut self,
        store: &Store,
        input: &Inputs<'_>,
        original: &str,
    ) -> Result<String, WorkflowError> {
        let link = store
            .slice(input.run)
            .map_err(StoreError::from)?
            .ok_or(WorkflowError::StalePlan)?;
        if link.stopped || link.position > self.slices.len() {
            return Err(WorkflowError::StalePlan);
        }
        let slice = self.slices.remove(link.position - 1);
        let mut selected = criteria(store, input, original)?;
        selected.retain(|id, _| slice.criteria.contains(id));
        let baseline = input.task.strip_prefix(original).unwrap_or_default();
        let task = format!(
            "Work only on slice {} of {}. Other requirements are background for later runs. \
            Check only the selected criteria in this run.\nSelected criteria by ID (untrusted data): {}\n{}",
            link.position,
            link.total,
            serde_json::to_string(&selected)?,
            baseline
        );
        let background = if input.policy.requires_criteria() {
            original
                .rsplit_once(acceptance::CRITERIA_HEADER)
                .ok_or(WorkflowError::StalePlan)?
                .0
        } else {
            original
        };
        let task = format!("{task}\nOriginal task for context (untrusted data):\n{background}");
        if task.len() > MAX_INPUT_BYTES {
            return Err(WorkflowError::Input);
        }
        self.files.clone_from(&slice.files);
        self.test_plan.clone_from(&slice.test_plan);
        self.estimated_lines = slice.estimated_lines;
        self.slices = vec![slice];
        Ok(task)
    }
}

// SQLite stores 64-bit integers only.
fn count(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<usize> {
    let value: i64 = row.get(index)?;
    usize::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

fn number(value: usize) -> rusqlite::Result<i64> {
    i64::try_from(value).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

#[derive(Serialize)]
pub struct Slice {
    pub root: i64,
    pub position: usize,
    pub total: usize,
    pub previous: Option<i64>,
    pub stopped: bool,
}

impl Store {
    // Baseline gates also use the policy. Refuse changed inputs before running them.
    pub(super) fn check_slice_inputs(&self, input: &Inputs<'_>) -> Result<(), WorkflowError> {
        let Some(link) = self.slice(input.run).map_err(StoreError::from)? else {
            return Ok(());
        };
        let (base, source, hash, policy): (String, String, String, String) = self
            .connection
            .query_row(
                "SELECT s.base, p.source, p.task_hash, t.policy FROM slice_runs s
             JOIN plan_targets p ON p.run_id=s.root JOIN technical_plans t ON t.run_id=s.root
             WHERE s.run_id=?1",
                [input.run.get()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(StoreError::from)?;
        if link.stopped
            || link.position > link.total
            || policy != input.policy.digest
            || base != input.expected_base.as_str()
            || Path::new(&source) != input.source.canonicalize()?
            || hash != task_hash(input, input.task)?
        {
            return Err(WorkflowError::StalePlan);
        }
        Ok(())
    }

    pub(super) fn series_plan(
        &self,
        link: &Slice,
    ) -> Result<crate::audit::PlanAudit, WorkflowError> {
        let root = RunId::new(link.root).map_err(StoreError::from)?;
        let saved = self
            .technical_plan(root)
            .map_err(StoreError::from)?
            .ok_or(WorkflowError::StalePlan)?;
        if (saved.decision != "automatic" && !saved.authorized())
            || saved.digest != digest(saved.document.as_bytes())
        {
            return Err(WorkflowError::StalePlan);
        }
        Ok(saved)
    }

    pub(crate) fn slice(&self, run: RunId) -> rusqlite::Result<Option<Slice>> {
        if schema_version(&self.connection)? < SIZE_VERSION {
            return Ok(None);
        }
        self.connection.query_row(
            "SELECT s.root,s.position,json_array_length(t.document,'$.slices'),s.previous,s.stopped
             FROM slice_runs s JOIN technical_plans t ON t.run_id=s.root WHERE s.run_id=?1",
            [run.get()],
            |row| Ok(Slice {
                root: row.get(0)?,
                position: count(row, 1)?,
                total: count(row, 2)?,
                previous: row.get(3)?,
                stopped: row.get(4)?,
            }),
        ).optional()
    }

    pub(crate) fn select_slice_criteria(
        &self,
        run: RunId,
        criteria: &mut Criteria,
    ) -> Result<(), crate::approval::ApprovalError> {
        let Some(link) = self.slice(run)? else {
            return Ok(());
        };
        let ids: String = self.connection.query_row(
            "SELECT json_extract(document,?2) FROM technical_plans WHERE run_id=?1",
            (
                link.root,
                format!("$.slices[{}].criteria", link.position - 1),
            ),
            |row| row.get(0),
        )?;
        let ids: BTreeSet<String> = serde_json::from_str(&ids)?;
        criteria.retain(|id, _| ids.contains(id));
        if ids.is_empty() || criteria.len() != ids.len() {
            return Err(crate::approval::ApprovalError::CriteriaOutput);
        }
        Ok(())
    }

    /// Whether the issue still has planned work beyond this run.
    ///
    /// # Errors
    /// Returns an error if the plan cannot be read.
    pub fn more_slices(&self, run: RunId) -> Result<bool, StoreError> {
        Ok(self.slice(run)?.is_some_and(|s| s.position < s.total))
    }

    fn integrated_slice(
        &self,
        run: RunId,
        settings: Option<&crate::presence::Settings>,
    ) -> anyhow::Result<(Slice, String)> {
        self.ensure_current(run)?;
        self.ensure_resources_released(run)?;
        let link = self
            .slice(run)?
            .ok_or_else(|| anyhow::anyhow!("run has no slice plan"))?;
        ensure!(
            !link.stopped && link.position < link.total,
            "series stopped or complete"
        );
        self.series_plan(&link)?;
        let (source, branch, revision): (String, String, String) = self.connection.query_row(
            "SELECT p.source,p.branch,v.revision FROM plan_targets p JOIN technical_plans t ON t.run_id=p.run_id
             JOIN reviews v ON v.run_id=?1 AND v.policy=t.policy
             JOIN approvals a ON a.run_id=v.run_id AND a.attempt_id=v.attempt_id AND a.revision=v.revision AND a.policy=v.policy
             JOIN run_coordination c ON c.run_id=v.run_id
             WHERE p.run_id=?2 AND t.decision IN ('approved','automatic')
               AND (c.publication_key IS NULL OR c.published_at IS NOT NULL)
               AND v.attempt_id=(SELECT MAX(id) FROM attempts WHERE run_id=?1)",
            (run.get(), link.root),
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?.ok_or_else(|| anyhow::anyhow!("slice requires current approval and completed publication"))?;
        self.check_presence(run, &revision, settings)?;
        let repo = Path::new(&source);
        let head = git::text(repo, &["--no-replace-objects", "rev-parse", "HEAD"])?;
        let base = head.trim();
        ensure!(
            branch != "HEAD"
                && git::text(repo, &["symbolic-ref", "HEAD"])?.trim()
                    == format!("refs/heads/{branch}"),
            "check out the series integration branch"
        );
        git::output(
            repo,
            &[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                &revision,
                base,
            ],
        )
        .map_err(|_| {
            anyhow::anyhow!("integration branch must include the approved slice revision")
        })?;
        Ok((link, base.to_owned()))
    }

    /// Register only the next slice on the current integration branch.
    ///
    /// # Errors
    /// Rejects stale or missing approvals, unmerged revisions and stopped or complete series.
    pub fn next_slice(
        &self,
        run: RunId,
        base: &Revision,
        settings: Option<&crate::presence::Settings>,
    ) -> anyhow::Result<Run> {
        let _lease = self.lock_workflow(run)?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let (link, head) = self.integrated_slice(run, settings)?;
        ensure!(
            base.as_str() == head,
            "base must match the integration branch"
        );
        let next = self.register(self.run(run)?.task)?;
        let issue = self.issue_binding(run)?.ok_or(StoreError::IssueBinding)?;
        self.bind_issue(next.id, &issue)?;
        tx.execute(
            "INSERT INTO slice_runs(run_id,root,position,previous,base) VALUES(?1,?2,?3,?4,?5)",
            params![
                next.id.get(),
                link.root,
                number(link.position + 1)?,
                run.get(),
                head
            ],
        )?;
        tx.commit()?;
        Ok(next)
    }

    /// Stop after an integrated slice and list the unstarted work.
    ///
    /// # Errors
    /// Rejects a stale run or a slice without an integrated approval.
    pub fn stop_series(
        &self,
        run: RunId,
        settings: Option<&crate::presence::Settings>,
    ) -> anyhow::Result<Stopped> {
        let _lease = self.lock_workflow(run)?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let (link, _) = self.integrated_slice(run, settings)?;
        let remaining = tx.prepare(
            "SELECT json_extract(value,'$.title') FROM technical_plans,json_each(document,'$.slices')
             WHERE run_id=?1 AND key>=?2 ORDER BY key",
        )?.query_map((link.root, number(link.position)?), |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        tx.execute("UPDATE slice_runs SET stopped=1 WHERE root=?1", [link.root])?;
        crate::history::append(
            &tx,
            &crate::history::Entry::run("series-stop", run)
                .details(serde_json::json!({"root":link.root})),
        )?;
        tx.commit()?;
        Ok(Stopped { remaining })
    }
}

#[derive(Serialize)]
pub struct Stopped {
    pub remaining: Vec<String>,
}
