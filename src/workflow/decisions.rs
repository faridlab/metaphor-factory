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
        let Some(settings) = self.decisions() else {
            return context::implementation(root, scope, base, task, brief, self.context_budget());
        };
        let mut result = context::implementation(root, scope, base, task, brief, 0)?;
        let revision = result.snapshot.revision.clone();
        result.add_decisions(root, &revision, task, &self.document.write_paths, settings)?;
        Ok(result)
    }
}

pub(super) fn owner_note(
    input: &super::Inputs<'_>,
    output: &str,
) -> Result<Option<String>, WorkflowError> {
    #[derive(Deserialize)]
    struct Report {
        new_decision: String,
    }
    if input.policy.decisions().is_none() {
        return Ok(None);
    }
    let Ok(report) = serde_json::from_str::<Report>(output) else {
        return Ok(None);
    };
    let note = report.new_decision.trim();
    if note.is_empty() {
        return Ok(None);
    }
    input.scanner().check("draft decision", note)?;
    Ok(Some(format!(
        "Draft decision for owner review (untrusted implementer report): {note}"
    )))
}
