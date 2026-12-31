//! Complete the Metaphor check after DIT enters review.

use std::num::NonZeroU32;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rusqlite::{OptionalExtension, params};

use crate::dit::Tracker;
use crate::gate_environment::GateEnvironment;
use crate::gates::{GateError, GateRecord, verify_revision};
use crate::handoff::{GateOutcome, Revision};
use crate::run::RunId;
use crate::store::{Store, StoreError};
use crate::supervisor;
use crate::workflow::WorkflowError;

pub(crate) fn check(
    tracker: &Tracker<'_>,
    issue: NonZeroU32,
    workspace: &Path,
    checkout: &Path,
    revision: (&Revision, &Revision),
    environment: (&str, &GateEnvironment),
    limits: (Duration, &AtomicBool),
) -> Result<GateRecord, WorkflowError> {
    let (base, tested) = revision;
    verify_revision(checkout, tested)?;
    let (tracker_name, tracker_path) = tracker.workspace_location()?;
    let mut command = Command::new("metaphor");
    command
        .arg("done")
        .arg(format!("#{issue}"))
        .args(["--base", base.as_str()])
        .arg("--repo")
        .arg(checkout)
        .arg("--dit")
        .arg(tracker_path)
        .args(["--dit-workspace", &tracker_name])
        .current_dir(workspace)
        .env_remove("DIT_WORKSPACE")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR");
    let environment_variables = environment.1.apply(&mut command);
    let code = match supervisor::capture(command, limits.0, limits.1) {
        Ok(capture) => capture.status.code(),
        Err(error @ supervisor::ExecutionError::Cancelled) => {
            return Err(GateError::from(error).into());
        }
        Err(_) => None,
    };
    verify_revision(checkout, tested)?;
    let outcome = match code {
        Some(0) => GateOutcome::Passed,
        Some(1) => GateOutcome::Failed,
        _ => GateOutcome::Unavailable,
    };
    Ok(GateRecord::completion(
        tested.clone(),
        environment.0,
        outcome,
        code,
        environment_variables,
    ))
}

impl Store {
    pub(crate) fn require_completion(&self, run: RunId) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE run_coordination SET completion_required = 1 WHERE run_id = ?1",
            [run.get()],
        )?;
        Ok(())
    }

    pub(crate) fn record_completion(
        &self,
        run: RunId,
        revision: &Revision,
    ) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE run_coordination SET completion_revision = ?2 WHERE run_id = ?1",
            params![run.get(), revision.as_str()],
        )?;
        Ok(())
    }

    pub(crate) fn completion_satisfied(
        &self,
        run: RunId,
        revision: &str,
    ) -> Result<bool, StoreError> {
        Ok(self
            .connection
            .query_row(
                "SELECT completion_required = 0 OR COALESCE(completion_revision = ?2, 0)
             FROM run_coordination WHERE run_id = ?1",
                params![run.get(), revision],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(true))
    }
}
