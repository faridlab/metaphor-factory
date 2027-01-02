//! Resolve operator registrations into a fixed, per-agent set of permissions.
use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent::AgentError;
use crate::model_policy::{Provider, valid_id};
use crate::provider::Role;
use crate::secret_scan::Scanner;
use crate::workflow::digest;

pub(crate) mod broker;
pub mod program;
mod skill;
pub use broker::bridge;

/// Calculate a skill pin using the same checks as prompt assembly.
///
/// # Errors
/// Rejects unsafe files or oversized directories.
pub fn skill_hash(directory: &Path) -> std::io::Result<String> {
    skill::load(directory).map(|(hash, _)| hash)
}

/// Hash the complete tools array, including tools the agent will never see.
///
/// # Errors
/// Rejects oversized, malformed or empty catalogues.
pub fn tools_hash(bytes: &[u8]) -> Result<String, AgentError> {
    if bytes.len() > crate::context::DOCUMENT_LIMIT {
        return Err(AgentError::Invalid);
    }
    let list: Vec<serde_json::Value> =
        serde_json::from_slice(bytes).map_err(|_| AgentError::Invalid)?;
    if list.is_empty() || list.iter().any(|tool| !tool["name"].is_string()) {
        return Err(AgentError::Invalid);
    }
    Ok(digest(
        &serde_json::to_vec(&list).map_err(|_| AgentError::Invalid)?,
    ))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Skill {
    name: String,
    version: String,
    path: PathBuf,
    sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Server {
    name: String,
    command: PathBuf,
    args: Vec<String>,
    project: PathBuf,
    tools: Vec<String>,
    tools_sha256: String,
    response_bytes: usize,
    timeout_ms: u64,
    max_calls: u8,
}

#[derive(Default)]
pub struct Registrations {
    skills: Vec<Skill>,
    servers: Vec<Server>,
    programs: Vec<program::Program>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    server: String,
    tools: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Allow {
    #[serde(default)]
    skills: Vec<String>,
    mcp: Option<Request>,
}

impl Request {
    pub(crate) fn valid(&self) -> bool {
        label(&self.server) && names(&self.tools)
    }
}

impl Allow {
    pub(crate) fn valid(&self) -> bool {
        (self.skills.is_empty() || names(&self.skills))
            && self.mcp.as_ref().is_none_or(Request::valid)
    }
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Grant {
    skills: Vec<Skill>,
    pub(crate) server: Option<Server>,
}

fn label(s: &str) -> bool {
    s.len() <= 48 && valid_id(s)
}

fn names(items: &[String]) -> bool {
    let mut seen = BTreeSet::new();
    !items.is_empty() && items.len() <= 16 && items.iter().all(|s| label(s) && seen.insert(s))
}

fn pin(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub(crate) fn outside_git(path: &Path) -> bool {
    path.canonicalize().is_ok_and(|real| {
        real.ancestors().all(|dir| {
            dir.file_name().is_none_or(|n| n != ".git")
                && (!dir.is_dir() || !dir.join(".git").try_exists().unwrap_or(true))
        })
    })
}

pub(crate) fn operator_file(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.nlink() == 1)
        && outside_git(path)
}

impl Server {
    pub(crate) fn event_budget(&self) -> usize {
        usize::from(self.max_calls) + 1
    }

    pub(crate) fn check_host(
        &self,
        adapter: &dyn crate::provider::Adapter,
    ) -> Result<(), AgentError> {
        if !adapter.supports_broker() {
            return Err(AgentError::Broker(self.name.clone()));
        }
        Ok(())
    }

    fn valid(&self) -> bool {
        let Some(command) = self.command.to_str() else {
            return false;
        };
        label(&self.name)
            && names(&self.tools)
            && pin(&self.tools_sha256)
            && (256..=65536).contains(&self.response_bytes)
            && (100..=30000).contains(&self.timeout_ms)
            && (1..=32).contains(&self.max_calls)
            && !command.is_empty()
            && !command.contains(['@', ':', '=', '?', '$'])
            && !command.chars().any(|c| c.is_control() || c.is_whitespace())
            && Scanner::default().check("server command", command).is_ok()
            && self.args.len() <= 16
            && self.args.iter().all(|arg| {
                // Only fixed switches and protocol verbs. No positional values,
                // shell fragments, assignments, URLs or credential flags.
                matches!(
                    arg.as_str(),
                    "serve"
                        | "mcp"
                        | "stdio"
                        | "--stdio"
                        | "--read-only"
                        | "--offline"
                        | "--no-network"
                        | "--mcp"
                )
            })
            && !self.project.as_os_str().is_empty()
    }
}

impl<'de> Deserialize<'de> for Registrations {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Settings {
            skills: Vec<Skill>,
            servers: Vec<Server>,
            programs: Vec<program::Program>,
        }
        // A deserializer error could otherwise quote a rejected credential.
        let bad = || <D::Error as serde::de::Error>::custom("invalid extension registrations");
        let value = Settings::deserialize(input).map_err(|_| bad())?;
        let mut seen = BTreeSet::new();
        if value.skills.iter().any(|s| {
            !label(&s.name)
                || !valid_id(&s.version)
                || !pin(&s.sha256)
                || s.path.as_os_str().is_empty()
                || !seen.insert(&s.name)
        }) || value
            .servers
            .iter()
            .any(|s| !s.valid() || !seen.insert(&s.name))
            || value
                .programs
                .iter()
                .any(|p| !p.valid() || !seen.insert(&p.name))
        {
            return Err(bad());
        }
        Ok(Self {
            skills: value.skills,
            servers: value.servers,
            programs: value.programs,
        })
    }
}

impl Registrations {
    /// Resolve relative paths only against the operator configuration.
    ///
    /// # Errors
    /// Refuses registrations in a working tree or through linked files.
    pub fn bind(
        mut self,
        config: &Path,
        registry: &mut crate::registry::Registry,
    ) -> Result<(), AgentError> {
        if self.skills.is_empty() && self.servers.is_empty() && self.programs.is_empty() {
            return Ok(());
        }
        if !operator_file(config) {
            return Err(AgentError::Registration);
        }
        let root = config
            .canonicalize()
            .map_err(|_| AgentError::Registration)?;
        let root = root.parent().ok_or(AgentError::Registration)?;
        for item in &mut self.skills {
            item.path = root.join(&item.path);
            if !outside_git(&item.path) {
                return Err(AgentError::Skill(item.name.clone()));
            }
        }
        for item in &mut self.servers {
            item.command = root.join(&item.command);
            item.project = root.join(&item.project);
            let invalid = || AgentError::Extension(item.name.clone());
            if !operator_file(&item.command) || !item.project.is_dir() {
                return Err(invalid());
            }
            item.command = item.command.canonicalize().map_err(|_| invalid())?;
            item.project = item.project.canonicalize().map_err(|_| invalid())?;
        }
        registry.extensions = self;
        Ok(())
    }

    pub(crate) fn tool_servers(&self) -> impl Iterator<Item = (&str, usize)> {
        self.servers
            .iter()
            .map(|server| (server.name.as_str(), server.tools.len()))
    }

    pub(crate) fn resolve(
        &self,
        skills: &[String],
        mcp: Option<&Request>,
        policy: Option<&Allow>,
        role: Role,
        provider: Provider,
    ) -> Result<Grant, AgentError> {
        let mut grant = Grant::default();
        if let Some(request) = mcp {
            if !request.valid() {
                return Err(AgentError::Invalid);
            }
            let denied = |tool: &str| AgentError::Extension(format!("{}.{}", request.server, tool));
            if role != Role::Implement || provider != Provider::Codex {
                return Err(AgentError::Broker(format!(
                    "{}.{}",
                    request.server, request.tools[0]
                )));
            }
            let allowed = policy
                .and_then(|p| p.mcp.as_ref())
                .filter(|p| p.server == request.server);
            let server = self
                .servers
                .iter()
                .find(|s| s.name == request.server)
                .ok_or_else(|| denied(&request.tools[0]))?;
            for tool in &request.tools {
                if !server.tools.contains(tool) || allowed.is_none_or(|p| !p.tools.contains(tool)) {
                    return Err(denied(tool));
                }
            }
            grant.server = Some(Server {
                tools: request.tools.clone(),
                ..server.clone()
            });
        }
        // Older agent definitions use skill references as documentation only.
        if let Some(policy) = policy {
            for name in skills {
                let item = self
                    .skills
                    .iter()
                    .find(|s| s.name == *name && policy.skills.contains(name))
                    .ok_or_else(|| AgentError::Extension(name.clone()))?;
                if grant.skills.len() >= 16 || grant.skills.iter().any(|s| s.name == *name) {
                    return Err(AgentError::Extension(name.clone()));
                }
                grant.skills.push(item.clone());
            }
            grant.guidance()?;
        }
        Ok(grant)
    }
}

impl Grant {
    pub(crate) fn active(&self) -> bool {
        !self.skills.is_empty() || self.server.is_some()
    }

    pub(crate) fn verify_project(&self, root: &Path) -> Result<(), AgentError> {
        if let Some(server) = &self.server {
            let bad = || AgentError::Extension(server.name.clone());
            if server.project != root.canonicalize().map_err(|_| bad())?
                || !operator_file(&server.command)
            {
                return Err(bad());
            }
        }
        Ok(())
    }

    pub(crate) fn plan(&self) -> serde_json::Value {
        let skills: Vec<_> = self
            .skills
            .iter()
            .map(|s| json!({"name":s.name,"version":s.version,"sha256":s.sha256}))
            .collect();
        let mcp = self.server.as_ref().map(|s| {
            json!({
                "server":s.name,"tools":s.tools,"read_only":true,"tools_sha256":s.tools_sha256,
                "project_id":digest(s.project.as_os_str().as_encoded_bytes()),
                "response_bytes":s.response_bytes,"max_calls":s.max_calls,"timeout_ms":s.timeout_ms
            })
        });
        json!({"skills":skills,"mcp":mcp})
    }
}

#[cfg(test)]
mod tests;
