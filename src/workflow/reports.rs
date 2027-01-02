//! Local reports never enter the implementation, publication or approval pipeline.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rusqlite::params;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    Adapter, AttemptOptions, Dispatch, DitError, Findings, Inputs, MAX_INPUT_BYTES, Policy,
    PolicyDocument, Request, ReviewReady, Revision, RunId, RunStatus, Scanner, Store, StoreError,
    Tracker, WorkflowError, WorkflowError::InvalidReport, digest, safety, write_private,
};
use crate::{context::ContextError, git, secret_scan::sensitive_path};

mod architecture;
mod owner;
mod product;
mod prompt;
pub(super) mod rewrite;
pub(super) use product::Product;
mod security;
#[cfg(test)]
use crate::provider::Role;
#[cfg(test)]
use owner::follow;
#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Architecture {
    documents: Vec<String>,
    template: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Security {
    revision: Revision,
    folders: Vec<String>,
    checks: Vec<String>,
}

fn safe_path(name: &str) -> bool {
    !name.trim().is_empty()
        && !name.chars().any(char::is_control)
        && name.len() <= 512
        && !name.contains('\\')
        && !name.split('/').any(|part| matches!(part, "" | "." | ".."))
        && !sensitive_path(Path::new(name))
}

fn paths(names: &[String]) -> bool {
    (1..=64).contains(&names.len())
        && names.iter().all(|s| safe_path(s))
        && names.iter().collect::<BTreeSet<_>>().len() == names.len()
}

impl PolicyDocument {
    pub(super) fn is_report(&self) -> bool {
        self.architecture.is_some()
            || self.security.is_some()
            || self.product.is_some()
            || self.rewrite.is_some()
    }

    pub(super) fn valid_report(&self, id: &str) -> bool {
        if !self.chaos.is_empty()
            || !self.write_paths.is_empty()
            || self.integration.is_some()
            || self.planning.is_some()
            || self.bugfix.is_some()
            || self.refactor.is_some()
            || self.remediation.enabled()
            || self.remediation.settle_calls > 0
            || !self.secret_exceptions.is_empty()
            || self.metaphor_done
            || self.dependency_review.is_some()
            || self.migrations.is_some()
            || self.browser.is_some()
            || self.slot.is_some()
            || self.hidden_scenarios.is_some()
            || self.agents.implement.is_some()
            || self.agents.review.is_some()
            || self.extensions.is_some()
            || self.review.require_criteria
            || self.review.mode == super::ReviewMode::Context
            || self.change_size.is_some()
            || self.questions.is_some()
            || self.explanation.is_some()
            || self.context.is_some()
            || self.parallel.enabled()
            || self.attempts != 1
        {
            return false;
        }
        if let Some(scope) = &self.rewrite {
            return id == "rewrite.v1"
                && self.architecture.is_none()
                && self.security.is_none()
                && self.product.is_none()
                && self.gates.is_empty()
                && paths(&scope.files);
        }
        if let Some(product) = &self.product {
            return id == "product.v1"
                && self.architecture.is_none()
                && self.security.is_none()
                && !self.gates.is_empty()
                && product.valid();
        }
        match (id, &self.architecture, &self.security) {
            ("architecture.v1", Some(a), None) => {
                paths(&a.documents)
                    && safe_path(&a.template)
                    && !a.documents.contains(&a.template)
                    && self.gates.is_empty()
            }
            ("security.v1", None, Some(s)) => {
                paths(&s.folders)
                    && !s.checks.is_empty()
                    && self
                        .gates
                        .iter()
                        .map(super::Gate::name)
                        .eq(s.checks.iter().map(String::as_str))
                    && self.gates.iter().all(|g| {
                        matches!(g.operation, crate::gates::Operation::Native { .. })
                            && g.baseline.is_none()
                            && g.resources().is_empty()
                            && !g.reusable()
                            && g.environment_variables().names().is_empty()
                            // The private run path does not forward these variables.
                            && g.allow_sensitive().is_empty()
                    })
            }
            _ => false,
        }
    }
}

impl Policy {
    #[must_use]
    pub fn is_report(&self) -> bool {
        self.document.is_report()
    }
}

type Files = BTreeMap<String, String>;

fn unchanged(source: &Path, base: &Revision) -> Result<(), WorkflowError> {
    let read = |args: &[&str]| git::text(source, args).map_err(ContextError::from);
    if read(&[
        "--no-replace-objects",
        "rev-parse",
        "--verify",
        "HEAD^{commit}",
    ])?
    .trim()
        != base.as_str()
        || !read(&[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=all",
        ])?
        .is_empty()
    {
        return Err(WorkflowError::Base);
    }
    Ok(())
}

pub(super) const ARCHITECTURE_PAIR: [&str; 2] = ["lead-architect", "architecture-critic"];
pub(super) const SECURITY_PAIR: [&str; 2] = ["security-engineer", "finding-critic"];
pub(super) const PRODUCT_PAIR: [&str; 2] = ["product-analyst", "domain-expert"];

struct Session<'a> {
    store: &'a Store,
    run: RunId,
    source: &'a Path,
    revision: &'a Revision,
    policy: &'a Policy,
    cancel: &'a AtomicBool,
}

impl Session<'_> {
    fn collect(&self) -> Result<Files, WorkflowError> {
        let state = self.store.state_dir()?;
        if state
            .canonicalize()?
            .starts_with(self.source.canonicalize()?)
        {
            return Err(InvalidReport);
        }
        unchanged(self.source, self.revision)?;
        self.policy
            .report_files(self.source, self.revision, state, self.cancel)
    }

    fn ask<T: DeserializeOwned + Serialize>(
        &self,
        adapter: &mut impl Adapter,
        agent: &str,
        spec: &'static crate::prompts::Template,
        data: &Value,
    ) -> Result<(T, i64), WorkflowError> {
        let agents = crate::agent::Catalogue::load(&[])?;
        let agent = agents.get(agent)?;
        let prompts = &self.policy.document.prompts;
        let role = spec.role;
        let prompt = prompt::compile(self.policy, spec, agent, self.revision.as_str(), data)?;
        if prompt.len() > MAX_INPUT_BYTES {
            return Err(self.policy.prompt_limit());
        }
        let state = self.store.state_dir()?;
        self.policy.scanner(state).check("report prompt", &prompt)?;
        let empty = tempfile::tempdir_in(state)?;
        adapter.require_report(true);
        let result = if adapter.provider().is_some()
            && (adapter.permission_profile(false) != "tools-disabled"
                || adapter.provider_id() != self.policy.provider_id(role))
        {
            Err(InvalidReport)
        } else {
            adapter.check_report_limit(self.store, self.run, self.policy.model(role), role)?;
            self.store
                .execute_round(
                    self.run,
                    adapter,
                    &Request {
                        role,
                        checkout: empty.path(),
                        prompt: &prompt,
                    },
                    Duration::from_secs(agent.timeout(self.policy.document.timeout_seconds)),
                    self.cancel,
                    AttemptOptions {
                        project: self.source,
                        selection: self.policy.model(role),
                        agent: Some(agent),
                        templates: prompts.identities(&[spec]),
                        round: None,
                        kind: crate::store::AttemptKind::Report,
                        review_pass: None,
                        verify_claim: &|| Ok(()),
                    },
                )
                .map_err(WorkflowError::from)
        };
        adapter.require_report(false);
        let attempt = result?;
        if fs::read_dir(empty.path())?.next().is_some() {
            return Err(InvalidReport);
        }
        let text = attempt.output();
        let scanner = Scanner::new(state, &[]);
        if text.len() > 32 * 1024 || !text.starts_with('{') || text.chars().any(char::is_control) {
            return Err(InvalidReport);
        }
        scanner.check("report output", text)?;
        let value: Value = serde_json::from_str(text).map_err(|_| InvalidReport)?;
        check_strings(&value, scanner)?;
        let result: T = serde_json::from_str(text).map_err(|_| InvalidReport)?;
        // Structs also deserialize from positional arrays. Require named fields.
        if serde_json::to_value(&result)? != value {
            return Err(InvalidReport);
        }
        Ok((result, attempt.id))
    }
}

fn check_strings(value: &Value, scanner: Scanner<'_>) -> Result<(), WorkflowError> {
    check_field(value, scanner, "")
}

fn check_field(value: &Value, scanner: Scanner<'_>, key: &str) -> Result<(), WorkflowError> {
    match value {
        Value::String(s) => {
            // Blank paths are refused per item after scanning the entire reply.
            if (s.trim().is_empty() && !matches!(key, "attack_path" | "file"))
                || s.len() > 2048
                || s.chars().any(char::is_control)
            {
                return Err(InvalidReport);
            }
            scanner.check("report field", s)?;
        }
        Value::Array(items) => {
            for item in items {
                check_strings(item, scanner)?;
            }
        }
        Value::Object(fields) => {
            for (name, item) in fields {
                check_field(item, scanner, name)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn location_error(files: &Files, file: &str, line: i64) -> Option<&'static str> {
    let Some(text) = files.get(file) else {
        return Some("file outside the supplied scope");
    };
    let index = usize::try_from(line).ok().and_then(|n| n.checked_sub(1));
    if index.and_then(|i| text.lines().nth(i)).is_none() {
        return Some("line missing at this revision");
    }
    None
}

pub(super) fn dispatch(
    store: &Store,
    tracker: &Tracker<'_>,
    input: &Inputs<'_>,
    (author, critic): (&mut impl Adapter, &mut impl Adapter),
    cancel: &AtomicBool,
    dispatch: Dispatch,
) -> Result<ReviewReady, WorkflowError> {
    let run = input.run;
    if matches!(dispatch, Dispatch::Resume(_)) {
        return Err(WorkflowError::AlreadyStarted);
    }
    let event = if matches!(dispatch, Dispatch::Direct | Dispatch::Queue) {
        super::resume::lifted::dispatch(store, input)?.2
    } else {
        None
    };
    store.ensure_resources_released(run)?;
    if dispatch == Dispatch::Direct {
        store.require_direct_run(run)?;
    }
    let issue = store.run(run)?.task.issue();
    if let Tracker::Shared(shared) = tracker {
        shared.refresh()?;
    }
    let binding = store.issue_binding(run)?;
    let ready = tracker.ready_issue(issue, binding.as_deref(), None)?;
    let providers = [author.availability(), critic.availability()];
    if dispatch == Dispatch::Queue {
        if store.dispatch_queued_for(run, providers)? != ready.issue_id() {
            return Err(DitError::IssueIdentity.into());
        }
    } else {
        store.check_account_limits(providers, &store.run_limits(run).map_err(StoreError::from)?)?;
    }
    store.bind_issue(run, ready.issue_id())?;
    store.ensure_current(run)?;
    let _watch = crate::supervisor::watch_run(store, run, cancel)?;
    if let Some(entry) = event {
        crate::history::append(&store.connection, &entry).map_err(StoreError::from)?;
    }
    let result = generate(store, input, author, critic, cancel, tracker);
    if let Err(failure @ WorkflowError::Store(error @ StoreError::Paused { provider, .. })) =
        &result
    {
        store.hold_for_provider(run, provider, &error.to_string())?;
        store.stop_workflow(input, RunStatus::GateHeld, failure)?;
    } else if let Err(error) = &result {
        store.stop_workflow(
            input,
            if error.unconfirmed_stop() {
                RunStatus::Interrupted
            } else if error.cancelled() {
                RunStatus::Cancelled
            } else {
                RunStatus::Failed
            },
            error,
        )?;
    }
    result
}

fn generate(
    store: &Store,
    input: &Inputs<'_>,
    author: &mut impl Adapter,
    critic: &mut impl Adapter,
    cancel: &AtomicBool,
    search: &dyn crate::dit::Search,
) -> Result<ReviewReady, WorkflowError> {
    let run = input.run;
    let policy = input.policy;
    let source = input.source;
    let revision = input.expected_base;
    let session = Session {
        store,
        run,
        source,
        revision,
        policy,
        cancel,
    };
    if input.brief.is_some()
        || policy.project_path.is_some()
        || policy
            .document
            .security
            .as_ref()
            .is_some_and(|s| &s.revision != revision)
        || input.state_dir.canonicalize()? != store.state_dir()?.canonicalize()?
    {
        return Err(InvalidReport);
    }
    Scanner::new(input.state_dir, &[]).check("report task", input.task)?;
    store.set_status(run, RunStatus::Checking)?;
    let mut files = session.collect()?;
    let result = if let Some(settings) = &policy.document.architecture {
        let template = files.remove(&settings.template).ok_or(InvalidReport)?;
        architecture::review(&session, &files, input.task, &template, author, critic)
    } else if policy.document.rewrite.is_some() {
        store.set_status(run, RunStatus::Reviewing)?;
        rewrite::start(&session, &files, input.task, author, critic)
    } else if policy.document.product.is_some() {
        store.set_status(run, RunStatus::Reviewing)?;
        product::start(&session, &files, input.task, author, critic, search)
    } else {
        security::audit(&session, &files, input, author, critic)
    };
    unchanged(source, revision)?;
    let (mut report, draft) = result?;
    record_inputs(&mut report, policy, revision);
    let state = store.state_dir()?;
    if let Some(draft) = draft {
        let name = format!("report-{}.md", run.get());
        write_private(&state.join(&name), draft.as_bytes())?;
        report["draft"] = json!(name);
    }
    if policy.document.product.is_some() || policy.document.rewrite.is_some() {
        product::seal(&mut report)?;
    }
    let handoff = state.join(format!("report-{}.json", run.get()));
    super::write_record(&handoff, &report)?;
    safety::check()?;
    let tx = store
        .connection
        .unchecked_transaction()
        .map_err(StoreError::from)?;
    store.ensure_current(run)?;
    if cancel.load(Ordering::Relaxed) || store.close_cancellation(run)? {
        return Err(WorkflowError::Cancelled);
    }
    tx.execute(
        "INSERT INTO local_reports(run_id,source,document) VALUES(?1,?2,?3)",
        params![
            run.get(),
            source.canonicalize()?.to_str().ok_or(InvalidReport)?,
            report.to_string()
        ],
    )
    .map_err(StoreError::from)?;
    store.set_status(run, RunStatus::ReportReady)?;
    tx.commit().map_err(StoreError::from)?;
    Ok(ReviewReady {
        run,
        tested: revision.clone(),
        worktree: source.to_owned(),
        handoff,
        review: Findings {
            dismissed: Vec::new(),
            owner_choices: std::collections::BTreeMap::new(),
            same_adapter_review: None,
            summary: format!("Local report ready. Use run report show {}", run.get()),
            findings: Vec::new(),
            blocking_findings: None,
            criteria: BTreeMap::new(),
        },
        draft_decision_for_owner: None,
        health: None,
        measurement: None,
    })
}

fn record_inputs(report: &mut Value, policy: &Policy, revision: &Revision) {
    if let Some(rules) = &policy.workspace_rules {
        report["workspace_rules"] = json!(rules);
    }
    report["revision"] = json!(revision);
    report["policy"] = json!(policy.digest);
    report["workflow"] = json!(policy.flow.sha256);
    report["issues"] = json!({});
    let templates = policy
        .document
        .prompts
        .identities(crate::prompts::templates(policy.document.uses_rewrite()));
    if !templates.is_empty() {
        report["templates"] = json!(templates);
    }
}
