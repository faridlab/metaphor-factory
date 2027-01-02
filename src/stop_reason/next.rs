//! Actions depend on what can still be resumed or released for this run.
use super::{RunAudit, RunId, RunStatus, Store, StoreError, factory};
use crate::{commands::quote, run::TaskRef, store::CHECKPOINT_VERSION};
use rusqlite::OptionalExtension;

fn release_limit(id: i64, factory: fn(&str) -> String) -> String {
    let command = factory(&format!("run release-limit {id}"));
    format!("When the budget permits, run `{command}` in a terminal and confirm the run ID.")
}

// Publication precedes the final status update. A limit error already has a
// hold and will become gate_held once the tracker accepts the result.
pub(crate) fn failure_action(code: &str, task: &TaskRef, run: RunId) -> String {
    if code == "provider_limit" {
        release_limit(run.get(), crate::commands::tracker)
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

    pub(super) fn next_step(
        &self,
        audit: &RunAudit,
        version: u32,
        code: &str,
    ) -> Result<String, StoreError> {
        let run = &audit.run;
        let id = run.id.get();
        Ok(match run.status {
            RunStatus::TrackerHeld => self.publication_action(run.id, version)?,
            RunStatus::ChangesRequired => factory(&format!("console show {id} --findings")),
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
                if self.automatic_hold(run.id)? {
                    if self.queue_item_paused(run.id)? {
                        factory(&format!("queue resume {id}"))
                    } else {
                        automatic(factory)
                    }
                } else {
                    release_limit(id, factory)
                }
            }
            RunStatus::NeedsInput => factory(&format!("run questions {id}")),
            RunStatus::GateHeld => self.gate_action(audit, version, code)?,
            RunStatus::NotReproduced => {
                "Ask the reporter for a failing example and reproduction steps.".into()
            }
            _ => register(code, &run.task, factory),
        })
    }

    fn queue_item_paused(&self, id: RunId) -> Result<bool, StoreError> {
        Ok(self.connection.query_row(
            "SELECT hold_reason IS 'operator_paused' FROM queue_entries WHERE run_id=?1",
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
        if audit
            .questions
            .last()
            .is_some_and(|q| q.answered_at.is_none())
        {
            return Ok(factory(&format!("run questions {id}")));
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
