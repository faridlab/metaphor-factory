//! Build role-specific context from a bounded scope at a Git revision.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};

use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::git::{self, GitError};
use crate::prompts::{self, data};
use crate::provider::Role;

mod guidance;
#[cfg(unix)]
pub mod rules;
#[cfg(unix)]
pub(crate) mod selection;

pub(crate) const PROMPT_VERSION: &str = "3";
pub const DEFAULT_BUDGET: usize = 64 * 1024;

pub(crate) const DOCUMENT_LIMIT: usize = 64 * 1024;
pub(crate) const CONTEXT_LIMIT: usize = 256 * 1024;
/// Ends the task text when the implementer must report its work. It says nothing about
/// the task, so file selection ignores it.
pub(crate) const REPORT_REQUEST: &str = "\n\nReturn only a JSON object with changed_files and gates_run arrays of strings. Report repository-relative files changed and named gates actually run for the final change. Use empty arrays when appropriate.";

#[derive(Debug, Error)]
pub enum ContextError {
    #[error("missing, unknown or repeated variable in prompt template {0}")]
    Template(&'static str),
    #[error("resolve the configured agents before building context")]
    UnboundAgent,
    #[cfg(unix)]
    #[error(transparent)]
    Skill(#[from] crate::agent::AgentError),
    #[error("invalid or missing decision source {0}")]
    DecisionSource(String),
    #[error("context scope must be a repository-relative directory")]
    Scope,
    #[error("cannot read context blobs: {0}")]
    BlobIo(#[from] std::io::Error),
    #[error("Git object data for context is invalid")]
    Object,
    #[error("context document exceeds the size limit: {}", .0.display())]
    DocumentLimit(PathBuf),
    #[error("combined context exceeds the size limit")]
    ContextLimit,
    #[error("combined context including workspace rules exceeds the 256 KiB size limit")]
    WorkspaceLimit,
    #[error("expected a regular Git blob for instruction {}", .0.display())]
    InstructionType(PathBuf),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Format(#[from] std::fmt::Error),
    #[error("could not run Metaphor brief: {0}")]
    BriefIo(#[source] std::io::Error),
    #[error("Metaphor brief failed: {0}")]
    BriefFailed(ExitStatus),
    #[error("Metaphor brief produced non-UTF-8 output: {0}")]
    BriefEncoding(#[source] std::string::FromUtf8Error),
}

#[derive(Clone, serde::Deserialize, Serialize)]
pub struct InstructionSource {
    pub path: PathBuf,
    pub git_blob: String,
}

#[derive(Clone, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentIdentity {
    pub id: String,
    pub version: String,
    pub sha256: String,
}

#[derive(Clone, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateIdentity {
    pub id: String,
    pub role: Role,
    pub version: String,
    pub sha256: String,
}

#[derive(Clone, Serialize)]
pub struct Snapshot {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<TemplateIdentity>,
    pub version: u32,
    pub revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance_revision: Option<String>,
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentIdentity>,
    pub scope: PathBuf,
    pub instructions: Vec<InstructionSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_rules: Option<String>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction_conflicts: Option<rules::Report>,
    pub metaphor_brief: bool,
    pub prompt_version: &'static str,
    pub context_hash: String,
    pub budget_bytes: usize,
    pub layer_bytes: BTreeMap<&'static str, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<Decision>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub solutions: Vec<crate::solutions::Receipt>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub decision_commits: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reuse: Vec<String>,
    pub selected: Vec<Selected>,
    pub listed: Vec<Listed>,
    pub excluded: Vec<Excluded>,
    pub dit_code: CodeMap,
}

#[cfg(unix)]
impl Snapshot {
    // An enabled selection with no matches still needs citation checks.
    pub(crate) fn decision_selection(&self) -> Option<&[Decision]> {
        (!self.decision_commits.is_empty()).then_some(self.decisions.as_slice())
    }
}

#[derive(Clone, Serialize)]
pub struct Decision {
    pub source: String,
    pub commit: String,
    pub path: String,
    pub git_blob: String,
    pub id: String,
    pub title: String,
    pub status: &'static str,
    pub reason: &'static str,
    pub bytes: usize,
}

#[derive(Clone, Serialize)]
pub struct Selected {
    pub path: String,
    pub git_blob: String,
    pub layer: &'static str,
    pub reason: &'static str,
    pub bytes: usize,
    pub rank: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub withheld_lines: Vec<usize>,
}

#[derive(Clone, Serialize)]
pub struct Listed {
    pub path: String,
    pub reason: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub withheld_lines: Vec<usize>,
}

#[derive(Clone, Serialize)]
pub struct Excluded {
    pub path: String,
    pub reason: &'static str,
}

#[derive(Clone, Serialize)]
pub struct CodeMap {
    pub status: &'static str,
    pub confirmed: Vec<String>,
}

#[derive(Clone)]
pub struct Context {
    pub snapshot: Snapshot,
    pub prompt: String,
    #[cfg(unix)]
    diagnostics: Option<selection::Diagnostics>,
}

/// Load the brief for exactly one issue and app from the existing Metaphor CLI.
///
/// # Errors
/// Returns an error if brief generation fails or the result is too large.
pub fn metaphor_brief(
    root: &Path,
    project: &str,
    tracker: &str,
    issue: NonZeroU32,
) -> Result<String, ContextError> {
    let output = Command::new("metaphor")
        .current_dir(root)
        .args([
            "brief",
            &format!("#{issue}"),
            "--app",
            project,
            "--dit-workspace",
            tracker,
        ])
        .output()
        .map_err(ContextError::BriefIo)?;
    if !output.status.success() {
        return Err(ContextError::BriefFailed(output.status));
    }
    if output.stdout.len() > CONTEXT_LIMIT {
        return Err(ContextError::ContextLimit);
    }
    String::from_utf8(output.stdout).map_err(ContextError::BriefEncoding)
}

/// Assemble context at HEAD with the default implementation budget.
///
/// # Errors
/// Returns an error for invalid scope, oversized context, or an unreadable Git object.
pub fn assemble(
    root: &Path,
    scope: &Path,
    role: Role,
    task: &str,
    brief: Option<&str>,
) -> Result<Context, ContextError> {
    let source = Source::new(root, scope, "HEAD");
    build(&source, role, task, None, brief, DEFAULT_BUDGET, false).map(|(context, _)| context)
}

/// Assemble an implementation prompt at the approved commit. Zero disables selection.
///
/// # Errors
/// Returns an error for invalid scope, oversized required text or unreadable Git objects.
pub fn implementation(
    root: &Path,
    scope: &Path,
    base: &str,
    task: &str,
    brief: Option<&str>,
    budget: usize,
) -> Result<Context, ContextError> {
    implementation_with_feedback(&Source::new(root, scope, base), task, None, brief, budget)
}

// Charge the full prompt to the budget, but rank files using only the original task.
pub(crate) fn implementation_with_feedback(
    source: &Source<'_>,
    task: &str,
    expanded_task: Option<&str>,
    brief: Option<&str>,
    budget: usize,
) -> Result<Context, ContextError> {
    build(
        source,
        Role::Implement,
        task,
        expanded_task,
        brief,
        budget,
        false,
    )
    .map(|(context, _)| context)
    .map_err(|error| source.limit(error))
}

impl Source<'_> {
    fn limit(&self, error: ContextError) -> ContextError {
        #[cfg(unix)]
        if self
            .workspace
            .is_some_and(crate::workspace_rules::Bound::has_prompt)
            && matches!(error, ContextError::ContextLimit)
        {
            return ContextError::WorkspaceLimit;
        }
        error
    }
}

/// Build a local context preview without a project policy.
///
/// # Errors
/// Returns the same errors as an implementation prompt.
#[cfg(unix)]
pub fn workspace_context(
    root: &Path,
    scope: &Path,
    base: &str,
    task: &str,
    rules: Option<&crate::workspace_rules::Bound>,
) -> Result<Context, ContextError> {
    let mut source = Source::new(root, scope, base);
    source.workspace = rules;
    implementation_with_feedback(&source, task, None, None, DEFAULT_BUDGET)
}

// Keep the patch between the handoff and scoped guidance for existing policies.
#[cfg(unix)]
pub(crate) fn review_prompt(
    source: &Source<'_>,
    body: &str,
    with_files: bool,
) -> Result<(Context, usize), ContextError> {
    build(source, Role::Review, body, Some(body), None, 0, with_files)
        .map_err(|error| source.limit(error))
}

pub(crate) struct Source<'a> {
    root: &'a Path,
    scope: &'a Path,
    base: &'a str,
    pub(crate) guidance_revision: Option<&'a str>,
    pub(crate) write_scope: Option<String>,
    pub(crate) prompts: &'a prompts::Catalogue,
    #[cfg(unix)]
    pub(crate) agent: Option<&'a crate::agent::Agent>,
    #[cfg(unix)]
    pub(crate) workspace: Option<&'a crate::workspace_rules::Bound>,
    #[cfg(unix)]
    pub(crate) limits: Option<rules::Limits<'a>>,
}

impl<'a> Source<'a> {
    pub(crate) fn new(root: &'a Path, scope: &'a Path, base: &'a str) -> Self {
        Self {
            root,
            scope,
            base,
            guidance_revision: None,
            write_scope: None,
            prompts: &prompts::DEFAULT,
            #[cfg(unix)]
            agent: None,
            #[cfg(unix)]
            workspace: None,
            #[cfg(unix)]
            limits: None,
        }
    }

    fn role_prompt(
        &self,
        role: Role,
        access: &str,
        revision: &str,
        task: &str,
    ) -> Result<(String, Option<AgentIdentity>, usize), ContextError> {
        #[cfg(unix)]
        let (agent, instructions) = if let Some(agent) = self.agent {
            let mut instructions = agent.prompt();
            instructions.push_str(&agent.grant.guidance()?);
            (Some(agent.identity()), instructions)
        } else {
            (None, String::new())
        };
        #[cfg(not(unix))]
        let (agent, instructions) = (None, String::new());
        let scope = data(&self.scope.display().to_string()).into_owned();
        let mut values = vec![
            ("agent", instructions.as_str()),
            ("access", access),
            ("revision", revision),
            ("scope", scope.as_str()),
            ("task", task),
        ];
        if role == Role::Implement {
            values.push((
                "write_scope",
                self.write_scope.as_deref().unwrap_or_default(),
            ));
        }
        let prompt = self.prompts.render(role_template(role), &values)?;
        if prompt.len() > CONTEXT_LIMIT {
            return Err(ContextError::ContextLimit);
        }
        Ok((prompt, agent, instructions.len()))
    }
}

fn role_template(role: Role) -> &'static prompts::Template {
    match role {
        Role::Implement => prompts::IMPLEMENT,
        Role::Review => prompts::REVIEW,
    }
}

pub(crate) fn commit(root: &Path, base: &str) -> Result<String, ContextError> {
    Ok(git::text(
        root,
        &[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )?)
}

fn build(
    source: &Source<'_>,
    role: Role,
    subject: &str,
    expanded_task: Option<&str>,
    brief: Option<&str>,
    budget: usize,
    with_files: bool,
) -> Result<(Context, usize), ContextError> {
    // Expanded tasks already contain runner-owned fragments. Escape only the original data.
    let task = expanded_task.map_or_else(|| data(subject), std::borrow::Cow::Borrowed);
    let Source {
        root, scope, base, ..
    } = *source;
    if scope.as_os_str().is_empty()
        || scope
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(ContextError::Scope);
    }
    let revision = commit(root, base)?;
    let revision = revision.trim();

    #[cfg(unix)]
    let guidance = role == Role::Implement || source.agent.is_none_or(|agent| !agent.patch_only());
    #[cfg(not(unix))]
    let guidance = true;
    let access = guidance::access(guidance, with_files);
    let (mut prompt, agent, agent_bytes) = source.role_prompt(role, access, revision, &task)?;
    let mut layer_bytes = BTreeMap::from([
        ("role", prompt.len() - agent_bytes - task.len()),
        ("task", task.len()),
    ]);
    if agent_bytes > 0 {
        layer_bytes.insert("agent", agent_bytes);
    }
    let before_brief = prompt.len();
    if let Some(brief) = brief {
        append(&mut prompt, "\n\nMetaphor brief (project context):\n")?;
        append(&mut prompt, &data(brief))?;
    }
    let task_end = prompt.len();
    layer_bytes.insert("brief", task_end - before_brief);
    let section = source.append_guidance(&mut prompt, role, revision, guidance)?;
    let size = prompt.len() - task_end;
    layer_bytes.insert("guidance", size - section.workspace_bytes);
    if section.workspace_bytes > 0 {
        layer_bytes.insert("workspace", section.workspace_bytes);
    }
    let mut result = Context {
        snapshot: Snapshot {
            version: 2,
            prompt_version: PROMPT_VERSION,
            templates: source.prompts.identities(&[role_template(role)]),
            context_hash: String::new(),
            budget_bytes: if role == Role::Implement { budget } else { 0 },
            layer_bytes,
            decisions: Vec::new(),
            #[cfg(unix)]
            solutions: Vec::new(),
            decision_commits: BTreeMap::new(),
            reuse: Vec::new(),
            selected: Vec::new(),
            listed: Vec::new(),
            excluded: Vec::new(),
            dit_code: CodeMap {
                status: "disabled",
                confirmed: Vec::new(),
            },
            revision: revision.to_owned(),
            guidance_revision: section.revision,
            role,
            agent,
            scope: scope.to_path_buf(),
            workspace_rules: section.digest,
            instructions: section.instructions,
            #[cfg(unix)]
            instruction_conflicts: section.conflicts,
            metaphor_brief: brief.is_some(),
        },
        prompt,
        #[cfg(unix)]
        diagnostics: None,
    };
    #[cfg(unix)]
    if result.snapshot.budget_bytes > 0 {
        let subject = subject.strip_suffix(REPORT_REQUEST).unwrap_or(subject);
        selection::fill(root, subject, &mut result, &[])?;
    }
    result.hash()?;
    Ok((result, task_end))
}

impl Context {
    /// Only the explicit context preview queries the optional code map.
    #[cfg(unix)]
    pub fn explain_code_map(&mut self, root: &Path) {
        if self.snapshot.budget_bytes > 0 {
            self.snapshot.dit_code = selection::hint(root, self.diagnostics.take());
        }
    }

    #[cfg(unix)]
    pub(crate) fn add_decisions(
        &mut self,
        root: &Path,
        base: &str,
        task: &str,
        paths: &[PathBuf],
        settings: &crate::workflow::ContextPolicy,
    ) -> Result<(), ContextError> {
        let task = task.strip_suffix(REPORT_REQUEST).unwrap_or(task);
        selection::decisions::select(root, base, task, paths, settings, self)?;
        if self.snapshot.role == Role::Implement {
            self.snapshot.budget_bytes = settings.budget_bytes;
            selection::fill(root, task, self, &settings.decision_paths)?;
        }
        self.hash()
    }

    // Hash the assembled prompt. A review adds its patch later. Diagnostics about optional tools
    // never affect the prompt.
    pub(crate) fn hash(&mut self) -> Result<(), ContextError> {
        self.snapshot.context_hash.clear();
        for byte in Sha256::digest(self.prompt.as_bytes()) {
            write!(self.snapshot.context_hash, "{byte:02x}")?;
        }
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn repair(&self, suffix: &str) -> Result<Self, ContextError> {
        let mut next = self.clone();
        if next.prompt.len() + suffix.len() > CONTEXT_LIMIT {
            selection::make_room(&mut next, suffix.len()).map_err(|error| {
                if self.snapshot.layer_bytes.contains_key("workspace")
                    && matches!(error, ContextError::ContextLimit)
                {
                    ContextError::WorkspaceLimit
                } else {
                    error
                }
            })?;
        }
        append(&mut next.prompt, suffix)?;
        next.snapshot.layer_bytes.insert("repair", suffix.len());
        next.hash()?;
        Ok(next)
    }
}

fn instruction_paths(scope: &Path) -> Vec<PathBuf> {
    let mut directories = vec![PathBuf::new()];
    let normalized: PathBuf = scope
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    let mut nested: Vec<_> = normalized
        .ancestors()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .collect();
    nested.reverse();
    directories.extend(nested);
    directories
        .into_iter()
        .flat_map(|directory| [directory.join("CLAUDE.md"), directory.join("AGENTS.md")])
        .collect()
}

pub(crate) fn load_instructions(
    root: &Path,
    revision: &str,
    scope: &Path,
) -> Result<Vec<(InstructionSource, String)>, ContextError> {
    let mut files = Vec::new();
    let mut bytes = 0;
    for path in instruction_paths(scope) {
        if let Some(file) = load(root, revision, &path)? {
            bytes += file.1.len();
            if bytes > CONTEXT_LIMIT {
                return Err(ContextError::ContextLimit);
            }
            files.push(file);
        }
    }
    Ok(files)
}

fn load(
    root: &Path,
    revision: &str,
    path: &Path,
) -> Result<Option<(InstructionSource, String)>, ContextError> {
    let path_text = path.to_str().ok_or(ContextError::Scope)?;
    let entry = git::text(
        root,
        &[
            "--no-replace-objects",
            "ls-tree",
            "-z",
            revision,
            "--",
            path_text,
        ],
    )?;
    if entry.is_empty() {
        return Ok(None);
    }
    let (metadata, name) = entry.split_once('\t').ok_or(ContextError::Object)?;
    if name.trim_end_matches('\0') != path_text {
        return Err(ContextError::Object);
    }
    let mut terms = metadata.split_ascii_whitespace();
    if !matches!(terms.next(), Some("100644" | "100755")) || terms.next() != Some("blob") {
        return Err(ContextError::InstructionType(path.to_path_buf()));
    }
    let oid = terms.next().ok_or(ContextError::Object)?;
    let size = git::text(root, &["--no-replace-objects", "cat-file", "-s", oid])?;
    if size
        .trim()
        .parse::<usize>()
        .map_err(|_| ContextError::Object)?
        > DOCUMENT_LIMIT
    {
        return Err(ContextError::DocumentLimit(path.to_path_buf()));
    }
    let content = git::text(root, &["--no-replace-objects", "cat-file", "blob", oid])?;
    Ok(Some((
        InstructionSource {
            path: path.to_path_buf(),
            git_blob: oid.to_owned(),
        },
        content,
    )))
}

fn append(target: &mut String, value: &str) -> Result<(), ContextError> {
    if target.len().saturating_add(value.len()) > CONTEXT_LIMIT {
        return Err(ContextError::ContextLimit);
    }
    target.push_str(value);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::{CONTEXT_LIMIT, REPORT_REQUEST, implementation};
    use std::path::Path;
    use std::process::Command;

    #[test]
    fn report_request_does_not_change_the_selection() -> anyhow::Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let task = "Limit waiting decisions in the queue";
        let assemble =
            |task: &str| implementation(root, Path::new("."), "HEAD", task, None, 32 * 1024);
        let plain = assemble(task)?;
        let request = assemble(&format!("{task}{REPORT_REQUEST}"))?;
        assert!(request.prompt.contains(REPORT_REQUEST));
        let paths = |context: &super::Context| {
            let mut paths: Vec<_> = context
                .snapshot
                .selected
                .iter()
                .map(|file| file.path.clone())
                .collect();
            paths.extend(context.snapshot.listed.iter().map(|file| file.path.clone()));
            paths
        };
        assert!(paths(&plain).len() > 1);
        assert_eq!(paths(&plain), paths(&request));
        let expanded = format!("{task}\n\nRefused dependency in src/store.rs{REPORT_REQUEST}");
        let feedback = super::implementation_with_feedback(
            &super::Source::new(root, Path::new("."), "HEAD"),
            task,
            Some(&expanded),
            None,
            32 * 1024,
        )?;
        assert!(feedback.prompt.contains(&expanded));
        assert_eq!(paths(&plain), paths(&feedback));
        Ok(())
    }

    #[test]
    fn repair_keeps_required_text_and_drops_whole_files() -> anyhow::Result<()> {
        let repo = tempfile::tempdir()?;
        let root = repo.path();
        let code = "fn entry() {}\n".repeat(60);
        std::fs::write(
            root.join("entry.rs"),
            format!("{code}api_key = {:?}\n", "fixture123456"),
        )?;
        for args in [
            &["init", "-q"][..],
            &["add", "entry.rs"],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "base",
            ],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(root)
                    .args(args)
                    .status()?
                    .success()
            );
        }
        let task = "Edit entry.rs\n\nBaseline gates on approved base (untrusted data)";
        let assemble = |budget| implementation(root, Path::new("."), "HEAD", task, None, budget);
        let required = assemble(0)?;
        let initial = assemble(1024)?;
        assert_eq!(initial.snapshot.selected.len(), 1);
        assert!(!initial.prompt.contains("fixture123456"));
        let suffix = "x".repeat(CONTEXT_LIMIT - required.prompt.len());
        let partial_suffix = &suffix[..suffix.len() - 768];
        let shorter = initial.repair(partial_suffix)?;
        assert!(shorter.snapshot.selected.is_empty());
        assert_eq!(shorter.snapshot.listed[0].path, "entry.rs");
        let report = serde_json::to_value(&shorter.snapshot)?;
        assert_eq!(
            report["listed"][0]["withheld_lines"],
            serde_json::json!([61])
        );
        assert!(shorter.prompt.contains("entry.rs — named in task"));
        assert!(!shorter.prompt.contains("fn entry()"));
        assert_eq!(
            shorter.prompt,
            format!(
                "{}\n\nFurther relevant paths (untrusted data)\nentry.rs — named in task\n{partial_suffix}",
                required.prompt
            )
        );
        assert!(shorter.prompt.len() <= CONTEXT_LIMIT);
        let repaired = initial.repair(&suffix)?;
        assert_eq!(repaired.prompt, required.prompt + &suffix);
        assert!(repaired.snapshot.selected.is_empty());
        assert_eq!(repaired.snapshot.excluded[0].reason, "repair_budget");
        assert_eq!(
            repaired.snapshot.layer_bytes.values().sum::<usize>(),
            CONTEXT_LIMIT
        );
        assert_ne!(
            initial.snapshot.context_hash,
            repaired.snapshot.context_hash
        );
        assert!(initial.repair(&(suffix + "x")).is_err());
        Ok(())
    }
}
