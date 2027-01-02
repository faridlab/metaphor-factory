//! Restore the same disposition after a tracker outage without invoking a provider.
use super::{
    Disposition, Findings, Inputs, Revision, RunId, RunStatus, Store, StoreError, Tracker,
    WorkflowError, safety,
};
use crate::dit::Claim;
use rusqlite::{OptionalExtension, params};

pub(super) fn blocking(review: &Findings) -> u32 {
    review
        .blocking_findings
        .unwrap_or_else(|| u32::try_from(review.findings.len()).unwrap_or(u32::MAX))
}

impl super::Policy {
    // Bugfix and refactor checks refer to entries in the policy's gate list.
    pub(crate) fn gate_names(&self) -> impl Iterator<Item = &str> {
        self.document.gates.iter().map(super::Gate::name).chain([
            super::migrations::NAME,
            super::hidden::NAME,
            super::browser::NAME,
            "dependency-review",
            "slot-prepare",
            "slot-remove",
            "Metaphor completion",
        ])
    }
}

impl Store {
    pub(super) fn finish_error(
        &self,
        input: &Inputs<'_>,
        claim: Option<&Claim>,
        status: RunStatus,
        error: &WorkflowError,
    ) -> Result<(), StoreError> {
        if let Some(reason) = self.workflow_reason(input, error)? {
            self.finish_with_reason(input, claim, status, error, &reason)?;
        }
        Ok(())
    }

    pub(super) fn finish_with_reason(
        &self,
        input: &Inputs<'_>,
        claim: Option<&Claim>,
        status: RunStatus,
        error: &WorkflowError,
        reason: &crate::stop_reason::Reason,
    ) -> Result<(), StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        if status == RunStatus::TrackerHeld {
            // Keep the intended status as well as the reason. Questions and
            // owner stops can already have a receipt of their own.
            let held = match error {
                WorkflowError::TrackerUpdate { run, .. } => super::error_status(run),
                _ => RunStatus::TrackerHeld,
            };
            tx.execute(
                "INSERT OR IGNORE INTO held_results(run_id,actor,status)
                 VALUES(?1,COALESCE(?2,(SELECT actor FROM run_checkpoints WHERE run_id=?1)),?3)",
                params![
                    input.run.get(),
                    claim.map(|c| c.actor.as_str()),
                    held.as_str()
                ],
            )?;
        }
        if status == RunStatus::Cancelled {
            // The owner ended this retry. Do not queue the saved result again.
            tx.execute(
                "DELETE FROM held_results WHERE run_id=?1",
                [input.run.get()],
            )?;
        }
        self.stop_with_reason(input.run, status, reason)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn held_status(&self, run: RunId) -> Result<Option<RunStatus>, StoreError> {
        let saved: Option<String> = self
            .connection
            .query_row(
                "SELECT status FROM held_results WHERE run_id=?1",
                [run.get()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(saved.map(|status| status.parse()).transpose()?)
    }

    pub(super) fn publish_held(
        &self,
        tracker: &Tracker<'_>,
        identity: String,
        run: RunId,
        review: Option<(&Revision, u32)>,
    ) -> Result<(), WorkflowError> {
        safety::check()?;
        let question = self
            .pending_question(run)?
            .map(|q| q.comment())
            .or(self.instruction_question(run)?);
        let item = self.run(run)?;
        let failure;
        let next_step;
        let disposition = if let Some((_, count)) = review {
            Disposition::reviewed(count, &item.task)
        } else if let Some(comment) = &question {
            Disposition::NeedsInput(comment)
        } else if self.not_reproduced(run).map_err(StoreError::from)? {
            Disposition::NotReproduced
        } else if self.plan_pending(run)? {
            Disposition::PlanPending
        } else if item.status == RunStatus::Cancelled {
            Disposition::OwnerStopped
        } else {
            failure = self.audit(run)?.stop;
            let stop = failure.as_ref().ok_or(WorkflowError::ReviewMismatch)?;
            next_step = crate::stop_reason::failure_action(&stop.code, &item.task, run);
            Disposition::Failed {
                code: &stop.code,
                reason: &stop.reason,
                next_step: &next_step,
            }
        };
        let tested = review.map(|(revision, _)| revision);
        if let Tracker::Shared(shared) = tracker {
            crate::history::return_issue(self, run, tested.is_none(), || {
                shared.resume_result(identity, run, tested, disposition)
            })?;
        } else {
            let actor = self
                .connection
                .query_row(
                    "SELECT actor FROM held_results WHERE run_id=?1
                 UNION ALL SELECT actor FROM run_checkpoints WHERE run_id=?1 LIMIT 1",
                    [run.get()],
                    |row| row.get(0),
                )
                .map_err(StoreError::from)?;
            let claim = Claim {
                actor,
                issue_id: identity,
            };
            crate::history::return_issue(self, run, tested.is_none(), || {
                tracker.resume_local(self, &claim, run, tested, disposition)
            })?;
        }
        Ok(())
    }
}
