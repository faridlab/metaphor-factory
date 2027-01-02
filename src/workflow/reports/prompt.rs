use super::{
    AtomicBool, ContextError, Files, InvalidReport, MAX_INPUT_BYTES, Path, Policy, Revision, Value,
    WorkflowError, git, json, safe_path,
};
use crate::workflow::review_copy::ReviewCopy;
use crate::{agent, prompts, provider::Role};
use std::io::Read;

pub(super) fn compile(
    policy: &Policy,
    spec: &'static prompts::Template,
    agent: &agent::Agent,
    revision: &str,
    data: &Value,
) -> Result<String, ContextError> {
    let instructions = agent.prompt();
    let json = data.to_string();
    let content = prompts::data(&json);
    let mut values = vec![
        ("agent", instructions.as_str()),
        ("revision", revision),
        ("data", content.as_ref()),
    ];
    if spec.id == prompts::ARCHITECTURE.id {
        let reconsider = if data.get("critique").is_some() {
            "Reconsider the proposal in light of the critique. "
        } else {
            ""
        };
        values.push(("reconsider", reconsider));
    }
    let mut prompt = policy.document.prompts.render(spec, &values)?;
    if let Some(rules) = &policy.workspace_rules {
        prompt.push_str(&prompts::workspace(rules, rules.guidance.as_deref()));
    }
    Ok(prompt)
}

impl Policy {
    pub(in crate::workflow) fn preview_report(
        &self,
        root: &Path,
        base: &str,
        role: Role,
        task: &str,
    ) -> Result<String, WorkflowError> {
        let revision: Revision = crate::context::commit(root, base)?
            .trim()
            .to_owned()
            .try_into()
            .map_err(WorkflowError::Handoff)?;
        let scratch = tempfile::tempdir()?;
        let scanner = self.scanner(scratch.path());
        scanner.check("report task", task)?;
        let mut files =
            self.report_files(root, &revision, scratch.path(), &AtomicBool::new(false))?;
        let mut data = json!({"task":task});
        let (spec, id) = if let Some(settings) = &self.document.architecture {
            files.remove(&settings.template).ok_or(InvalidReport)?;
            match role {
                Role::Implement => (prompts::ARCHITECTURE, "lead-architect"),
                Role::Review => (prompts::CRITIQUE, "architecture-critic"),
            }
        } else if self.document.rewrite.is_some() {
            match role {
                Role::Implement => (prompts::INVENTORY, "product-analyst"),
                Role::Review => {
                    data["items"] = json!([]);
                    (prompts::OMISSIONS, "domain-expert")
                }
            }
        } else if let Some(product) = &self.document.product {
            let data = super::product::preview(self, product, &files, role, task);
            let (spec, id) = match role {
                Role::Implement => (prompts::PRODUCT, "product-analyst"),
                Role::Review => (prompts::COMPARE, "domain-expert"),
            };
            let agents = agent::Catalogue::load(&[])?;
            return Ok(compile(
                self,
                spec,
                agents.get(id)?,
                revision.as_str(),
                &data,
            )?);
        } else {
            if self
                .document
                .security
                .as_ref()
                .is_none_or(|s| s.revision != revision)
            {
                return Err(InvalidReport);
            }
            data["checks"] = json!([]);
            match role {
                Role::Implement => (prompts::SECURITY, "security-engineer"),
                Role::Review => (prompts::VERDICTS, "finding-critic"),
            }
        };
        data["files"] = json!(files);
        let agents = agent::Catalogue::load(&[])?;
        Ok(compile(
            self,
            spec,
            agents.get(id)?,
            revision.as_str(),
            &data,
        )?)
    }

    pub(super) fn report_files(
        &self,
        source: &Path,
        revision: &Revision,
        state: &Path,
        cancel: &AtomicBool,
    ) -> Result<Files, WorkflowError> {
        let policy = &self.document;
        let mut names = Vec::new();
        if let Some(a) = &policy.architecture {
            names.extend_from_slice(&a.documents);
            names.push(a.template.clone());
        } else if let Some(scope) = &policy.rewrite {
            names.extend_from_slice(&scope.files);
        } else if let Some(product) = &policy.product {
            names.extend_from_slice(&product.documents);
        } else {
            let s = policy.security.as_ref().ok_or(InvalidReport)?;
            names.extend_from_slice(&s.folders);
        }
        let files = self.read_files(source, revision, state, cancel, &names)?;
        // A later revision can remove the last file in an audited folder.
        if let Some(s) = &policy.security
            && &s.revision == revision
            && !s.folders.iter().all(|dir| {
                files
                    .keys()
                    .any(|name| name.starts_with(&format!("{dir}/")))
            })
        {
            return Err(InvalidReport);
        }
        Ok(files)
    }

    pub(in crate::workflow::reports) fn read_files(
        &self,
        source: &Path,
        revision: &Revision,
        state: &Path,
        cancel: &AtomicBool,
        names: &[String],
    ) -> Result<Files, WorkflowError> {
        let mut args = vec![
            "--no-replace-objects",
            "--literal-pathspecs",
            "ls-tree",
            "-rz",
            revision.as_str(),
            "--",
        ];
        args.extend(names.iter().map(String::as_str));
        let tree = git::text(source, &args).map_err(ContextError::from)?;
        let mut blobs = Vec::new();
        for row in tree.split_terminator('\0') {
            let (meta, name) = row.split_once('\t').ok_or(InvalidReport)?;
            let mut parts = meta.split_whitespace();
            if !matches!(parts.next(), Some("100644" | "100755"))
                || parts.next() != Some("blob")
                || !safe_path(name)
            {
                return Err(InvalidReport);
            }
            blobs.push((Path::new(name), parts.next().ok_or(InvalidReport)?));
        }
        let mut files = Files::new();
        let mut remaining = MAX_INPUT_BYTES;
        ReviewCopy::stream_blobs(source, state, &blobs, cancel, |reader, path, _, size| {
            let size = usize::try_from(size).map_err(|_| WorkflowError::Input)?;
            remaining = remaining
                .checked_sub(size.saturating_add(path.as_os_str().len()))
                .ok_or(WorkflowError::Input)?;
            let mut bytes = vec![0; size];
            reader.read_exact(&mut bytes)?;
            let text = String::from_utf8(bytes).map_err(|_| InvalidReport)?;
            if text.contains('\0') {
                return Err(InvalidReport);
            }
            self.scanner(state).check("report context", &text)?;
            files.insert(path.to_str().ok_or(InvalidReport)?.to_owned(), text);
            Ok(())
        })?;
        if self.document.security.is_none()
            && (files.len() != names.len() || !names.iter().all(|d| files.contains_key(d)))
        {
            return Err(InvalidReport);
        }
        Ok(files)
    }
}
