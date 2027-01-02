//! Only runner-authored summaries may leave a failed execution. In particular,
//! never format a nested error, a provider reply or a gate diagnostic here.
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::fmt;
use std::path::PathBuf;

pub(crate) mod gate;
mod next;
pub use next::NextCommand;
mod provider;
#[cfg(test)]
pub(crate) use next::failure_action;
#[cfg(test)]
mod tests;

use crate::{
    approval::ApprovalError,
    audit::RunAudit,
    commands::factory,
    gate_diagnostics::Redactor,
    gates::GateError,
    run::{RunId, RunStatus},
    secret_scan::{ScanError, Scanner},
    store::{STOP_VERSION, Store, StoreError},
    supervisor::ExecutionError,
    workflow::{Inputs, Policy, WorkflowError},
    worktree::WorktreeError,
};

#[derive(Serialize)]
pub struct Stop {
    pub code: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    pub next_step: String,
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.reason)?;
        if let Some(path) = &self.worktree {
            write!(f, " Worktree {}.", path.display())?;
        }
        write!(f, " Next step  {}", self.next_step)
    }
}

pub(crate) struct Reason {
    pub(crate) code: &'static str,
    pub(crate) sentence: String,
}

type Summary = (&'static str, &'static str);
const CANCELLED: Summary = ("cancelled", "The run was cancelled.");
const INTERRUPTED: Summary = (
    "interrupted",
    "Factory could not confirm that all processes stopped.",
);
const PROVIDER: Summary = (
    "provider",
    "The provider could not complete the requested operation.",
);
const WORKSPACE_LIMIT: Summary = (
    "input",
    "The combined prompt including workspace rules exceeds 256 KiB.",
);
const GATE: Summary = ("gate", "A mandatory quality gate did not pass.");
const TRACKER: Summary = ("tracker", "Factory could not complete the tracker update.");

const MAX_SENTENCE: usize = 300;
const WITHHELD: &str = "Factory stopped the run and withheld the details.";

impl Reason {
    fn fixed(code: &'static str, text: &str) -> Self {
        Self {
            code,
            sentence: text.into(),
        }
    }

    fn checked(mut self, scanner: Scanner<'_>) -> Self {
        let text = &self.sentence;
        let redactor = Redactor::for_process();
        // The log redactor treats the word "secret" as a field name. For
        // scan summaries we check the file separately in secret() instead.
        let sensitive = if self.code == "secret" {
            redactor.contains_value(text)
        } else {
            redactor.text(text) != *text
        };
        if text.len() > MAX_SENTENCE
            || text
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            || scanner.check("run stop", text).is_err()
            || Scanner::default().check("run stop", text).is_err()
            || sensitive
        {
            self.sentence = WITHHELD.into();
        }
        self
    }

    fn worktree(error: &WorktreeError) -> Self {
        match error {
            WorktreeError::OutOfScope(path) => Self::fixed(
                "outside_paths",
                &format!(
                    "A change outside the approved paths was found in {}.",
                    path.display()
                ),
            ),
            WorktreeError::GitLink(path)
            | WorktreeError::UnsafeLink(path)
            | WorktreeError::IgnoredTarget(path)
            | WorktreeError::NestedRepository(path) => Self::fixed(
                "protected_change",
                &format!(
                    "The worktree contains an unsafe link or nested repository at {}.",
                    path.display()
                ),
            ),
            WorktreeError::UnexpectedHead => Self::fixed(
                "repository",
                "The worktree left the expected detached revision.",
            ),
            WorktreeError::NoChanges => {
                Self::fixed("repository", "The implementer made no changes.")
            }
            _ => Self::fixed(
                "repository",
                "Factory could not verify the repository or worktree.",
            ),
        }
    }

    fn review(message: &str) -> Summary {
        if message.ends_with(" including workspace rules") {
            (
                "review",
                "The review prompt including workspace rules exceeds 256 KiB.",
            )
        } else if message.starts_with(crate::workflow::fallback::NO_REVIEWER) {
            (
                "review_independence",
                "No approved reviewer is independent of all implementers.",
            )
        } else if message.starts_with("repair left the diff") {
            (
                "review_repeat",
                "The review repair repeated an earlier change.",
            )
        } else {
            (
                "review",
                "Factory could not complete or validate the review.",
            )
        }
    }

    fn confirmation(error: &anyhow::Error) -> Self {
        if let Some(crate::history::Refused::Policy(problem)) = error.downcast_ref() {
            Self::fixed("policy", problem)
        } else if error.is::<crate::presence::Refused>() {
            Self::fixed(
                "approval_refused",
                "The owner declined the approval confirmation.",
            )
        } else {
            Self::fixed(
                "approval_missing",
                "The required approval confirmation is missing or no longer valid.",
            )
        }
    }

    fn secret(error: &ScanError) -> Self {
        match error {
            ScanError::Found { file, .. } if Redactor::for_process().text(file) != *file => {
                Self::fixed("secret", WITHHELD)
            }
            ScanError::Found {
                file, line, rule, ..
            } => Self::fixed(
                "secret",
                &format!("The secret scan found a possible secret in {file}:{line} (rule {rule})."),
            ),
            ScanError::Key => Self::fixed(
                "secret",
                "Factory could not securely fingerprint a possible secret.",
            ),
        }
    }

    fn error(error: &WorkflowError, scanner: Scanner<'_>, policy: Option<&Policy>) -> Option<Self> {
        Self::classify(error, policy).map(|reason| reason.checked(scanner))
    }

    fn classify(error: &WorkflowError, policy: Option<&Policy>) -> Option<Self> {
        use WorkflowError as E;
        let (code, text) = match error {
            E::ProviderSwitched => return None,
            E::TrackerUpdate { run, .. } => return Self::classify(run, policy),
            E::Worktree(cause) => return Some(Self::worktree(cause)),
            E::Approval(ApprovalError::Presence(error))
            | E::Dit(crate::dit::DitError::Presence(error)) => {
                return Some(Self::confirmation(error));
            }
            E::FallbackProfile(feature) => {
                return Some(Self::fixed(
                    "fallback_profile",
                    &format!("A substitute provider cannot preserve {feature}."),
                ));
            }
            E::Base => ("repository", "The source revision changed."),
            E::Secret(cause)
            | E::Gate(GateError::Secret(cause))
            | E::Approval(ApprovalError::Secret(cause)) => {
                return Some(Self::secret(cause));
            }
            E::Approval(ApprovalError::Unproven) => {
                ("gate", "The fault was not proven by the regression test.")
            }
            E::Cancelled | E::Gate(GateError::Execution(ExecutionError::Cancelled)) => CANCELLED,
            E::ProviderCompatibility(cause) | E::Store(StoreError::Execution(cause)) => {
                provider::execution(cause)
            }
            E::Gate(GateError::Execution(ExecutionError::TimedOut)) => {
                ("gate", "The gate exceeded its time limit.")
            }
            E::Gate(GateError::Execution(ExecutionError::Cleanup { .. }))
            | E::Store(StoreError::Resources(..))
            | E::WorkerCleanup { .. } => INTERRUPTED,
            E::GateHeld(message) => return Some(gate::summary(message, policy)),
            E::Gate(_) => GATE,
            E::Store(StoreError::Limit(_) | StoreError::Paused { .. }) => {
                ("provider_limit", "A provider limit paused the run.")
            }
            E::Exhausted(error) => provider::exhausted(error),
            E::Dit(_) | E::Store(StoreError::Claim(_)) => TRACKER,
            E::ReviewHeld(message) => Self::review(message),
            E::NeedsInput { .. } => ("question", "The run needs an owner decision."),
            E::InvalidQuestion => (
                "question",
                "The implementation question or assumptions were invalid.",
            ),
            E::PlanTopic(sentence) => return Some(Self::fixed("plan_topic", sentence)),
            E::PlanPending => ("plan", "The technical plan needs an owner decision."),
            E::InvalidPlan | E::InvalidSlice(_) | E::StalePlan => {
                ("plan", "Factory could not validate the technical plan.")
            }
            E::NotReproduced(_) => ("not_reproduced", "Factory could not reproduce the fault."),
            E::Context(crate::context::ContextError::WorkspaceLimit) => WORKSPACE_LIMIT,
            E::MissingCriteria | E::CriterionLink | E::Context(_) | E::Input => (
                "input",
                "Factory could not validate the task, context or acceptance criteria.",
            ),
            E::Claims | E::InvalidReport | E::Handoff(_) | E::Json(_) | E::Explanation => (
                "report",
                "Factory could not validate the report or handoff.",
            ),
            E::Store(_)
            | E::Approval(_)
            | E::Io(_)
            | E::AlreadyStarted
            | E::ReviewMismatch
            | E::Resume(_)
            | E::WorkerRecord(_)
            | E::SlotFolder(..) => ("state", "Factory could not verify or save the run state."),
            E::Definition(..)
            | E::WorkflowFile
            | E::Catalogue(_)
            | E::Agent(_)
            | E::SecretExceptions
            | E::Policy
            | E::DependencyPolicy
            | E::MigrationPolicy
            | E::BrowserPolicy
            | E::HiddenPolicy
            | E::VisibleScenario
            | E::Resources(_)
            | E::RepairLimit
            | E::ReviewLimit
            | E::ProviderPolicy
            | E::Routing(_)
            | E::ProviderIsolation
            | E::UnknownProvider(_)
            | E::ProviderRole(..)
            | E::RoleProfile(_)
            | E::ReviewIndependence
            | E::CompatibilityTimeout
            | E::Integration(_)
            | E::NoPreviousProviders
            | E::CommitSubject
            | E::DuplicateGate(_) => ("policy", "Factory could not apply the workflow policy."),
        };
        Some(Self::fixed(code, text))
    }

    fn save(&self, store: &Store, id: RunId) -> rusqlite::Result<()> {
        store.connection.execute(
            "INSERT OR REPLACE INTO run_stops(run_id,code,reason) VALUES(?1,?2,?3)",
            (id.get(), self.code, &self.sentence),
        )?;
        Ok(())
    }
}

pub(crate) fn plan_topic(
    topics: &str,
    files: &std::collections::BTreeSet<&PathBuf>,
    scanner: Scanner<'_>,
) -> String {
    let first = files.first().expect("a topic has file evidence");
    let more = if files.len() > 1 {
        format!(" and {} more", files.len() - 1)
    } else {
        String::new()
    };
    let sentence = format!(
        "The change touches {topics} ({}{more}). The plan did not name this.",
        first.display()
    );
    if Reason::fixed("plan_topic", &sentence)
        .checked(scanner)
        .sentence
        == WITHHELD
    {
        return format!("The change touches {topics}. The plan did not name this.");
    }
    sentence
}

pub(crate) fn findings(count: u32) -> String {
    let noun = if count == 1 { "finding" } else { "findings" };
    format!("The review has {count} unresolved blocking {noun}.")
}

impl Store {
    pub(crate) fn workflow_reason(
        &self,
        input: &Inputs<'_>,
        error: &WorkflowError,
    ) -> Result<Option<Reason>, StoreError> {
        let Some(mut reason) = Reason::classify(error, Some(input.policy)) else {
            return Ok(None);
        };
        if matches!(reason.code, "provider" | "provider_limit") && input.switched(self)? {
            reason
                .sentence
                .push_str(" A substitute provider was in use.");
        }
        Ok(Some(reason.checked(input.scanner())))
    }

    pub(crate) fn stop_workflow(
        &self,
        input: &Inputs<'_>,
        status: RunStatus,
        error: &WorkflowError,
    ) -> Result<(), StoreError> {
        if let Some(reason) = self.workflow_reason(input, error)? {
            self.stop_with_reason(input.run, status, &reason)?;
        }
        Ok(())
    }

    pub(crate) fn stop_with_error(
        &self,
        id: RunId,
        status: RunStatus,
        error: &WorkflowError,
        scanner: Scanner<'_>,
    ) -> Result<(), StoreError> {
        if let Some(reason) = Reason::error(error, scanner, None) {
            self.stop_with_reason(id, status, &reason)?;
        }
        Ok(())
    }

    pub(crate) fn wait_for_tracker(
        &self,
        id: RunId,
        scanner: Scanner<'_>,
    ) -> Result<(), StoreError> {
        self.stop_with_reason(
            id,
            RunStatus::TrackerHeld,
            &Reason::fixed(TRACKER.0, TRACKER.1).checked(scanner),
        )
    }

    pub(crate) fn stop_with_reason(
        &self,
        id: RunId,
        status: RunStatus,
        reason: &Reason,
    ) -> Result<(), StoreError> {
        let tx = self
            .connection
            .is_autocommit()
            .then(|| self.connection.unchecked_transaction())
            .transpose()?;
        reason.save(self, id)?;
        self.set_status(id, status)?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(())
    }

    pub(crate) fn stop_cancelled(&self, id: RunId, status: RunStatus) -> Result<(), StoreError> {
        self.stop_with_error(id, status, &WorkflowError::Cancelled, Scanner::default())
    }

    // A stale attempt changes the effective audit status even before recovery
    // updates the run. Preserve a more specific stop from the workflow.
    pub(crate) fn reconcile_attempts(&self, id: RunId) -> Result<(), StoreError> {
        let tx = self.connection.unchecked_transaction()?;
        if tx.execute(
            "UPDATE attempts SET status = 'interrupted', finished_at = CURRENT_TIMESTAMP
             WHERE run_id = ?1 AND status = 'running'",
            [id.get()],
        )? > 0
            && self.stored_reason(id)?.is_none()
        {
            Reason::fixed(INTERRUPTED.0, INTERRUPTED.1)
                .checked(Scanner::default())
                .save(self, id)?;
        }
        tx.commit()?;
        Ok(())
    }

    // A standalone provider call leaves runs.status registered. The audit then
    // derives the effective status from the last attempt. Its transaction owns
    // this reason until another attempt starts or a workflow takes over.
    pub(crate) fn attempt_stop(
        &self,
        id: RunId,
        error: Option<&ExecutionError>,
    ) -> Result<(), StoreError> {
        if self.run(id)?.status == RunStatus::Registered {
            if let Some(cause) = error {
                let (code, text) = provider::execution(cause);
                Reason::fixed(code, text)
                    .checked(Scanner::default())
                    .save(self, id)?;
            } else {
                self.connection
                    .execute("DELETE FROM run_stops WHERE run_id=?1", [id.get()])?;
            }
        }
        Ok(())
    }

    pub(crate) fn limit_stop(&self, id: RunId) -> rusqlite::Result<()> {
        Reason::fixed("provider_limit", "A provider limit paused the run.")
            .checked(Scanner::default())
            .save(self, id)
    }

    fn stored_reason(&self, id: RunId) -> rusqlite::Result<Option<(String, String)>> {
        self.connection
            .query_row(
                "SELECT code,reason FROM run_stops WHERE run_id=?1",
                [id.get()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
    }

    pub(crate) fn run_stop(
        &self,
        audit: &RunAudit,
        version: u32,
        approval_required: bool,
    ) -> Result<Option<Stop>, StoreError> {
        let run = &audit.run;
        if approval_required && run.status == RunStatus::Approved {
            return Ok(approval_stop(audit));
        }
        if !matches!(
            run.status,
            RunStatus::Failed
                | RunStatus::Cancelled
                | RunStatus::GateHeld
                | RunStatus::TrackerHeld
                | RunStatus::Interrupted
                | RunStatus::NotReproduced
                | RunStatus::NeedsInput
                | RunStatus::ChangesRequired
        ) {
            return Ok(None);
        }
        let stored = if version >= STOP_VERSION {
            self.stored_reason(run.id)?
        } else {
            None
        };
        let (code, reason) = if let Some(saved) = stored {
            saved
        } else if let Some(hold) = &audit.limit_hold {
            let reason = Reason::fixed("provider_limit", hold).checked(Scanner::default());
            (reason.code.into(), reason.sentence)
        } else if run.status == RunStatus::ChangesRequired
            && let Some(review) = &audit.review
        {
            ("review_findings".into(), findings(review.blocking_findings))
        } else {
            (
                "not_recorded".into(),
                "No reason was recorded for this run.".into(),
            )
        };
        let id = run.id.get();
        let worktree = self.state_dir()?.join(format!("worktrees/run-{id}"));
        let next_step = self.next_step(audit, version, &code)?;
        Ok(Some(Stop {
            code,
            reason,
            worktree: worktree.is_dir().then_some(worktree),
            next_step,
        }))
    }
}

// Current settings and enrolment can change after delivery. Never persist this stop.
fn approval_stop(audit: &RunAudit) -> Option<Stop> {
    let attempt = audit.attempts.last()?.id;
    let approval = audit.approvals.iter().find(|row| row.attempt == attempt)?;
    let error = approval.presence.error.as_deref()?;
    let reason = Reason::fixed(
        "approval_invalid",
        &format!("Approval check failed ({error})."),
    )
    .checked(Scanner::default());
    let revision = audit
        .review
        .as_ref()
        .filter(|review| review.attempt == attempt)
        .and_then(|review| crate::handoff::Revision::try_from(review.revision.clone()).ok());
    let revision = revision
        .as_ref()
        .map_or("REV", crate::handoff::Revision::as_str);
    let id = audit.run.id.get();
    let command = factory(&format!(
        "run approve {id} --revision {revision} --operator \"$OPERATOR\""
    ));
    Some(Stop {
        code: reason.code.into(),
        reason: reason.sentence,
        worktree: None,
        next_step: format!(
            "If this run still needs delivery, review it and run `{command}` at the terminal."
        ),
    })
}
