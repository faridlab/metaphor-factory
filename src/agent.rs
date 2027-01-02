//! Versioned operator instructions and the permissions required to use them.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::context::{AgentIdentity, DOCUMENT_LIMIT};
use crate::model_policy::{Provider, safe_identifier, valid_id};
use crate::provider::Role;
use crate::registry::{Entry, Registry};
use crate::secret_scan::Scanner;
use crate::workflow::{Policy, WorkflowError, digest};

macro_rules! shipped {
    ($path:literal) => {
        ($path, include_bytes!(concat!("../", $path)))
    };
}

const SHIPPED: &[(&str, &[u8])] = &[
    shipped!("agents/quality/finding-critic.json"),
    shipped!("agents/architecture/architecture-critic.json"),
    shipped!("agents/product/product-analyst.json"),
    shipped!("agents/architecture/lead-architect.json"),
    shipped!("agents/product/domain-expert.json"),
    shipped!("agents/engineering/backend-engineer.json"),
    shipped!("agents/engineering/frontend-engineer.json"),
    shipped!("agents/engineering/mobile-engineer.json"),
    shipped!("agents/engineering/database-engineer.json"),
    shipped!("agents/operations/infrastructure-engineer.json"),
    shipped!("agents/quality/security-engineer.json"),
    shipped!("agents/quality/quality-engineer.json"),
    shipped!("agents/quality/code-reviewer.json"),
    shipped!("agents/operations/release-manager.json"),
    shipped!("agents/operations/incident-responder.json"),
    shipped!("agents/writing/technical-writer.json"),
];

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("invalid agent definition")]
    Invalid,
    #[error("agent must be a regular UTF-8 file of at most 64 KiB")]
    File,
    #[error("agent failed the secret scan")]
    Secret,
    #[error("agent version or SHA-256 does not match the operator configuration")]
    Pin,
    #[error("duplicate agent ID")]
    Duplicate,
    #[error("unknown agent ID")]
    Unknown,
    #[error("agent lacks the {0:?} capability")]
    Capability(Role),
    #[error("agent permissions exceed the policy or provider profile")]
    Permission,
    #[error("agent permissions exceed the policy or provider profile. {0}")]
    CheckReviewPermission(String),
    #[error("extension registrations and policies must be operator files outside Git")]
    Registration,
    #[error("extension not authorized for this agent and project: {0}")]
    Extension(String),
    #[error("skill {0} is invalid or its approved hash changed")]
    Skill(String),
    #[error("MCP tool {0} requires host Codex. Claude safe mode cannot guarantee a single broker")]
    Broker(String),
    #[error("agent preference is not allowed by the selected provider and model")]
    Preference,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Permission {
    Disabled,
    FilteredRead,
    WorkspaceWrite,
}

// These are the complete profiles the adapters can enforce. A narrower
// request must select a real profile, never just an instruction in the prompt.
fn provider_permission(entry: &Entry) -> Result<Permission, AgentError> {
    match (entry.adapter, entry.assigned_role()) {
        (Provider::Codex | Provider::Claude, Role::Implement) => Ok(Permission::WorkspaceWrite),
        (Provider::Claude, Role::Review) => Ok(Permission::FilteredRead),
        (Provider::Codex, Role::Review) => Ok(Permission::Disabled),
        (Provider::Generic, _) => Err(AgentError::Permission),
    }
}

fn intersect(
    policy: Permission,
    provider: Permission,
    requested: Permission,
) -> Result<Permission, AgentError> {
    let effective = policy.min(provider).min(requested);
    if effective != requested {
        return Err(AgentError::Permission);
    }
    Ok(effective)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Tools {
    #[serde(skip_serializing_if = "Option::is_none")]
    implement: Option<Permission>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<Permission>,
}

impl Tools {
    fn get(&self, role: Role) -> Option<Permission> {
        match role {
            Role::Implement => self.implement,
            Role::Review => self.review,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Group {
    Product,
    Architecture,
    Engineering,
    Quality,
    Operations,
    Writing,
    Imported,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ContextRule {
    Policy,
    PatchOnly,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum Origin {
    #[default]
    BuiltIn,
    JsonImport,
    TextImport,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    timeout_seconds: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    id: String,
    version: String,
    #[serde(skip_deserializing)]
    sha256: String,
    #[serde(skip)]
    pub(crate) origin: Origin,
    group: Group,
    role: String,
    responsibilities: String,
    instructions: String,
    provider_preference: Option<String>,
    model_preference: Option<String>,
    capabilities: Vec<Role>,
    instruction_refs: Vec<String>,
    skill_refs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp: Option<crate::extensions::Request>,
    #[serde(skip)]
    pub(crate) grant: crate::extensions::Grant,
    tool_permissions: Tools,
    context: ContextRule,
    limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub path: PathBuf,
    version: String,
    sha256: String,
    // Existing text agents have no Factory schema. The operator supplies
    // their identity and one capability, with the default tool profile.
    id: Option<String>,
    capability: Option<Role>,
}

pub(crate) fn read(path: &Path) -> Result<Vec<u8>, AgentError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| AgentError::File)?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(AgentError::File);
    }
    let mut bytes = Vec::new();
    file.take(DOCUMENT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| AgentError::File)?;
    if bytes.len() > DOCUMENT_LIMIT {
        return Err(AgentError::File);
    }
    Ok(bytes)
}

fn scanned(bytes: &[u8]) -> Result<&str, AgentError> {
    let text = std::str::from_utf8(bytes).map_err(|_| AgentError::File)?;
    if bytes.len() > DOCUMENT_LIMIT || text.contains('\0') {
        return Err(AgentError::File);
    }
    Scanner::default()
        .check("agent", text)
        .map_err(|_| AgentError::Secret)?;
    Ok(text)
}

impl Import {
    fn load(&self) -> Result<Agent, AgentError> {
        let bytes = read(&self.path)?;
        if digest(&bytes) != self.sha256 {
            return Err(AgentError::Pin);
        }
        match (&self.id, self.capability) {
            (None, None) => {
                let mut agent = Agent::parse(&bytes)?;
                if agent.version != self.version {
                    return Err(AgentError::Pin);
                }
                agent.origin = Origin::JsonImport;
                Ok(agent)
            }
            (Some(id), Some(role)) => Agent {
                id: id.clone(),
                role: id.clone(),
                version: self.version.clone(),
                sha256: self.sha256.clone(),
                origin: Origin::TextImport,
                group: Group::Imported,
                responsibilities: format!("Follow the operator's {id} instructions."),
                instructions: scanned(&bytes)?.to_owned(),
                provider_preference: None,
                model_preference: None,
                capabilities: vec![role],
                instruction_refs: Vec::new(),
                skill_refs: Vec::new(),
                mcp: None,
                grant: crate::extensions::Grant::default(),
                tool_permissions: Tools {
                    implement: (role == Role::Implement).then_some(Permission::WorkspaceWrite),
                    review: (role == Role::Review).then_some(Permission::Disabled),
                },
                context: ContextRule::Policy,
                limits: Limits {
                    timeout_seconds: 3600,
                },
            }
            .validate(),
            _ => Err(AgentError::Invalid),
        }
    }
}

impl Agent {
    fn parse(bytes: &[u8]) -> Result<Self, AgentError> {
        let mut agent: Self =
            serde_json::from_str(scanned(bytes)?).map_err(|_| AgentError::Invalid)?;
        agent.sha256 = digest(bytes);
        agent.validate()
    }

    fn validate(self) -> Result<Self, AgentError> {
        // The two 64-byte labels and digest fit in one 256-byte audit event.
        if !valid_id(&self.id)
            || self.id.len() > 64
            || !valid_id(&self.version)
            || self.version.len() > 64
            || self.mcp.as_ref().is_some_and(|request| !request.valid())
            || self.capabilities.is_empty()
            || self.capabilities.len() > 2
            || self.capabilities.windows(2).any(|pair| pair[0] == pair[1])
            || !(1..=3600).contains(&self.limits.timeout_seconds)
            || self
                .provider_preference
                .as_deref()
                .is_some_and(|p| !valid_id(p))
            || self
                .model_preference
                .as_deref()
                .is_some_and(|m| m == "unknown" || safe_identifier(m).is_none())
            || self
                .instruction_refs
                .iter()
                .chain(&self.skill_refs)
                .any(|id| !valid_id(id))
        {
            return Err(AgentError::Invalid);
        }
        for value in [&self.role, &self.responsibilities, &self.instructions] {
            if value.trim().is_empty() {
                return Err(AgentError::Invalid);
            }
            scanned(value.as_bytes())?;
        }
        for role in [Role::Implement, Role::Review] {
            if self.capabilities.contains(&role) != self.tool_permissions.get(role).is_some() {
                return Err(AgentError::Invalid);
            }
        }
        if self
            .tool_permissions
            .implement
            .is_some_and(|p| p != Permission::WorkspaceWrite)
            || (self.context == ContextRule::PatchOnly
                && self.tool_permissions.review != Some(Permission::Disabled))
        {
            return Err(AgentError::Permission);
        }
        Ok(self)
    }

    #[must_use]
    pub fn identity(&self) -> AgentIdentity {
        AgentIdentity {
            id: self.id.clone(),
            version: self.version.clone(),
            sha256: self.sha256.clone(),
        }
    }

    #[must_use]
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id, "version": self.version, "sha256": self.sha256,
            "group": self.group, "role": self.role, "capabilities": self.capabilities
        })
    }

    #[must_use]
    pub fn definition(&self) -> Option<&'static str> {
        SHIPPED
            .iter()
            .find_map(|(path, bytes)| (digest(bytes) == self.sha256).then_some(*path))
    }

    #[must_use]
    pub fn responsibilities(&self) -> &str {
        &self.responsibilities
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn version(&self) -> &str {
        &self.version
    }

    pub(crate) fn prompt(&self) -> String {
        format!(
            "Operator agent {} v{} ({}), SHA-256 {}\n{}\n{}\n",
            self.id, self.version, self.role, self.sha256, self.responsibilities, self.instructions
        )
    }

    pub(crate) fn timeout(&self, policy: u64) -> u64 {
        self.limits.timeout_seconds.min(policy)
    }

    pub(crate) fn patch_only(&self) -> bool {
        self.context == ContextRule::PatchOnly
    }

    pub(crate) fn requests_server(&self) -> bool {
        self.mcp.is_some()
    }

    pub(crate) fn reads_files(&self) -> bool {
        self.tool_permissions.review == Some(Permission::FilteredRead)
    }

    fn review_refusal(
        &self,
        path: Option<&Path>,
        policy: Option<&Policy>,
        adapter: Provider,
    ) -> AgentError {
        let mode = match policy {
            Some(policy) if policy.allows_review_files() => "the policy sets review.mode = context",
            Some(_) => "the policy sets review.mode = patch_only",
            None => "no policy was supplied, so review.mode = patch_only was assumed",
        };
        let cause = if adapter == Provider::Claude {
            let file = path.map_or_else(String::new, |path| {
                format!(" {}", crate::commands::quote(&path.to_string_lossy()))
            });
            let command = crate::commands::factory(&format!("agent check{file} --policy POLICY"));
            format!("Use `{command}` with a policy that sets review.mode = context.")
        } else {
            let name = if adapter == Provider::Codex {
                "Codex"
            } else {
                adapter.as_str()
            };
            format!("The {name} reviewer profile has no file tools.")
        };
        AgentError::CheckReviewPermission(format!(
            "Agent {} requests tool_permissions.review = filtered_read and {mode}. {cause}",
            self.id
        ))
    }

    pub(crate) fn authorize(
        &self,
        role: Role,
        policy: Option<&Policy>,
        entry: &Entry,
        registry: &Registry,
    ) -> Result<crate::extensions::Grant, AgentError> {
        let requested = self
            .tool_permissions
            .get(role)
            .ok_or(AgentError::Capability(role))?;
        let allowed = match role {
            Role::Implement => Permission::WorkspaceWrite,
            Role::Review if policy.is_some_and(Policy::allows_review_files) => {
                Permission::FilteredRead
            }
            Role::Review => Permission::Disabled,
        };
        let profile = provider_permission(entry)?;
        intersect(allowed, profile, requested)?;
        let selection = policy.and_then(|p| p.model(role));
        if self
            .provider_preference
            .as_deref()
            .is_some_and(|p| p != entry.id)
            || self
                .model_preference
                .as_deref()
                .is_some_and(|m| selection.is_none_or(|s| s.model != m))
        {
            return Err(AgentError::Preference);
        }
        registry.extensions.resolve(
            &self.skill_refs,
            self.mcp.as_ref(),
            policy.and_then(Policy::extensions),
            role,
            entry.adapter,
        )
    }
}

pub struct Catalogue(BTreeMap<String, Agent>);

impl Catalogue {
    /// Read and verify the configured files once, retaining the checked bytes in memory.
    ///
    /// # Errors
    /// Rejects malformed or duplicate agents and stale pins.
    pub fn load(imports: &[Import]) -> Result<Self, AgentError> {
        let mut agents = BTreeMap::new();
        for item in SHIPPED
            .iter()
            .map(|(_, bytes)| Agent::parse(bytes))
            .chain(imports.iter().map(Import::load))
        {
            let agent = item?;
            if agents.insert(agent.id.clone(), agent).is_some() {
                return Err(AgentError::Duplicate);
            }
        }
        Ok(Self(agents))
    }

    pub fn agents(&self) -> impl Iterator<Item = &Agent> {
        self.0.values()
    }

    /// # Errors
    /// Returns an error for an unknown ID.
    pub fn get(&self, id: &str) -> Result<&Agent, AgentError> {
        self.0.get(id).ok_or(AgentError::Unknown)
    }

    /// Validate one local definition or every entry against the chosen profiles.
    ///
    /// # Errors
    /// Rejects an invalid file or any request outside the policy or provider profile.
    pub fn check(
        &self,
        path: Option<&Path>,
        mut policy: Option<Policy>,
        registry: &Registry,
    ) -> Result<Vec<AgentIdentity>, WorkflowError> {
        let providers = match &mut policy {
            Some(p) => p.resolve_catalogue(registry, self)?,
            None => registry.default_pair()?,
        };
        let check = |agent: &Agent| -> Result<AgentIdentity, AgentError> {
            for &role in &agent.capabilities {
                let entry = match role {
                    Role::Implement => providers[0],
                    Role::Review => providers[1],
                };
                agent
                    .authorize(role, policy.as_ref(), entry, registry)
                    .map_err(|error| {
                        if role == Role::Review
                            && agent.reads_files()
                            && matches!(error, AgentError::Permission)
                        {
                            agent.review_refusal(path, policy.as_ref(), entry.adapter)
                        } else {
                            error
                        }
                    })?;
            }
            Ok(agent.identity())
        };
        if let Some(path) = path {
            let candidate = Agent::parse(&read(path)?)?;
            return Ok(vec![check(&candidate)?]);
        }
        let checked = self.agents().map(check).collect::<Result<_, _>>()?;
        Ok(checked)
    }
}

#[cfg(test)]
#[path = "agent_tests.rs"]
mod tests;
