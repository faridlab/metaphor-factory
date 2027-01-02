//! Coordinate reviewed runs. Only the ordinary integration path may deliver them.
mod approval;
mod checks;
mod definition;
mod integration;
mod report;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    extensions, git,
    handoff::{Handoff, Revision},
    history, presence,
    prompts::digest,
    queue::TARGET_COLUMNS,
    run::RunId,
    store::{CHANGE_SET_VERSION, LocalLease, Store, schema_version},
    workflow::{ResourceLimits, definition::Import},
    worktree,
};

pub use definition::{Definition, Graph};
use definition::{Plan, Repository};
pub(crate) use integration::expected_tip;
pub use integration::{Delivery, Outcome};

pub struct ChangeSets<'a> {
    pub store: &'a Store,
    pub workflows: &'a [Import],
    pub settings: Option<&'a presence::Settings>,
    pub limits: &'a ResourceLimits,
}

struct State {
    plan: Plan,
    closed: bool,
    members: Vec<Member>,
    problem: Option<String>,
}

struct Member {
    run: Option<RunId>,
    issue: Option<String>,
    review: Option<Facts>,
    approved: bool,
    proof: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Facts {
    project: String,
    run: i64,
    attempt: i64,
    base: Revision,
    revision: Revision,
    policy: String,
}

impl Store {
    pub(crate) fn open_change_set(&self, run: RunId) -> rusqlite::Result<Option<String>> {
        if schema_version(&self.connection)? < CHANGE_SET_VERSION {
            return Ok(None);
        }
        self.connection
            .query_row(
                "SELECT name FROM change_set_parts JOIN change_sets USING(name)
            WHERE run_id=?1 AND closed_at IS NULL",
                [run.get()],
                |row| row.get(0),
            )
            .optional()
    }
}

impl ChangeSets<'_> {
    fn available(&self) -> Result<()> {
        ensure!(
            schema_version(&self.store.connection)? >= CHANGE_SET_VERSION,
            "upgrade the database with a writing command before reading change sets"
        );
        Ok(())
    }

    fn lock(&self, name: &str) -> Result<LocalLease> {
        let lease = LocalLease::open(
            &self
                .store
                .path
                .with_extension(format!("set-{}.lock", digest(name.as_bytes()))),
        )
        .context("another change set operation is running")?;
        let closed: bool = self
            .store
            .connection
            .query_row(
                "SELECT closed_at IS NOT NULL FROM change_sets WHERE name=?1",
                [name],
                |r| r.get(0),
            )
            .optional()?
            .with_context(|| format!("unknown change set {name}"))?;
        ensure!(!closed, "change set {name} is closed");
        Ok(lease)
    }

    /// # Errors
    /// Requires a database with change set support.
    pub fn list(&self) -> Result<Value> {
        self.available()?;
        let mut query = self.store.connection.prepare(
            "SELECT name,json_extract(plan,'$.issue'),closed_at IS NOT NULL,count(run_id),count(*)
            FROM change_sets JOIN change_set_parts USING(name) GROUP BY name ORDER BY name",
        )?;
        let rows = query
            .query_map([], |row| {
                Ok(json!({
                    "name":row.get::<_,String>(0)?,
                    "issue":row.get::<_,String>(1)?,
                    "closed":row.get::<_,bool>(2)?,
                    "attached":row.get::<_,u32>(3)?,
                    "parts":row.get::<_,u32>(4)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Value::Array(rows))
    }

    /// # Errors
    /// A closed set cannot be reopened.
    pub fn close(&self, name: &str, operator: &str) -> Result<Value> {
        let _lock = self.lock(name)?;
        let operator = self.store.approval_operator(operator)?;
        self.store.connection.execute(
            "UPDATE change_sets SET closed_at=unixepoch(),closed_by=?2 WHERE name=?1",
            (name, operator),
        )?;
        self.report(name, true)
    }

    fn target(&self, run: RunId, workspace: &str, project: &str) -> Result<()> {
        self.store.ensure_current(run)?;
        let matches: bool = self.store.connection.query_row(
            &format!(
                "WITH targets(workspace,project) AS (
            SELECT {TARGET_COLUMNS} FROM runs r LEFT JOIN queue_entries q ON q.run_id=r.id
            LEFT JOIN run_controls x ON x.run_id=r.id WHERE r.id=?1)
            SELECT EXISTS(SELECT 1 FROM targets WHERE workspace=?2 AND project=?3)"
            ),
            params![run.get(), workspace, project],
            |row| row.get(0),
        )?;
        ensure!(
            matches,
            "run {} does not target {workspace}/{project}",
            run.get()
        );
        Ok(())
    }

    /// # Errors
    /// Requires an available current run for this exact project.
    pub fn attach(&self, name: &str, project: &str, run: RunId) -> Result<()> {
        let _lock = self.lock(name)?;
        let _workflow = self.store.lock_workflow(run)?;
        let state = self.load(name)?;
        let (part, member) = state
            .pairs()
            .find(|(p, _)| p.project == project)
            .with_context(|| format!("{project} is not in {name}"))?;
        self.target(run, &state.plan.workspace, project)?;
        if member.run.map(RunId::get) == Some(run.get()) {
            return Ok(());
        }
        if let Some(other) = self.store.open_change_set(run)? {
            bail!("run {} belongs to {other}", run.get());
        }
        let db = &self.store.connection;
        let merged: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM change_set_steps
             WHERE name=?1 AND project=?2 AND state='merged')",
            (name, project),
            |r| r.get(0),
        )?;
        ensure!(!merged, "cannot replace merged part {project}");
        if let Some(facts) = &member.review
            && tree(&part.root, &facts.base)? != tree(&part.root, &facts.revision)?
        {
            ensure!(
                !integration::observe(self.store, part, facts)?.merged,
                "cannot replace merged part {project}"
            );
        }
        let tx = history::immediate(db)?;
        self.target(run, &state.plan.workspace, project)?;
        ensure!(
            self.store.open_change_set(run)?.is_none(),
            "run already attached"
        );
        tx.execute(
            "UPDATE change_set_parts SET run_id=?3 WHERE name=?1 AND project=?2",
            params![name, project, run.get()],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn load(&self, name: &str) -> Result<State> {
        self.available()?;
        let db = &self.store.connection;
        let (text, closed): (String, bool) = db
            .query_row(
                "SELECT plan,closed_at IS NOT NULL FROM change_sets WHERE name=?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .with_context(|| format!("unknown change set {name}"))?;
        let plan: Plan = serde_json::from_str(&text)?;
        let mut problem = (!extensions::operator_file(&plan.file)
            || !definition::read(&plan.file).is_ok_and(|bytes| digest(&bytes) == plan.definition))
        .then(|| "definition changed or unavailable".to_owned());
        let mut members = Vec::new();
        for part in &plan.parts {
            let member = self.member(name, part)?;
            if let Err(error) = self.validate(&plan, part, &member) {
                problem.get_or_insert_with(|| format!("{}: {error:#}", part.project));
            }
            members.push(member);
        }
        Ok(State {
            plan,
            closed,
            members,
            problem,
        })
    }

    fn member(&self, name: &str, part: &Repository) -> Result<Member> {
        let db = &self.store.connection;
        let run = db
            .query_row(
                "SELECT run_id FROM change_set_parts WHERE name=?1 AND project=?2",
                (name, &part.project),
                |r| r.get::<_, Option<i64>>(0),
            )?
            .map(RunId::new)
            .transpose()?;
        let mut member = Member {
            run,
            issue: None,
            review: None,
            approved: false,
            proof: "missing approval".into(),
        };
        let Some(id) = run else { return Ok(member) };
        let task = self.store.run(id)?.task;
        member.issue = Some(format!("{}#{}", task.tracker(), task.issue()));
        // The approval row advances the effective status. The stored run can
        // still say awaiting_approval after a successful approval.
        let row=db.query_row(
            r#"SELECT v.attempt_id,json_extract(c.inputs,'$."base revision"'),v.revision,v.policy,
            a.run_id IS NOT NULL,coalesce(p.method,'unsigned')
            FROM reviews v JOIN runs r ON r.id=v.run_id JOIN run_checkpoints c ON c.run_id=v.run_id
            LEFT JOIN approvals a ON a.run_id=v.run_id AND a.attempt_id=v.attempt_id
            AND a.revision=v.revision AND a.policy=v.policy
            LEFT JOIN approval_proofs p ON p.run_id=v.run_id AND p.attempt_id=v.attempt_id
            WHERE v.run_id=?1 AND (r.status IN ('awaiting_approval','approved') OR (r.status='changes_required' AND a.run_id IS NOT NULL))
            AND v.attempt_id=(SELECT max(id) FROM attempts WHERE run_id=?1)"#,
            [id.get()],|r|{
                Ok((
                    r.get::<_,i64>(0)?,
                    r.get::<_,String>(1)?,
                    r.get::<_,String>(2)?,
                    r.get::<_,String>(3)?,
                    r.get::<_,bool>(4)?,
                    r.get::<_,String>(5)?
                ))
            }).optional()?;
        if let Some((attempt, base, revision, policy, approved, method)) = row {
            if approved {
                match self.store.check_presence(id, &revision, self.settings) {
                    Ok(()) => {
                        member.approved = true;
                        member.proof = method;
                    }
                    Err(error) => member.proof = format!("{error:#}"),
                }
            }
            member.review = Some(Facts {
                project: part.project.clone(),
                run: id.get(),
                attempt,
                base: base.try_into()?,
                revision: revision.try_into()?,
                policy,
            });
        }
        Ok(member)
    }

    fn validate(&self, plan: &Plan, part: &Repository, member: &Member) -> Result<()> {
        let id = member.run.context("attach a run")?;
        self.target(id, &plan.workspace, &part.project)?;
        let facts = member
            .review
            .as_ref()
            .context("a current review is required")?;
        let mut document = definition::policy(&part.policy, self.workflows)
            .context("policy changed or unavailable")?;
        document.restore_workspace(self.store, id)?;
        self.store.check_stored_workflow(id, &document)?;
        let (integration, hash) = document.integration().context("missing integration")?;
        ensure!(
            hash == facts.policy
                && serde_json::to_value(integration)? == serde_json::to_value(&part.integration)?,
            "policy changed since review or integration settings changed since definition"
        );
        let checkout: String = self.store.connection.query_row(
            "SELECT worktree FROM reviews WHERE run_id=?1",
            [id.get()],
            |r| r.get(0),
        )?;
        ensure!(
            worktree::common_directory(&part.root)?
                == worktree::common_directory(std::path::Path::new(&checkout))?,
            "review belongs to another repository"
        );
        let handoff = Handoff::decode(&std::fs::read(
            self.store
                .state_dir()?
                .join(format!("artifacts/run-{}/handoff.json", id.get())),
        )?)?;
        let details = handoff.details();
        ensure!(
            details.run_id == id.get()
                && details.base == facts.base
                && details.tested == facts.revision,
            "handoff does not match the review"
        );
        ensure!(
            tree(&part.root, &facts.base)? != tree(&part.root, &facts.revision)?,
            "empty change"
        );
        Ok(())
    }
}

fn tree(root: &std::path::Path, revision: &Revision) -> Result<String> {
    Ok(git::text(
        root,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{tree}}", revision.as_str()),
        ],
    )?
    .trim()
    .to_owned())
}

impl State {
    fn pairs(&self) -> impl Iterator<Item = (&Repository, &Member)> {
        self.plan.parts.iter().zip(&self.members)
    }
    fn reviews(&self) -> Result<Vec<Facts>> {
        if let Some(problem) = &self.problem {
            bail!("{problem}");
        }
        self.members
            .iter()
            .map(|m| m.review.clone().context("missing review"))
            .collect()
    }
}
