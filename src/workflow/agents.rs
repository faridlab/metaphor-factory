//! Resolve agent names only against the operator's catalogue.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

use super::{Policy, WorkflowError};
use crate::agent::{Agent, Catalogue, Import};
use crate::context::{AgentIdentity, ContextError};
use crate::provider::Role;
use crate::registry::{Entry, Registry};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assignments {
    pub(super) implement: Option<String>,
    pub(super) review: Option<String>,
}

impl Assignments {
    fn id(&self, role: Role) -> Option<&str> {
        match role {
            Role::Implement => self.implement.as_deref(),
            Role::Review => self.review.as_deref(),
        }
    }
}

impl Policy {
    #[must_use]
    pub fn uses_agents(&self) -> bool {
        let names = &self.document.agents;
        names.implement.is_some() || names.review.is_some()
    }

    /// Resolve both positions before any provider or tracker call.
    ///
    /// # Errors
    /// Rejects missing, incompatible or unverified agents and providers.
    pub fn resolve_with_agents<'a>(
        &mut self,
        registry: &'a Registry,
        imports: &[Import],
    ) -> Result<[&'a Entry; 2], WorkflowError> {
        if !self.uses_agents() {
            return registry.resolve(self.document.providers.as_mut());
        }
        self.agents.clear();
        self.resolve_catalogue(registry, &Catalogue::load(imports)?)
    }

    pub(crate) fn resolve_catalogue<'a>(
        &mut self,
        registry: &'a Registry,
        catalogue: &Catalogue,
    ) -> Result<[&'a Entry; 2], WorkflowError> {
        let entries = registry.resolve(self.document.providers.as_mut())?;
        let mut bound = BTreeMap::new();
        let mut errors = Vec::new();
        for (role, entry) in [Role::Implement, Role::Review].into_iter().zip(entries) {
            if let Some(id) = self.document.agents.id(role) {
                match catalogue.get(id).and_then(|agent| {
                    agent.authorize(role, Some(self), entry)?;
                    Ok(agent)
                }) {
                    Ok(agent) => {
                        bound.insert(role.as_str(), agent.clone());
                    }
                    Err(error) if self.flow.identity.is_some() => errors.push((role, error)),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if !errors.is_empty() {
            return Err(self.flow.agent_errors(errors));
        }
        self.agents = bound;
        Ok(entries)
    }

    pub(super) fn bound_agent(&self, role: Role) -> Result<Option<&Agent>, ContextError> {
        let agent = self.agents.get(role.as_str());
        if agent.is_none() && self.document.agents.id(role).is_some() {
            return Err(ContextError::UnboundAgent);
        }
        Ok(agent)
    }

    #[must_use]
    pub fn agent_identities(&self) -> BTreeMap<&'static str, AgentIdentity> {
        self.agents
            .iter()
            .map(|(&role, agent)| (role, agent.identity()))
            .collect()
    }

    pub(super) fn agent_timeout(&self, role: Role) -> Duration {
        let limit = self.document.timeout_seconds;
        Duration::from_secs(
            self.agents
                .get(role.as_str())
                .map_or(limit, |a| a.timeout(limit)),
        )
    }
}
