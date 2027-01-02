use super::{Policy, WorkflowError};
use crate::workspace_rules::{Bound, Checkpoint, KEY};
use std::path::PathBuf;

impl Policy {
    /// Apply the operator's restrictions to the resolved project policy.
    ///
    /// # Errors
    /// Refuses a second binding or a write scope wholly inside protected paths.
    pub fn bind_workspace(&mut self, rules: Option<Bound>) -> Result<(), WorkflowError> {
        if self.workspace_rules.is_some() {
            return Err(WorkflowError::Policy);
        }
        if let Some(bound) = &rules
            && !self.is_report()
        {
            let doc = &mut self.document;
            if !doc.write_paths.is_empty()
                && doc.write_paths.iter().all(|path| bound.protects(path))
            {
                return Err(WorkflowError::GateHeld(format!(
                    "{}all write_paths. Change the task or ask the operator to change the workspace rules and register a new run",
                    crate::stop_reason::gate::WORKSPACE
                )));
            }
            if let Some(level) = bound.safety.blocking_severity {
                doc.review.blocking_severity = doc.review.blocking_severity.min(level);
            }
            if bound.safety.dependency_review {
                doc.dependency_review = Some(crate::dependency_changes::Policy::default());
            }
        }
        self.workspace_rules = rules;
        Ok(())
    }

    /// # Errors
    /// Fails if evidence saved at the start of the run is damaged.
    pub fn restore_workspace(
        &mut self,
        store: &super::Store,
        run: super::RunId,
    ) -> anyhow::Result<()> {
        if let Checkpoint::Started(rules) = store.checkpoint_rules(run)? {
            self.bind_workspace(rules)?;
        }
        Ok(())
    }

    pub(super) fn verify_workspace(&self, inputs: &serde_json::Value) -> Result<(), WorkflowError> {
        if Bound::saved(inputs.get(KEY))? != self.workspace_rules {
            return Err(WorkflowError::Resume("workspace rules changed".into()));
        }
        Ok(())
    }

    pub(crate) fn protects_paths(&self) -> bool {
        self.workspace_rules
            .as_ref()
            .is_some_and(|rules| !rules.safety.protected_paths.is_empty())
    }

    pub(crate) fn check_workspace_paths(&self, files: &[PathBuf]) -> Result<(), WorkflowError> {
        if let Some(rules) = &self.workspace_rules
            && let Some(path) = files.iter().find(|path| rules.protects(path))
        {
            return Err(WorkflowError::GateHeld(format!(
                "{}{}",
                crate::stop_reason::gate::WORKSPACE,
                path.display()
            )));
        }
        Ok(())
    }

    pub(super) fn prompt_limit(&self) -> WorkflowError {
        if self.workspace_rules.as_ref().is_some_and(Bound::has_prompt) {
            super::ContextError::WorkspaceLimit.into()
        } else {
            WorkflowError::Input
        }
    }

    pub(super) fn review_limit(&self, mut error: WorkflowError) -> WorkflowError {
        if self.workspace_rules.as_ref().is_some_and(Bound::has_prompt)
            && let WorkflowError::ReviewHeld(reason) = &mut error
        {
            reason.push_str(" including workspace rules");
        }
        error
    }
}
