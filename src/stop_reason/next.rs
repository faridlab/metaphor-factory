//! Actions depend on what can still be resumed or released for this run.
use super::{RunAudit, RunId, RunStatus, Store, StoreError, factory};
use crate::{commands::quote, run::TaskRef, store::CHECKPOINT_VERSION};
use rusqlite::OptionalExtension;

#[derive(Clone, Copy)]
pub enum NextCommand {
    ReleaseLimit(i64),
    Resume(i64),
    Questions(i64),
    Findings(i64),
}

impl NextCommand {
    #[must_use]
    pub fn args(self) -> String {
        match self {
            Self::ReleaseLimit(id) => format!("run release-limit {id}"),
            Self::Resume(id) => format!("queue resume {id}"),
            Self::Questions(id) => format!("run questions {id}"),
            Self::Findings(id) => format!("console show {id} --findings"),
        }
    }
}

fn release_limit(command: &str, factory: fn(&str) -> String) -> String {
    let command = factory(command);
    format!("When the budget permits, run `{command}` in a terminal and confirm the run ID.")
}

// Publication precedes the final status update. A limit error already has a
// hold and will become gate_held once the tracker accepts the result.
pub(crate) fn failure_action(code: &str, task: &TaskRef, run: RunId) -> String {
    if code == "provider_limit" {
        release_limit(
            &NextCommand::ReleaseLimit(run.get()).args(),
            crate::commands::tracker,
        )
    } else {
        register(code, task, crate::commands::tracker)
    }
}

fn register(code: &str, task: &TaskRef, factory: fn(&str) -> String) -> String {
    let correction = match code {
        "approval_missing" | "approval_refused" => {
            return "Approve the run again at the terminal.".into();
        }
        "fallback_profile" => "Change providers.fallback or the role feature in the policy",
        "review_independence" => {
            "Approve another independent reviewer under providers.fallback.review"
        }
        "outside_paths" => "Allow the path in write_paths or name the allowed files in the task",
        "repair_own_file" => {
            "The task can stay as written. Compare the repair with the finding or failed gate in the kept worktree. If the finding changes an expected result, state it in the task"
        }
        "repair_base_file" => {
            "If you want this edit, name the file and change in the task so the first implementation makes it and the reviewer checks it"
        }
        "workspace_protected" => {
            "Change the task to avoid the protected path or ask the operator to change the workspace rules"
        }
        "protected_change" => {
            "Revise the task to preserve protected files and repository boundaries"
        }
        "gate" => "Fix the failing check or its prerequisites",
        "gate_decision" => "Resolve the baseline failure or inconsistent check",
        "provider" | "provider_limit" => "Correct the provider configuration or limits",
        "secret" => "Remove the secret or fix the scanner setup",
        "policy" => "Correct the workflow policy",
        "tracker" => "Restore access to the tracker and verify the issue is ready",
        "review_repeat" => "Clarify the requested changes in the task",
        "input" | "plan" | "report" | "question" => "Correct the task or its required inputs",
        "repository" => "Check the repository and restore the intended base",
        "cancelled" => "If the task still needs work, check that the issue is ready",
        _ => "Check the run evidence and correct the cause",
    };
    let register = factory(&format!(
        "run register --tracker {} --issue {}",
        task.tracker(),
        task.issue()
    ));
    if code == "plan_topic" {
        return format!(
            "Inspect the change in the kept worktree. If you want it, register a new run with `{register}`. Its plan will name the topic and wait for the owner. Otherwise correct the task or write_paths first."
        );
    }
    format!("{correction}, then register a new run with `{register}`.")
}

fn automatic(factory: fn(&str) -> String) -> String {
    format!(
        "Factory checks the provider if needed and continues this run automatically. See `{}`.",
        factory("queue status")
    )
}

impl Store {
    pub(crate) fn failure_action(
        &self,
        code: &str,
        task: &TaskRef,
        run: RunId,
    ) -> Result<String, StoreError> {
        if code == "provider_limit" && self.automatic_hold(run)? {
            return Ok(automatic(crate::commands::tracker));
        }
        Ok(failure_action(code, task, run))
    }

    /// A complete command for this run, without the executable or config.
    /// Do not infer owner confirmation, tracker access or a new run request.
    ///
    /// # Errors
    /// Returns an error if the hold cannot be read.
    pub fn next_command(&self, audit: &RunAudit) -> Result<Option<NextCommand>, StoreError> {
        let command = self.next_action(audit)?;
        if matches!(
            command,
            Some(NextCommand::ReleaseLimit(_) | NextCommand::Resume(_))
        ) {
            match self.ensure_current(audit.run.id) {
                Err(StoreError::Superseded(_)) => return Ok(None),
                result => result?,
            }
            if self.active_run(audit.run.id)? {
                return Ok(None);
            }
        }
        Ok(command)
    }

    fn next_action(&self, audit: &RunAudit) -> Result<Option<NextCommand>, StoreError> {
        let run = &audit.run;
        let id = run.id.get();
        Ok(match run.status {
            RunStatus::ChangesRequired => Some(NextCommand::Findings(id)),
            RunStatus::NeedsInput => Some(NextCommand::Questions(id)),
            RunStatus::GateHeld
                if audit.limit_hold.is_some() && audit.cancel_requested_at.is_none() =>
            {
                if self.automatic_hold(run.id)? {
                    self.queue_item_paused(run.id)?
                        .then_some(NextCommand::Resume(id))
                } else {
                    Some(NextCommand::ReleaseLimit(id))
                }
            }
            RunStatus::GateHeld
                if audit
                    .technical_plan
                    .as_ref()
                    .is_none_or(|p| p.decision != "pending")
                    && audit
                        .questions
                        .last()
                        .is_some_and(|q| q.answered_at.is_none()) =>
            {
                Some(NextCommand::Questions(id))
            }
            RunStatus::Registered
                if audit.cancel_requested_at.is_none()
                    && audit.limit_hold.is_none()
                    && self.queue_item_paused(run.id)? =>
            {
                Some(NextCommand::Resume(id))
            }
            _ => None,
        })
    }

    pub(super) fn next_step(
        &self,
        audit: &RunAudit,
        version: u32,
        code: &str,
    ) -> Result<String, StoreError> {
        let run = &audit.run;
        let id = run.id.get();
        if let Some(action) = self.next_action(audit)? {
            let args = action.args();
            return Ok(match action {
                NextCommand::ReleaseLimit(_) => release_limit(&args, factory),
                _ => factory(&args),
            });
        }
        Ok(match run.status {
            RunStatus::TrackerHeld => self.publication_action(run.id, version)?,
            RunStatus::Interrupted => {
                let resume = version >= CHECKPOINT_VERSION
                    && audit.cancel_requested_at.is_none()
                    && self.connection.query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM run_checkpoints WHERE run_id=?1 AND
                            (request IS NOT NULL OR EXISTS(SELECT 1 FROM queue_entries WHERE run_id=?1))
                        )",
                        [id],
                        |row| row.get::<_,bool>(0),
                    )?;
                let action = if resume { "resume" } else { "recover" };
                let command = factory(&format!("run {action} {id} --confirmed-stopped"));
                format!("After verifying the earlier processes have stopped, run `{command}`.")
            }
            RunStatus::GateHeld
                if audit.limit_hold.is_some() && audit.cancel_requested_at.is_none() =>
            {
                automatic(factory)
            }
            RunStatus::GateHeld => self.gate_action(audit, version, code)?,
            RunStatus::NotReproduced => {
                "Ask the reporter for a failing example and reproduction steps.".into()
            }
            _ => register(code, &run.task, factory),
        })
    }

    fn queue_item_paused(&self, id: RunId) -> Result<bool, StoreError> {
        if crate::store::schema_version(&self.connection)? < 6 {
            return Ok(false);
        }
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE run_id=?1 AND hold_reason='operator_paused'
              AND (dispatched=0 OR EXISTS(SELECT 1 FROM runs WHERE id=?1 AND status='gate_held')))",
            [id.get()],
            |r| r.get(0),
        )?)
    }

    fn gate_action(
        &self,
        audit: &RunAudit,
        version: u32,
        code: &str,
    ) -> Result<String, StoreError> {
        let run = &audit.run;
        let id = run.id.get();
        if let Some(plan) = audit
            .technical_plan
            .as_ref()
            .filter(|p| p.decision == "pending")
        {
            let show = factory(&format!("console show {id}"));
            let approve = factory(&format!(
                "console approve {id} --revision {} --plan {} --operator \"$OPERATOR\"",
                quote(&plan.base),
                quote(&plan.digest)
            ));
            return Ok(format!(
                "Review the technical plan with `{show}` and, if acceptable, confirm its digest with `{approve}`."
            ));
        }
        if version >= crate::store::DEPENDENCY_VERSION && self.has_dependency_hold(run.id)? {
            let show = factory(&format!("console show {id} --findings"));
            return Ok(format!(
                "Inspect the dependency change with `{show}` and decide the finding before registering a fresh run."
            ));
        }
        Ok(register(code, &run.task, factory))
    }

    fn publication_action(&self, run: RunId, version: u32) -> Result<String, StoreError> {
        let held = self.held_result(run)?;
        let queued = if version >= 6 {
            self.connection.query_row(
                "SELECT dispatched,hold_reason IS 'dit_claim_lost',
                  CASE WHEN json_valid(request) THEN json_type(request,'$.shared') IS 'object' ELSE 0 END
                 FROM queue_entries WHERE run_id=?1",
                [run.get()],
                |row| Ok((row.get::<_,bool>(0)?,row.get::<_,bool>(1)?,row.get::<_,bool>(2)?)),
            ).optional()?
        } else {
            None
        };
        Ok(match queued {
            Some((_, true, _)) => {
                "Check the issue with the current claim owner before taking further action.".into()
            }
            Some((true, false, shared)) if held || shared => factory("queue work"),
            None if held => {
                let command = factory(&format!("run execute {}", run.get()));
                format!(
                    "Restore tracker access and repeat the original `{command}` command with all its arguments."
                )
            }
            _ => "Verify the tracker claim and publication state before retrying the task.".into(),
        })
    }
}
