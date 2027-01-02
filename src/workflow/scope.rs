//! A scope correction continues the current implementation without staging it.
use super::{
    Adapter, ContextError, Path, Policy, RecordedAttempt, Round, WorkflowError, WorktreeError,
    context, digest, prompts, repair, resume, safety,
};

fn line(value: &impl serde::Serialize) -> Result<String, ContextError> {
    serde_json::to_string(value)
        .map(|json| {
            json.replace('\u{85}', "\\u0085")
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029")
        })
        .map_err(|_| ContextError::Scope)
}

impl Policy {
    pub(super) fn write_scope(&self, root: &Path) -> Result<String, ContextError> {
        let paths = line(&self.document.write_paths)?;
        let mut scope = format!(
            "Write scope: {paths}. Create, change and delete files only inside this scope. Leave all other files unchanged, including documentation. If another file is needed, mention it in the report instead of editing it. A later step may narrow this scope."
        );
        let mut protected = repair::definitions(self, root);
        protected.retain(|path| root.join(path).is_file());
        if !protected.is_empty() {
            scope.push_str(" Never change these check files: ");
            scope.push_str(&line(&protected)?);
        }
        scope.push('\n');
        Ok(scope)
    }
}

impl Round<'_> {
    pub(super) fn scoped_report(
        &self,
        adapter: &mut impl Adapter,
        prompt: &context::Context,
        step: &mut resume::Progress,
    ) -> Result<RecordedAttempt, WorkflowError> {
        let policy = self.input.policy;
        let paths = &policy.document.write_paths;
        let mut correction = None;
        loop {
            safety::check()?;
            let current = correction.as_ref().unwrap_or(prompt);
            self.input
                .scanner()
                .check("implementation prompt", &current.prompt)?;
            let report = self.invoke(adapter, current, step, None)?;
            self.check_owner()?;
            if policy.protects_paths() {
                let status =
                    crate::git::status(self.checkout.path()).map_err(WorktreeError::from)?;
                let changed = status
                    .split_terminator('\0')
                    .filter_map(|entry| entry.get(3..))
                    .map(std::path::PathBuf::from)
                    .collect::<Vec<_>>();
                policy.check_workspace_paths(&changed)?;
            }
            if policy.document.remediation.gate_attempts == 0 {
                return Ok(report);
            }
            let permitted = |files: &[std::path::PathBuf]| policy.check_route_paths(files).is_ok();
            let outside =
                match self
                    .checkout
                    .outside_paths(&step.parent, paths, &step.protected, permitted)
                {
                    Err(WorktreeError::OutOfScope(path))
                        if !permitted(std::slice::from_ref(&path)) =>
                    {
                        policy.check_workspace_paths(std::slice::from_ref(&path))?;
                        return Err(WorkflowError::GateHeld(format!(
                            "{}{}",
                            crate::stop_reason::gate::SENSITIVE,
                            path.display()
                        )));
                    }
                    result => result?,
                };
            if outside.is_empty() {
                return Ok(report);
            }
            for path in &outside {
                let key = digest(path.as_os_str().as_encoded_bytes());
                if !step.named_paths.insert(key) || step.gate_repairs == 0 {
                    return Err(WorktreeError::OutOfScope(path.clone()).into());
                }
            }
            correction = Some(policy.document.prompts.extend(
                prompt,
                prompts::SCOPE_REPAIR,
                &[
                    ("paths", &line(paths)?),
                    ("outside", &line(&outside)?),
                    ("revision", step.parent.as_str()),
                ],
            )?);
            step.gate_repairs -= 1;
            step.scope_repair = true;
            step.save(self)?;
        }
    }

    pub(super) fn prepare_attempt(&self, step: &resume::Progress) -> Result<(), WorkflowError> {
        if step.scope_repair {
            self.checkout.check_parent(&step.parent)?;
        } else if let Some(tree) = &step.held_tree {
            super::questions::restore(self.checkout.path(), &step.parent, tree)?;
        } else if self.number.is_some()
            || self.input.policy.document.bugfix.is_some()
            || self.input.policy.document.refactor.is_some()
        {
            super::verify_revision(self.checkout.path(), &step.parent)?;
        }
        Ok(())
    }
}
