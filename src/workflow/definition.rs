//! A workflow can select existing operations, never supply a command or a prompt.
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Policy, PolicyDocument, WorkflowError, digest};
use crate::provider::Role;

mod snapshot;
pub use snapshot::Snapshot;
mod validate;

pub const DEFAULT: &str = "feature.v1";
const PIN_ERROR: &str = "workflow version or SHA-256 does not match the operator configuration";
const SHIPPED: &[&str] = &[
    include_str!("../../workflows/architecture.v1.json"),
    include_str!("../../workflows/security.v1.json"),
    include_str!("../../workflows/product.v1.json"),
    include_str!("../../workflows/rewrite.v1.json"),
    include_str!("../../workflows/feature.v1.json"),
    include_str!("../../workflows/bugfix.v1.json"),
    include_str!("../../workflows/refactor.v1.json"),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub path: PathBuf,
    version: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    id: String,
    version: String,
    inputs: Inputs,
    steps: Vec<Step>,
    #[serde(default)]
    limits: Limits,
    outputs: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    task: Value,
    base: Value,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    timeout_seconds: Option<u64>,
    attempts: Option<u8>,
    gate_attempts: Option<u8>,
    review_rounds: Option<u8>,
    settle_calls: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    id: String,
    kind: Kind,
    after: Vec<String>,
    agent: Option<String>,
    gate: Option<String>,
    #[serde(default)]
    when: When,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Collect,
    Proposal,
    Critique,
    Audit,
    Disprove,
    Report,
    Plan,
    Reproduce,
    Describe,
    Compare,
    Implement,
    Prove,
    Gates,
    Review,
    Tracker,
    Approval,
    Integrate,
}

#[derive(Default, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum When {
    #[default]
    Always,
    Planning,
    Integration,
}

#[derive(Serialize)]
struct Problem {
    step: String,
    reason: String,
}

impl Problem {
    fn new(step: &str, reason: impl Into<String>) -> Self {
        Self {
            step: step.into(),
            reason: reason.into(),
        }
    }
}

fn invalid(file: &File, errors: &[Problem]) -> WorkflowError {
    report(file.show(), errors)
}

fn report(workflow: Value, errors: &[Problem]) -> WorkflowError {
    let message = errors
        .iter()
        .map(|e| format!("{}: {}", e.step, e.reason))
        .collect::<Vec<_>>()
        .join(", ");
    let mut details = json!({"errors":errors});
    details["workflow"] = workflow;
    WorkflowError::Definition(message, Box::new(details))
}

pub struct File {
    text: String,
    value: Value,
    sha256: String,
    path: Option<PathBuf>,
}

impl File {
    fn parse(
        text: String,
        path: Option<PathBuf>,
        pin: Option<&str>,
    ) -> Result<Self, WorkflowError> {
        if text.len() > crate::context::DOCUMENT_LIMIT || text.contains('\0') {
            return Err(WorkflowError::WorkflowFile);
        }
        let sha256 = digest(text.as_bytes());
        if pin.is_some_and(|expected| expected != sha256) {
            return Err(WorkflowError::Catalogue(PIN_ERROR));
        }
        crate::secret_scan::Scanner::default().check("workflow", &text)?;
        let value: Value = serde_json::from_str(&text).map_err(|err| {
            report(
                json!({"sha256":sha256}),
                &[Problem::new("workflow", err.to_string())],
            )
        })?;
        crate::secret_scan::Scanner::default().check("workflow", &value.to_string())?;
        Ok(Self {
            text,
            value,
            sha256,
            path,
        })
    }

    fn read(path: &Path, pin: Option<&str>) -> Result<Self, WorkflowError> {
        let bytes = crate::agent::read(path).map_err(|_| WorkflowError::WorkflowFile)?;
        let text = String::from_utf8(bytes).map_err(|_| WorkflowError::WorkflowFile)?;
        Self::parse(text, Some(path.canonicalize()?), pin)
    }

    fn document(&self) -> Result<Document, WorkflowError> {
        // Serde also accepts positional arrays for structs. Only accept named fields.
        let v = &self.value;
        let mut errors = Vec::new();
        if !v.is_object()
            || !v["inputs"].is_object()
            || v.get("limits").is_some_and(|l| !l.is_object())
        {
            errors.push(Problem::new(
                "workflow",
                "expected a JSON object with named inputs and limits",
            ));
        }
        if let Some(steps) = v["steps"].as_array() {
            for step in steps {
                let id = step["id"].as_str().unwrap_or("workflow");
                if !step.is_object() {
                    errors.push(Problem::new(id, "expected a step object"));
                } else if !step["kind"].is_string()
                    || step.get("when").is_some_and(|v| !v.is_string())
                {
                    errors.push(Problem::new(id, "kind and when must be strings"));
                } else if let Err(error) = Step::deserialize(step) {
                    errors.push(Problem::new(id, error.to_string()));
                }
            }
        }
        if !errors.is_empty() {
            return Err(invalid(self, &errors));
        }
        // Parse the original bytes so duplicate fields are rejected too.
        serde_json::from_str(&self.text)
            .map_err(|error| invalid(self, &[Problem::new("workflow", error.to_string())]))
    }

    /// The original bytes, including whitespace and the final line ending.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn summary(&self) -> Value {
        json!({"id":self.value["id"], "version":self.value["version"], "sha256":self.sha256})
    }

    #[must_use]
    pub fn show(&self) -> Value {
        let mut result = self.summary();
        result["definition"] = self.value.clone();
        result
    }
}

pub struct Catalogue(BTreeMap<String, File>);

impl Catalogue {
    /// # Errors
    /// Refuses unpinned imports, files from a checkout and duplicate IDs.
    pub fn load(imports: &[Import]) -> Result<Self, WorkflowError> {
        let mut files = BTreeMap::new();
        for item in SHIPPED
            .iter()
            .map(|text| File::parse((*text).into(), None, None))
            .chain(imports.iter().map(Import::load))
        {
            let file = item?;
            let Some(id) = file.value["id"].as_str() else {
                return Err(invalid(&file, &[Problem::new("workflow", "missing ID")]));
            };
            if files.insert(id.to_owned(), file).is_some() {
                return Err(WorkflowError::Catalogue("duplicate workflow ID"));
            }
        }
        Ok(Self(files))
    }

    pub fn files(&self) -> impl Iterator<Item = &File> {
        self.0.values()
    }

    /// Check all definitions. Only the selected built-in workflow needs to
    /// accept the policy. As before, validate operator imports against it too.
    ///
    /// # Errors
    /// Returns the first invalid definition, policy or provider assignment.
    pub fn check(
        &self,
        policy: Option<&[u8]>,
        registry: &crate::registry::Registry,
        agents: &[crate::agent::Import],
    ) -> Result<Vec<Value>, WorkflowError> {
        let document = policy.map(Policy::parse_policy).transpose()?;
        let selected = document
            .as_ref()
            .and_then(|p| p.workflow.as_deref())
            .unwrap_or(DEFAULT);
        self.get(selected)?;
        self.0
            .iter()
            .map(|(id, file)| {
                let applicable = policy.filter(|_| id == selected || file.path.is_some());
                file.check(applicable, registry, agents)
            })
            .collect()
    }

    /// # Errors
    /// Returns an error if the operator has no such workflow.
    pub fn get(&self, id: &str) -> Result<&File, WorkflowError> {
        self.0
            .get(id)
            .ok_or(WorkflowError::Catalogue("unknown workflow ID"))
    }
}

impl Import {
    fn load(&self) -> Result<File, WorkflowError> {
        let path = self.path.canonicalize()?;
        if path.metadata()?.nlink() != 1
            || path
                .ancestors()
                .skip(1)
                .any(|parent| parent.join(".git").try_exists().unwrap_or(true))
        {
            return Err(WorkflowError::Catalogue(
                "workflow must be outside repositories",
            ));
        }
        let file = File::read(&path, Some(&self.sha256))?;
        if file.value["version"] != self.version {
            return Err(WorkflowError::Catalogue(PIN_ERROR));
        }
        Ok(file)
    }
}

pub(crate) struct Operation {
    pub id: String,
    pub kind: Kind,
    pub gates: Vec<usize>,
    pub remaining: bool,
}

pub(crate) struct Program {
    pub steps: Vec<Operation>,
    pub text: String,
    pub sha256: String,
    pub identity: Option<Value>,
    path: Option<PathBuf>,
}

impl Program {
    pub(super) fn agent_errors(
        &self,
        errors: Vec<(Role, crate::agent::AgentError)>,
    ) -> WorkflowError {
        let issues: Vec<_> = errors
            .into_iter()
            .map(|(role, error)| {
                let kind = match role {
                    Role::Implement => Kind::Implement,
                    Role::Review => Kind::Review,
                };
                let step = self
                    .steps
                    .iter()
                    .find(|s| s.kind == kind)
                    .map_or(role.as_str(), |s| s.id.as_str());
                Problem::new(step, error.to_string())
            })
            .collect();
        report(self.identity.clone().unwrap_or_default(), &issues)
    }

    pub(super) fn outside(&self, root: &Path) -> Result<(), WorkflowError> {
        if let Some(path) = &self.path
            && path.starts_with(root.canonicalize()?)
        {
            return Err(WorkflowError::Catalogue(
                "workflow must be outside the source repository",
            ));
        }
        Ok(())
    }

    pub(super) fn resolve(
        policy: &mut PolicyDocument,
        imports: &[Import],
    ) -> Result<Self, WorkflowError> {
        let catalogue = Catalogue::load(if policy.workflow.is_some() {
            imports
        } else {
            &[]
        })?;
        let file = catalogue.get(policy.workflow.as_deref().unwrap_or(DEFAULT))?;
        Self::compile(file, policy)
    }

    fn compile(file: &File, policy: &mut PolicyDocument) -> Result<Self, WorkflowError> {
        let doc = file.document()?;
        let errors = doc.validate(Some(policy));
        if !errors.is_empty() {
            return Err(invalid(file, &errors));
        }
        let limits = doc.limits;
        policy.timeout_seconds = limits.timeout_seconds.unwrap_or(policy.timeout_seconds);
        policy.attempts = if policy.bugfix.is_some() || policy.refactor.is_some() {
            1
        } else {
            limits.attempts.unwrap_or(policy.attempts)
        };
        let repair = &mut policy.remediation;
        repair.gate_attempts = limits.gate_attempts.unwrap_or(repair.gate_attempts);
        repair.review_rounds = limits.review_rounds.unwrap_or(repair.review_rounds);
        repair.settle_calls = limits.settle_calls.unwrap_or(repair.settle_calls);
        let mut claimed = BTreeSet::new();
        let mut steps = Vec::new();
        for step in doc.steps {
            match step.when {
                When::Planning if policy.planning.is_none() => continue,
                When::Integration if policy.integration.is_none() => continue,
                _ => {}
            }
            let mut gates = Vec::new();
            if step.kind == Kind::Prove {
                let settings = policy.bugfix.as_ref().ok_or(WorkflowError::Policy)?;
                let index = settings.index(policy).ok_or(WorkflowError::Policy)?;
                claimed.insert(index);
                gates.push(index);
            } else if matches!(step.kind, Kind::Describe | Kind::Compare) {
                let settings = policy.refactor.as_ref().ok_or(WorkflowError::Policy)?;
                gates = settings.indices(policy);
                claimed.extend(&gates);
            } else if step.kind == Kind::Gates {
                for (index, gate) in policy.gates.iter().enumerate() {
                    if step.gate.as_deref().is_none_or(|name| name == gate.name())
                        && claimed.insert(index)
                    {
                        gates.push(index);
                    }
                }
            }
            if step.kind == Kind::Plan {
                policy.planning.get_or_insert_default();
            }
            if let Some(agent) = step.agent {
                match step.kind {
                    Kind::Implement => policy.agents.implement = Some(agent),
                    Kind::Review => {
                        policy.agents.review = Some(agent);
                        policy.agents.review_step = Some(step.id.clone());
                    }
                    _ => return Err(WorkflowError::Policy),
                }
            }
            steps.push(Operation {
                id: step.id,
                kind: step.kind,
                gates,
                remaining: step.gate.is_none(),
            });
        }
        Ok(Self {
            steps,
            text: file.text.clone(),
            sha256: file.sha256.clone(),
            identity: (policy.workflow.is_some() || file.path.is_some()).then(|| file.show()),
            path: file.path.clone(),
        })
    }
}

impl Policy {
    // Recovery already checks the policy digest before using a removal hook.
    // Restore any tighter timeout from the checkpoint without reopening imports.
    pub(super) fn for_cleanup(
        bytes: &[u8],
        store: &super::Store,
        run: super::RunId,
    ) -> Result<Self, WorkflowError> {
        let mut document = Self::parse_policy(bytes)?;
        let flow = if let Some(id) = &document.workflow {
            let inputs: String = store
                .connection
                .query_row(
                    "SELECT inputs FROM run_checkpoints WHERE run_id=?1",
                    [run.get()],
                    |row| row.get(0),
                )
                .map_err(super::StoreError::from)?;
            let saved: Value = serde_json::from_str(&inputs)?;
            let text = saved["workflow definition"]
                .as_str()
                .ok_or(WorkflowError::Policy)?;
            let file = File::parse(text.to_owned(), None, None)?;
            if saved["workflow sha256"] != file.sha256
                || file.value["id"].as_str() != Some(id.as_str())
            {
                return Err(WorkflowError::Resume("workflow definition changed".into()));
            }
            Program::compile(&file, &mut document)?
        } else {
            Program::resolve(&mut document, &[])?
        };
        Ok(Self::bound(bytes, document, flow))
    }

    /// The hash used to bind an explicitly selected workflow to queued work.
    #[must_use]
    pub fn workflow_digest(&self) -> Option<&str> {
        self.document
            .workflow
            .as_ref()
            .map(|_| self.flow.sha256.as_str())
    }
}

impl File {
    /// Read a candidate for inspection. Only pinned catalogue entries can run.
    ///
    /// # Errors
    /// Refuses unsafe or oversized files.
    pub fn candidate(path: &Path) -> Result<Self, WorkflowError> {
        Self::read(path, None)
    }

    fn with_policy(
        &self,
        bytes: &[u8],
        registry: &crate::registry::Registry,
        agents: &[crate::agent::Import],
    ) -> Result<Policy, WorkflowError> {
        self.with_scope(bytes, registry, agents, (Path::new("."), "HEAD"))
    }

    fn with_scope(
        &self,
        bytes: &[u8],
        registry: &crate::registry::Registry,
        agents: &[crate::agent::Import],
        (root, base): (&Path, &str),
    ) -> Result<Policy, WorkflowError> {
        let mut document = Policy::parse_policy(bytes)?;
        document.workflow = Some(self.value["id"].as_str().unwrap_or_default().to_owned());
        document.select_route(root, base, registry, bytes, None)?;
        let flow = Program::compile(self, &mut document)?;
        let mut policy = Policy::bound(bytes, document, flow);
        policy.resolve_with_agents(registry, agents)?;
        Ok(policy)
    }

    /// # Errors
    /// Returns all definition errors, or a policy or provider error.
    pub fn check(
        &self,
        policy: Option<&[u8]>,
        registry: &crate::registry::Registry,
        agents: &[crate::agent::Import],
    ) -> Result<Value, WorkflowError> {
        if let Some(bytes) = policy {
            self.with_policy(bytes, registry, agents)?;
        } else {
            let doc = self.document()?;
            let mut errors = doc.validate(None);
            if doc.steps.iter().any(|s| s.agent.is_some()) {
                let catalogue = crate::agent::Catalogue::load(agents)?;
                let [implement, review] = registry.default_pair()?;
                for s in &doc.steps {
                    let Some(id) = &s.agent else { continue };
                    let (role, entry) = match s.kind {
                        Kind::Implement => (Role::Implement, implement),
                        Kind::Review => (Role::Review, review),
                        _ => continue,
                    };
                    if let Err(e) = catalogue
                        .get(id)
                        .and_then(|a| a.authorize(role, None, entry, registry))
                    {
                        errors.push(Problem::new(&s.id, e.to_string()));
                    }
                }
            }
            if !errors.is_empty() {
                return Err(invalid(self, &errors));
            }
        }
        Ok(self.summary())
    }
}

/// Preview a named workflow or candidate without authorizing execution.
///
/// # Errors
/// Returns an error for invalid policy, catalogue or provider configuration.
pub fn preview(
    bytes: &[u8],
    candidate: Option<&File>,
    imports: &[Import],
    registry: &crate::registry::Registry,
    agents: &[crate::agent::Import],
    worker: Option<crate::isolation::GateLimits>,
    check_environment: bool,
) -> Result<Value, WorkflowError> {
    preview_at(
        bytes,
        candidate,
        imports,
        registry,
        agents,
        (worker, check_environment),
        (Path::new("."), "HEAD"),
    )
}

/// Preview a workflow against the same source and base as execution.
///
/// # Errors
/// Returns an error for invalid policies, repositories or provider settings.
pub fn preview_at(
    bytes: &[u8],
    candidate: Option<&File>,
    imports: &[Import],
    registry: &crate::registry::Registry,
    agents: &[crate::agent::Import],
    (worker, check_environment): (Option<crate::isolation::GateLimits>, bool),
    (root, base): (&Path, &str),
) -> Result<Value, WorkflowError> {
    preview_with_target(
        bytes,
        candidate,
        imports,
        registry,
        agents,
        (worker, check_environment),
        (root, base),
    )
    .map(|(plan, _)| plan)
}

pub(super) fn estimate_target(policy: &Policy, root: &Path) -> crate::estimate::Target {
    let models = [Role::Implement, Role::Review]
        .into_iter()
        .map(|role| {
            let model = policy.model(role).map(|selection| selection.model.as_str());
            (
                role.as_str().to_owned(),
                crate::estimate::Selection::new(policy.provider_id(role), model),
            )
        })
        .collect();
    crate::estimate::Target {
        workflow: policy
            .flow
            .identity
            .as_ref()
            .and_then(|v| v["id"].as_str())
            .unwrap_or(DEFAULT)
            .to_owned(),
        digest: policy.flow.sha256.clone(),
        project: root
            .canonicalize()
            .ok()
            .map(|path| digest(path.as_os_str().as_encoded_bytes())),
        models,
    }
}

/// Resolve the preview and its history selections together. Error reports have no target.
///
/// # Errors
/// Returns the same validation errors as the normal preview.
pub fn preview_with_target(
    bytes: &[u8],
    candidate: Option<&File>,
    imports: &[Import],
    registry: &crate::registry::Registry,
    agents: &[crate::agent::Import],
    (worker, check_environment): (Option<crate::isolation::GateLimits>, bool),
    (root, base): (&Path, &str),
) -> Result<(Value, Option<crate::estimate::Target>), WorkflowError> {
    preview_with_rules(
        bytes,
        candidate,
        imports,
        registry,
        agents,
        (worker, check_environment),
        (root, base, None),
    )
}

/// # Errors
/// Returns policy and workspace validation errors before estimating the run.
pub fn preview_with_rules(
    bytes: &[u8],
    candidate: Option<&File>,
    imports: &[Import],
    registry: &crate::registry::Registry,
    agents: &[crate::agent::Import],
    (worker, check_environment): (Option<crate::isolation::GateLimits>, bool),
    (root, base, rules): (&Path, &str, Option<crate::workspace_rules::Bound>),
) -> Result<(Value, Option<crate::estimate::Target>), WorkflowError> {
    let resolved = if let Some(file) = candidate {
        file.with_scope(bytes, registry, agents, (root, base))
    } else {
        Policy::decode_scoped(bytes, imports, registry, root, base, None).and_then(|mut policy| {
            policy.resolve_with_agents(registry, agents)?;
            Ok(policy)
        })
    };
    let mut policy = match resolved {
        Err(WorkflowError::Routing(route)) => {
            return Ok((
                json!({"route":route,"errors":["no eligible routing profile"]}),
                None,
            ));
        }
        Err(WorkflowError::Definition(_, report)) => return Ok((*report, None)),
        result => result?,
    };
    policy.bind_workspace(rules)?;
    let mut plan = policy.plan_with_environment(check_environment);
    if let Some(limits) = worker {
        if policy.uses_slot()
            || policy
                .document
                .gates
                .iter()
                .any(|gate| !gate.allow_sensitive().is_empty())
        {
            policy.verify_worker()?;
        }
        plan = plan.with_worker_limits(limits);
    }
    Ok((
        serde_json::to_value(plan)?,
        Some(estimate_target(&policy, root)),
    ))
}
