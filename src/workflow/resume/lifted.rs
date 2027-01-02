//! A released hold needs a new claim, but can keep a committed round.
use super::{
    Inputs, Revision, Saved, Store, StoreError, WorkerConfig, WorkflowError, check_bindings,
    check_source, restore_progress,
};
use crate::{history::Entry, run::RunId};
use rusqlite::OptionalExtension;
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LimitStep {
    Review,
    Repair,
    Implementation,
    AfterProof,
}

#[derive(PartialEq, Eq)]
pub enum LimitPlan {
    Continue {
        revision: Revision,
        round: u8,
        step: LimitStep,
        archive: bool,
    },
    StartAgain(String),
    Refused(String),
}

enum Decision {
    Continue(Box<Saved>, bool),
    StartAgain(String),
    Refused(String),
}

impl Decision {
    fn preview(self, base: &Revision) -> LimitPlan {
        match self {
            Self::Continue(saved, archive) => {
                let progress = &saved.0;
                let step = if progress.implementation.is_some() {
                    LimitStep::Review
                } else if progress.repair.is_some() {
                    LimitStep::Repair
                } else if progress.bugfix.is_some()
                    || (progress.refactor.is_some() && &progress.parent != base)
                {
                    LimitStep::AfterProof
                } else {
                    LimitStep::Implementation
                };
                LimitPlan::Continue {
                    revision: progress.revision().clone(),
                    round: progress.number.unwrap_or(1),
                    step,
                    archive,
                }
            }
            Self::StartAgain(reason) => LimitPlan::StartAgain(reason),
            Self::Refused(reason) => LimitPlan::Refused(reason),
        }
    }
}

// Only Factory's own binding and checkpoint diagnostics are suitable for history.
fn reason(error: WorkflowError) -> Result<String, WorkflowError> {
    match error {
        WorkflowError::Store(_) => Err(error),
        WorkflowError::Resume(message) => Ok(message),
        WorkflowError::Worktree(_) => Ok("worktree is missing or unreadable".into()),
        WorkflowError::InvalidQuestion => Ok("question checkpoint changed".into()),
        _ => Ok("saved work is unreadable".into()),
    }
}

fn decide(
    store: &Store,
    input: &Inputs<'_>,
    worker: Option<&WorkerConfig>,
) -> Result<Decision, WorkflowError> {
    let id = input.run;
    let checkpoints = crate::store::schema_version(&store.connection).map_err(StoreError::from)?
        >= crate::store::CHECKPOINT_VERSION;
    if checkpoints && let Err(error) = store.check_workflow(id, input.policy) {
        return Ok(Decision::Refused(reason(error)?));
    }
    if let Err(error) = check_source(store, input) {
        return Ok(Decision::Refused(match error {
            WorkflowError::Worktree(_) => "source revision is unreadable".into(),
            other => reason(other)?,
        }));
    }
    if input.policy.is_report() {
        return Ok(Decision::StartAgain("reports have no saved rounds".into()));
    }
    let fresh = || Decision::StartAgain("no round was committed yet".into());
    if !checkpoints {
        return Ok(fresh());
    }
    let checkpoint = store
        .connection
        .query_row(
            "SELECT inputs,progress,EXISTS(SELECT 1 FROM reviews WHERE run_id=?1)
         FROM run_checkpoints WHERE run_id=?1",
            [id.get()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()
        .map_err(StoreError::from)?;
    let Some((inputs, progress, reviewed)) = checkpoint else {
        return Ok(fresh());
    };
    if reviewed {
        return Ok(Decision::StartAgain(
            "a complete review is already stored".into(),
        ));
    }
    let Some(progress) = progress else {
        return Ok(fresh());
    };
    let Ok(mut saved) = serde_json::from_str::<Box<Saved>>(&progress) else {
        return Ok(Decision::StartAgain("saved progress is unreadable".into()));
    };
    let step = &mut saved.0;
    let held = step.held_tree.is_some();
    if let Err(error) = check_bindings(store, input, &inputs, false, worker) {
        // Failing to read today's inputs does not establish that they changed.
        let message = match error {
            WorkflowError::Resume(message) => message,
            WorkflowError::Json(e) if e.is_syntax() || e.is_eof() => {
                "saved inputs are unreadable".into()
            }
            other => return Err(other),
        };
        return Ok(if held {
            Decision::Refused(message)
        } else {
            Decision::StartAgain(message)
        });
    }
    // A scope correction or handover can spend a debit before the first commit.
    if !held
        && !step.scope_repair
        && step.implementation.is_none()
        && step.repair.is_none()
        && step.bugfix.is_none()
        && step.refactor.is_none()
    {
        return Ok(fresh());
    }
    match restore_progress(store, input, step, false, true) {
        Ok(archive) => Ok(Decision::Continue(saved, archive)),
        Err(error) if held => Ok(Decision::Refused(reason(error)?)),
        Err(error) => Ok(Decision::StartAgain(reason(error)?)),
    }
}

impl Inputs<'_> {
    /// Compare with the providers selected for this start, including any fallback.
    #[must_use]
    pub fn limit_target(&self) -> crate::estimate::Target {
        crate::workflow::definition::estimate_target(self.policy, self.source)
    }

    /// Preview a release without opening a worker or taking a claim.
    ///
    /// # Errors
    /// Returns database errors instead of treating them as lost work.
    pub fn limit_plan(
        &self,
        store: &Store,
        worker: Option<&WorkerConfig>,
    ) -> Result<LimitPlan, WorkflowError> {
        decide(store, self, worker).map(|decision| decision.preview(self.expected_base))
    }
}

// A later owner answer must still verify the held edits in place. Only a
// subsequent release permits restoring them from the saved Git tree instead.
fn released(store: &Store, id: RunId) -> Result<bool, StoreError> {
    Ok(store.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM limit_holds WHERE run_id=?1 AND released=1)
         AND NOT EXISTS(SELECT 1 FROM history_entries WHERE action='owner-answer'
           AND target GLOB 'run:'||?1||'@*' AND decision='recorded'
           AND seq>coalesce((SELECT max(seq) FROM history_entries WHERE action='limit-release'
              AND target='run:'||?1 AND decision='recorded'),0))",
        [id.get()],
        |r| r.get(0),
    )?)
}

pub(in crate::workflow) fn dispatch(
    store: &Store,
    input: &Inputs<'_>,
) -> Result<(Option<Saved>, bool, Option<Entry>), WorkflowError> {
    let id = input.run;
    if !released(store, id)? {
        let saved = super::after_answer(store, input)?;
        let archive = saved.is_some();
        return Ok((saved, archive, None));
    }
    match decide(store, input, None)? {
        Decision::Continue(saved, archive) => {
            let entry = Entry::factory_run("limit-continue", id)
                .revision(saved.0.revision().as_str())
                .details(json!({"revision":saved.0.revision()}));
            Ok((Some(*saved), archive, Some(entry)))
        }
        Decision::StartAgain(message) => {
            crate::commands::diagnostic(format!(
                "Starting again from the approved base. Reason: {message}."
            ));
            let entry = Entry::factory_run("limit-restart", id).details(json!({"reason":message}));
            Ok((None, true, Some(entry)))
        }
        Decision::Refused(message) => Err(WorkflowError::Resume(message)),
    }
}

// Only replace a missing registration at the exact path owned by this run.
pub(in crate::workflow) fn recorded_tree(
    store: &Store,
    input: &Inputs<'_>,
) -> Result<bool, WorkflowError> {
    let path = input
        .state_dir
        .canonicalize()?
        .join(format!("worktrees/run-{}", input.run.get()));
    let admin = crate::worktree::common_directory(input.source)?.join("worktrees");
    let previous: Option<String> = store
        .connection
        .query_row(
            "SELECT git_dir FROM run_retention WHERE run_id=?1 AND worktree=?2",
            (input.run.get(), path.to_str()),
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(StoreError::from)?
        .flatten();
    let Some(dir) = previous.as_deref().map(std::path::Path::new) else {
        return Ok(false);
    };
    Ok(dir.parent() == Some(admin.as_path())
        && std::fs::read_to_string(dir.join("gitdir"))
            .is_ok_and(|link| std::path::Path::new(link.trim_end()) == path.join(".git")))
}
