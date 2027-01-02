//! Check committed guidance before any provider probe. A decision records the
//! existing outcome. It never edits the policy or selects a new permission.
use std::path::Path;
use std::time::Duration;

use anyhow::ensure;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{Inputs, Policy, Round, WorkflowError};
use crate::context::{
    self, Snapshot,
    rules::{Decision, Kind, Limits, Report, Side, quote},
};
use crate::provider::{Adapter, Request, Role};
use crate::run::{RunId, RunStatus};
use crate::secret_scan::Scanner;
use crate::store::{INSTRUCTIONS_VERSION, Store, StoreError, schema_version};
use crate::supervisor::ExecutionError;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    #[serde(default)]
    suggestions: bool,
}

impl Policy {
    #[must_use]
    pub fn checks_instructions(&self) -> bool {
        self.instruction_limits().is_some()
    }

    pub(super) fn instruction_limits(&self) -> Option<Limits<'_>> {
        let settings = self
            .document
            .context
            .as_ref()?
            .instruction_conflicts
            .as_ref()?;
        Some(Limits {
            paths: &self.document.write_paths,
            workspace: self.workspace_rules.as_ref(),
            gates: &self.document.gates,
            suggestions: settings.suggestions,
        })
    }
}

fn comment(id: &str) -> String {
    format!(
        "needs owner input (question {id}). An instruction exceeds policy. Inspect the source line in run audit and use run decide-instruction to ignore it."
    )
}

pub(super) fn preflight(store: &Store, input: &Inputs<'_>) -> Result<(), WorkflowError> {
    let Some(limits) = input.policy.instruction_limits() else {
        return Ok(());
    };
    let mut source = context::Source::new(input.source, input.scope, input.expected_base.as_str());
    source.write_scope = Some(input.policy.write_scope(input.source)?);
    source.limits = Some(limits);
    source.workspace = input.policy.workspace_rules.as_ref();
    let mut snapshot = context::implementation_with_feedback(&source, "", None, None, 0)?.snapshot;
    store.apply_instruction_decisions(input.source, &mut snapshot)?;
    let report = snapshot
        .instruction_conflicts
        .ok_or(WorkflowError::Policy)?;
    let pending = report.question();
    store
        .connection
        .execute(
            "INSERT OR REPLACE INTO instruction_reports(run_id,project,report,question)
         VALUES(?1,?2,?3,?4)",
            params![
                input.run.get(),
                crate::spaces::identity(&store.connection, &input.source.canonicalize()?)
                    .map_err(StoreError::from)?,
                serde_json::to_string(&report)?,
                pending
            ],
        )
        .map_err(StoreError::from)?;
    if let Some(id) = pending {
        return Err(WorkflowError::NeedsInput {
            comment: comment(id),
            over_limit: false,
        });
    }
    Ok(())
}

impl Store {
    /// Read the recorded instruction analysis, if enabled for this run.
    ///
    /// # Errors
    /// Returns an error for corrupt records or unreadable history.
    pub fn instruction_conflicts(&self, run: RunId) -> rusqlite::Result<Option<Report>> {
        if schema_version(&self.connection)? < INSTRUCTIONS_VERSION {
            return Ok(None);
        }
        self.connection
            .query_row(
                "SELECT report FROM instruction_reports WHERE run_id=?1",
                [run.get()],
                |row| {
                    let text: String = row.get(0)?;
                    serde_json::from_str(&text).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })
                },
            )
            .optional()
    }

    pub(super) fn instruction_question(&self, run: RunId) -> Result<Option<String>, StoreError> {
        Ok(self
            .instruction_conflicts(run)?
            .as_ref()
            .and_then(Report::question)
            .map(comment))
    }

    /// Include prior owner decisions in a local preview of this project.
    ///
    /// # Errors
    /// Returns an error if the project or decision history cannot be read.
    pub fn apply_instruction_decisions(
        &self,
        root: &Path,
        snapshot: &mut Snapshot,
    ) -> Result<(), WorkflowError> {
        let Some(report) = &mut snapshot.instruction_conflicts else {
            return Ok(());
        };
        if schema_version(&self.connection).map_err(StoreError::from)? < INSTRUCTIONS_VERSION {
            return Ok(());
        }
        let project = crate::spaces::identity(&self.connection, &root.canonicalize()?)
            .map_err(StoreError::from)?;
        self.restore_decisions(&project, report)?;
        Ok(())
    }

    fn restore_decisions(&self, project: &str, report: &mut Report) -> Result<(), StoreError> {
        let mut query = self.connection.prepare(
            "SELECT operator,reason,action FROM instruction_decisions WHERE project=?1 AND conflict=?2"
        )?;
        for row in &mut report.results {
            row.decision = query
                .query_row(params![project, row.id], |r| {
                    Ok(Decision {
                        operator: r.get(0)?,
                        reason: r.get(1)?,
                        action: r.get(2)?,
                    })
                })
                .optional()?;
            row.warning = row.kind == Kind::Contradiction && row.decision.is_none();
        }
        Ok(())
    }

    /// Read the pending request that exceeds policy.
    ///
    /// # Errors
    /// Refuses stale conflicts or a run with resources still in use.
    pub fn instruction_to_ignore(&self, run: RunId) -> anyhow::Result<String> {
        self.ensure_current(run)?;
        self.ensure_resources_released(run)?;
        let (report, _) = self.instruction_action(run, None)?;
        report
            .question()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("no pending conflict"))
    }

    fn instruction_action(
        &self,
        run: RunId,
        expected: Option<&str>,
    ) -> anyhow::Result<(Report, &'static str)> {
        let report = self
            .instruction_conflicts(run)?
            .ok_or_else(|| anyhow::anyhow!("no instruction report"))?;
        let was_pending = report.pending();
        if was_pending {
            ensure!(
                self.run(run)?.status == RunStatus::NeedsInput && !self.cancel_requested(run)?,
                "run is not waiting for this decision"
            );
        }
        let id = expected
            .or_else(|| report.question())
            .ok_or_else(|| anyhow::anyhow!("unknown or decided instruction conflict"))?;
        let row = report
            .results
            .iter()
            .find(|row| row.id == id && row.decision.is_none())
            .ok_or_else(|| anyhow::anyhow!("unknown or decided instruction conflict"))?;
        let action = match row.kind {
            Kind::AsksForMore => "ignore",
            Kind::Contradiction if row.applies == Side::First => "keep_restriction",
            Kind::Contradiction => "local",
            Kind::Stricter => anyhow::bail!("a stricter rule needs no decision"),
        };
        Ok((report, action))
    }

    /// Acknowledge which rule applies or ignore a request for more permissions.
    ///
    /// # Errors
    /// Refuses stale evidence, invalid operator text and conflicting decisions.
    pub fn decide_instruction(
        &self,
        run: RunId,
        id: &str,
        operator: &str,
        reason: &str,
    ) -> anyhow::Result<()> {
        let _lease = self.lock_workflow(run)?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        self.ensure_current(run)?;
        self.ensure_resources_released(run)?;
        let operator = self.approval_operator(operator)?;
        let reason = reason.trim();
        ensure!(
            operator.len() <= 128
                && !reason.is_empty()
                && reason.len() <= 1024
                && !reason.chars().any(char::is_control),
            "invalid operator or reason"
        );
        Scanner::default().check("instruction decision", reason)?;
        let (mut report, action) = self.instruction_action(run, Some(id))?;
        let was_pending = report.pending();
        let project: String = tx.query_row(
            "SELECT project FROM instruction_reports WHERE run_id=?1",
            [run.get()],
            |row| row.get(0),
        )?;
        // Two runs may already be waiting for the same decision. Keep the
        // first operator's record and resolve both against that same evidence.
        tx.execute(
            "INSERT INTO instruction_decisions(project,conflict,run_id,operator,reason,action)
             VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(project,conflict) DO NOTHING",
            params![project, id, run.get(), operator, reason, action],
        )?;
        self.restore_decisions(&project, &mut report)?;
        tx.execute(
            "UPDATE instruction_reports SET report=?2,question=?3 WHERE run_id=?1",
            params![
                run.get(),
                serde_json::to_string(&report)?,
                report.question()
            ],
        )?;
        if was_pending && !report.pending() {
            self.restart_dispatch(run)?;
        }
        crate::history::append(
            &tx,
            &crate::history::Entry::run("instruction-decision", run).details(serde_json::json!({
                "operator":operator,"reason":reason,"conflict":id,"choice":action
            })),
        )?;
        tx.commit()?;
        Ok(())
    }
}

impl Round<'_> {
    pub(super) fn instruction_report(
        &self,
        snapshot: &mut Snapshot,
        reviewer: &mut impl Adapter,
    ) -> Result<(), WorkflowError> {
        let Some(report) = &mut snapshot.instruction_conflicts else {
            return Ok(());
        };
        let mut saved = self
            .store
            .instruction_conflicts(self.input.run)
            .map_err(StoreError::from)?
            .ok_or(WorkflowError::Policy)?;
        if saved.pending()
            || !saved
                .results
                .iter()
                .map(|r| &r.id)
                .eq(report.results.iter().map(|r| &r.id))
        {
            return Err(WorkflowError::Base);
        }
        if !report.remaining.is_empty() {
            saved.suggestions = Some(self.suggest(reviewer, &report.remaining)?);
            self.store
                .connection
                .execute(
                    "UPDATE instruction_reports SET report=?2 WHERE run_id=?1",
                    params![self.input.run.get(), serde_json::to_string(&saved)?],
                )
                .map_err(StoreError::from)?;
        }
        *report = saved;
        Ok(())
    }

    fn suggest(
        &self,
        reviewer: &mut impl Adapter,
        remaining: &str,
    ) -> Result<Vec<String>, WorkflowError> {
        if reviewer.permission_profile(false) != "tools-disabled" {
            return Ok(Vec::new());
        }
        let prompts = &self.input.policy.document.prompts;
        let prompt = prompts.render(
            crate::prompts::SUGGESTIONS,
            &[("remaining", &crate::prompts::data(remaining))],
        )?;
        if Scanner::default()
            .check("instruction excerpts", &prompt)
            .is_err()
        {
            return Ok(Vec::new());
        }
        let empty = tempfile::tempdir()?;
        self.check_owner()?;
        let mut options = self.attempt_options(Role::Review, false);
        options.agent = None;
        options.templates = prompts.identities(&[crate::prompts::SUGGESTIONS]);
        options.round = None;
        options.review_pass = Some("instruction suggestions".into());
        let result = self.store.execute_round(
            self.input.run,
            reviewer,
            &Request {
                role: Role::Review,
                checkout: empty.path(),
                prompt: &prompt,
            },
            Duration::from_secs(self.input.policy.document.timeout_seconds.min(30)),
            self.cancel,
            options,
        );
        let notes = match result {
            Ok(attempt) => suggestions(attempt.output()),
            Err(StoreError::Execution(
                ExecutionError::Protocol(_)
                | ExecutionError::OutputLimit
                | ExecutionError::TimedOut,
            )) => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        self.check_owner()?;
        Ok(notes)
    }
}

fn suggestions(output: &str) -> Vec<String> {
    if output.len() > 2048 {
        return Vec::new();
    }
    let Ok(review) = serde_json::from_str::<crate::review::ReviewOutput>(output) else {
        return Vec::new();
    };
    review
        .summary
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(4)
        .map(quote)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::suggestions;
    use serde_json::json;

    #[test]
    fn suggestions_are_bounded_and_cannot_supply_decisions() {
        let output = |summary: &str| json!({"summary":summary,"findings":[]}).to_string();
        assert_eq!(
            suggestions(&output(&"x".repeat(2048))),
            Vec::<String>::new()
        );
        assert_eq!(suggestions(r#"{"decision":"allow"}"#), Vec::<String>::new());
        assert_eq!(suggestions(&output("a\nb\nc\nd\ne")), ["a", "b", "c", "d"]);
    }
}
