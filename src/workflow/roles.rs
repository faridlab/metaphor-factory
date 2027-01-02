//! Restrict opt-in provider roles to plain implementation and patch review.

use super::{Policy, WorkflowError};
use crate::model_policy::Provider;

impl Policy {
    pub(super) fn check_role_profile(
        &self,
        writer: Provider,
        reader: Provider,
    ) -> Result<(), WorkflowError> {
        if !self.has_fallback() && writer != Provider::Claude && reader != Provider::Codex {
            return Ok(());
        }
        let feature = if self.is_report() {
            "reports"
        } else if self.document.hidden_scenarios.is_some() {
            "hidden scenarios"
        } else if self.document.planning.is_some() {
            "planning"
        } else if self.review_with_files() {
            "review with files"
        } else if !self.document.parallel.reviewers.is_empty() {
            "parallel reviewers"
        } else if self.uses_agents() {
            "bound agents"
        } else if self.extensions().is_some()
            || self
                .document
                .gates
                .iter()
                .any(crate::gates::Gate::is_extension)
        {
            "extensions or MCP tools"
        } else {
            return Ok(());
        };
        if self.has_fallback() {
            return Err(WorkflowError::FallbackProfile(feature));
        }
        Err(WorkflowError::RoleProfile(feature))
    }
}
