//! The policy can refer to another repository only by an operator-defined name.
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{ContextPolicy, Policy, Revision, WorkflowError};
use crate::context::{self, Context, ContextError};
use crate::secret_scan::Scanner;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionSource {
    pub root: PathBuf,
    pub commit: Revision,
    pub paths: Vec<PathBuf>,
}

fn valid_paths(paths: &[PathBuf]) -> bool {
    paths.iter().all(|path| {
        !path.as_os_str().is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            && !path.to_string_lossy().chars().any(char::is_control)
    })
}

impl ContextPolicy {
    pub(super) fn valid(&self) -> bool {
        self.budget_bytes <= context::CONTEXT_LIMIT
            && valid_paths(&self.decision_paths)
            && self.decision_sources.iter().all(|name| {
                !name.is_empty()
                    && name != "project"
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    && Scanner::default().check("decision source", name).is_ok()
            })
    }
}

impl Policy {
    pub(crate) fn decisions(&self) -> Option<&ContextPolicy> {
        self.document.context.as_ref().filter(|settings| {
            settings.budget_bytes > 0
                && !(settings.decision_paths.is_empty() && settings.decision_sources.is_empty())
        })
    }

    #[must_use]
    pub fn decision_sources(&self) -> &[String] {
        self.decisions()
            .map_or(&[], |settings| &settings.decision_sources)
    }

    /// Resolve only the approved source names, before starting a run.
    ///
    /// # Errors
    /// Returns an error for missing sources or paths outside a source.
    pub fn bind_decision_sources(
        &mut self,
        sources: &BTreeMap<String, DecisionSource>,
    ) -> Result<(), WorkflowError> {
        let mut bound = BTreeMap::new();
        for name in self.decision_sources() {
            let source = sources
                .get(name)
                .filter(|s| !s.paths.is_empty() && valid_paths(&s.paths))
                .ok_or_else(|| ContextError::DecisionSource(name.clone()))?;
            bound.insert(name.clone(), source.clone());
        }
        if let Some(settings) = &mut self.document.context {
            settings.bound = bound;
        }
        Ok(())
    }

    /// Assemble the same implementation context for execution and preview.
    ///
    /// # Errors
    /// Returns an error if a configured source or the approved tree cannot be read.
    pub fn implementation_context(
        &self,
        root: &Path,
        scope: &Path,
        base: &str,
        task: &str,
        brief: Option<&str>,
    ) -> Result<Context, ContextError> {
        self.implementation_with_feedback(root, scope, base, task, None, brief)
    }

    pub(super) fn implementation_with_feedback(
        &self,
        root: &Path,
        scope: &Path,
        base: &str,
        task: &str,
        expanded_task: Option<&str>,
        brief: Option<&str>,
    ) -> Result<Context, ContextError> {
        let settings = self.decisions();
        // When decisions are enabled, reserve their bytes before selecting files.
        let budget = if settings.is_some() {
            0
        } else {
            self.context_budget()
        };
        let mut source = context::Source::new(root, scope, base);
        source.write_scope = Some(self.write_scope(root)?);
        source.prompts = &self.document.prompts;
        source.limits = self.instruction_limits();
        source.workspace = self.workspace_rules.as_ref();
        source.agent = self.bound_agent(crate::provider::Role::Implement)?;
        let mut result =
            context::implementation_with_feedback(&source, task, expanded_task, brief, budget)?;
        let Some(settings) = settings else {
            return Ok(result);
        };
        let revision = result.snapshot.revision.clone();
        result.add_decisions(root, &revision, task, &self.document.write_paths, settings)?;
        Ok(result)
    }
}

// Keep owner drafts out of the implementation claims sent to follow-up reviewers.
pub(super) fn split_owner_note(
    input: &super::Inputs<'_>,
    output: &str,
) -> Result<Option<(String, String)>, WorkflowError> {
    if input.policy.decisions().is_none() {
        return Ok(None);
    }
    let Ok(mut report) = serde_json::from_str::<serde_json::Value>(output) else {
        return Ok(None);
    };
    let Some(serde_json::Value::String(note)) = report
        .as_object_mut()
        .and_then(|fields| fields.remove("new_decision"))
    else {
        return Ok(None);
    };
    let note = note.trim();
    if note.is_empty() {
        return Ok(None);
    }
    input.scanner().check("draft decision", note)?;
    Ok(Some((
        format!("Draft decision for owner review (untrusted implementer report): {note}"),
        report.to_string(),
    )))
}
