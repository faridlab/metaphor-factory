//! Select again for each implementation attempt. Neither the saved plan nor a
//! previous prompt authorizes a retry.
use super::{MAX_INPUT_BYTES, Path, Policy, Round, Store, StoreError, WorkflowError, prompts};
use crate::context::{Context, TemplateIdentity};
use crate::solutions::Suggestion;
use crate::store::AttemptKind;

impl Policy {
    #[must_use]
    pub fn solutions_enabled(&self) -> bool {
        !self.is_report()
            && self
                .document
                .context
                .as_ref()
                .is_some_and(|c| c.solutions == Some(true))
    }

    fn extra_templates(&self) -> Vec<&'static prompts::Template> {
        let mut extra = Vec::new();
        if self.document.team.is_some() {
            extra.extend([
                prompts::TEAM_REQUEST,
                prompts::TEAM_RETURN,
                prompts::TEAM_REVIEW,
            ]);
        }
        if self.solutions_enabled() {
            extra.push(prompts::SOLUTIONS);
        }
        if self.document.remediation.settle_calls > 0 {
            extra.extend([prompts::SETTLE, prompts::DISMISSED]);
        }
        extra
    }

    pub(super) fn previous_fingerprint(&self) -> String {
        self.document.prompts.set_digest(
            self.document.uses_rewrite(),
            &self.extra_templates(),
            prompts::TemplateSet::V2,
        )
    }

    pub(super) fn v3_fingerprint(&self) -> String {
        self.document.prompts.set_digest(
            self.document.uses_rewrite(),
            &self.extra_templates(),
            prompts::TemplateSet::V3,
        )
    }

    pub(super) fn prompt_fingerprint(&self) -> String {
        let doc = &self.document;
        let extra = self.extra_templates();
        if extra.is_empty() {
            doc.prompts.fingerprint(doc.uses_rewrite())
        } else {
            doc.prompts.fingerprint_with(doc.uses_rewrite(), &extra)
        }
    }

    pub(super) fn plan_templates(&self) -> Vec<TemplateIdentity> {
        let doc = &self.document;
        let mut ids = doc
            .prompts
            .identities(prompts::templates(doc.uses_rewrite()));
        ids.extend(doc.prompts.identities(&self.extra_templates()));
        ids
    }

    pub(super) fn suggestions(
        &self,
        store: &Store,
        source: &Path,
        task: &str,
    ) -> Result<Vec<Suggestion>, WorkflowError> {
        if !self.solutions_enabled() {
            return Ok(Vec::new());
        }
        store
            .suggestions(source, task, &self.document.write_paths)
            .map_err(|_| StoreError::Solution.into())
    }

    /// Include matching solution receipts in the local context preview.
    ///
    /// # Errors
    /// Returns an error for invalid operator settings or unavailable history.
    pub fn preview_solutions(
        &self,
        context: &mut Context,
        root: &Path,
        task: &str,
        state: Option<&Path>,
    ) -> Result<(), WorkflowError> {
        if self.solutions_enabled()
            && let Some(path) = state.map(|s| s.join("factory.sqlite3"))
            && path.try_exists()?
        {
            let store = Store::open_for_read(&path)?;
            self.append_solutions(context, self.suggestions(&store, root, task)?)?;
        }
        Ok(())
    }

    fn append_solutions(
        &self,
        context: &mut Context,
        mut items: Vec<Suggestion>,
    ) -> Result<(), WorkflowError> {
        let snapshot = &mut context.snapshot;
        let used: usize = [
            "decisions",
            "reuse",
            "named",
            "related",
            "decision",
            "handoff",
            "recent",
            "paths",
        ]
        .iter()
        .filter_map(|key| snapshot.layer_bytes.get(key))
        .sum();
        let room = self
            .context_budget()
            .saturating_sub(used)
            .min(MAX_INPUT_BYTES.saturating_sub(context.prompt.len()));
        let catalogue = &self.document.prompts;
        while !items.is_empty() {
            let json = serde_json::to_string(&items)?
                .replace('\u{85}', "\\u0085")
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029");
            let suffix = catalogue.render(prompts::SOLUTIONS, &[("data", &json)])?;
            if suffix.len() <= room {
                snapshot.solutions = items
                    .iter()
                    .map(Suggestion::receipt)
                    .collect::<serde_json::Result<_>>()?;
                context.prompt.push_str(&suffix);
                snapshot.layer_bytes.insert("solutions", suffix.len());
                snapshot
                    .templates
                    .extend(catalogue.identities(&[prompts::SOLUTIONS]));
                context.hash()?;
                break;
            }
            items.pop();
        }
        Ok(())
    }
}

impl Round<'_> {
    pub(super) fn solution_context(
        &self,
        base: &Context,
        implementation: bool,
        attempt: u8,
        step: &super::resume::Progress,
    ) -> Result<(Option<Context>, AttemptKind), WorkflowError> {
        let input = self.input;
        if implementation && input.policy.solutions_enabled() {
            let items = input
                .policy
                .suggestions(self.store, input.source, input.task)?;
            if !items.is_empty() {
                let mut context = base.clone();
                input.policy.append_solutions(&mut context, items)?;
                if context.snapshot.solutions.is_empty() {
                    return Ok((None, AttemptKind::Role));
                }
                let kind = AttemptKind::Solutions(context.snapshot.solutions.clone());
                input
                    .scanner()
                    .check("implementation prompt", &context.prompt)?;
                let name = if step.scope_repair {
                    if let Some(state) = &step.team {
                        format!(
                            "solutions-context-scope-{}-{}.json",
                            step.gate_repairs, state.used
                        )
                    } else {
                        format!("solutions-context-scope-{}.json", step.gate_repairs)
                    }
                } else {
                    format!("solutions-context-{attempt}.json")
                };
                super::write_record(
                    &input.state_dir.join(self.directory()).join(name),
                    &context.snapshot,
                )?;
                return Ok((Some(context), kind));
            }
        }
        Ok((None, AttemptKind::Role))
    }
}
