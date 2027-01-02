//! Resolve agent names only against the operator's catalogue.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

use super::{Policy, WorkflowError};
use crate::agent::{Agent, Catalogue, Import};
use crate::context::{AgentIdentity, ContextError};
use crate::provider::Role;
use crate::registry::{Entry, Registry};

#[derive(Default, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assignments {
    pub(super) implement: Option<String>,
    pub(super) review: Option<String>,
    #[serde(skip)]
    pub(super) review_source: Option<ReviewAssignment>,
    #[serde(skip)]
    pub(super) review_step: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum ReviewAssignment {
    Policy,
    Route(&'static str),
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
        self.require_route()?;
        if !self.uses_agents() {
            self.bind_programs(registry)?;
            return self.resolve_entries(registry);
        }
        self.agents.clear();
        self.resolve_catalogue(registry, &Catalogue::load(imports)?)
    }

    pub(super) fn needs_verified_cli(&self) -> bool {
        self.document.require_provider_isolation
            || self.requires_container()
            || self.document.hidden_scenarios.is_some()
    }

    fn resolve_entries<'a>(
        &mut self,
        registry: &'a Registry,
    ) -> Result<[&'a Entry; 2], WorkflowError> {
        let pair = registry.resolve(self.document.providers.as_mut())?;
        self.check_role_profile(pair[0].adapter, pair[1].adapter)?;
        self.resolve_fallback(registry, pair)?;
        if (self.needs_verified_cli() && pair.iter().any(|entry| entry.unknown_isolation()))
            || ((self.is_report() || self.document.hidden_scenarios.is_some())
                && pair
                    .iter()
                    .any(|entry| entry.adapter == crate::model_policy::Provider::Generic))
            || (pair[1].adapter == crate::model_policy::Provider::Generic
                && (self.review_with_files()
                    || self.document.planning.is_some()
                    || !self.document.parallel.reviewers.is_empty()))
        {
            return Err(WorkflowError::ProviderIsolation);
        }
        Ok(pair)
    }

    pub(crate) fn resolve_catalogue<'a>(
        &mut self,
        registry: &'a Registry,
        catalogue: &Catalogue,
    ) -> Result<[&'a Entry; 2], WorkflowError> {
        self.require_route()?;
        self.bind_programs(registry)?;
        let entries = self.resolve_entries(registry)?;
        let mut bound = BTreeMap::new();
        let mut errors = Vec::new();
        for (role, entry) in [Role::Implement, Role::Review].into_iter().zip(entries) {
            if let Some(id) = self.document.agents.id(role) {
                match catalogue.get(id).and_then(|agent| {
                    let grant = agent.authorize(role, Some(self), entry, registry)?;
                    let mut bound = agent.clone();
                    bound.grant = grant;
                    Ok(bound)
                }) {
                    Ok(agent) => {
                        bound.insert(role.as_str(), agent);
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

impl Policy {
    pub(crate) fn extensions(&self) -> Option<&crate::extensions::Allow> {
        self.document.extensions.as_ref()
    }

    fn bind_programs(&mut self, registry: &Registry) -> Result<(), WorkflowError> {
        for gate in &mut self.document.gates {
            gate.bind_extension(registry)?;
        }
        Ok(())
    }

    fn programs(&self) -> impl Iterator<Item = (&str, &crate::extensions::program::Program)> {
        self.document
            .gates
            .iter()
            .filter_map(|gate| Some((gate.name(), gate.program()?)))
    }

    fn grants(&self) -> impl Iterator<Item = (&'static str, &crate::extensions::Grant)> {
        self.agents
            .iter()
            .filter(|(_, a)| a.grant.active())
            .map(|(&role, a)| (role, &a.grant))
    }

    pub(super) fn extension_plan(&self) -> BTreeMap<&'static str, serde_json::Value> {
        let mut plan: BTreeMap<_, _> = self.grants().map(|(role, g)| (role, g.plan())).collect();
        let gates: BTreeMap<_, _> = self.programs().map(|(name, p)| (name, p.plan())).collect();
        if !gates.is_empty() {
            plan.insert("gates", serde_json::json!(gates));
        }
        plan
    }

    /// Bind queued and resumed work to the effective operator registrations.
    ///
    /// # Errors
    /// Rejects paths that cannot be encoded in the fingerprint.
    pub fn extension_digest(&self) -> Result<Option<String>, serde_json::Error> {
        let selected: BTreeMap<_, _> = self.grants().collect();
        let programs: BTreeMap<_, _> = self.programs().collect();
        if !programs.is_empty() {
            return Ok(Some(super::digest(&serde_json::to_vec(&(
                selected, programs,
            ))?)));
        }
        if selected.is_empty() {
            return Ok(None);
        }
        Ok(Some(super::digest(&serde_json::to_vec(&selected)?)))
    }

    /// Check project scope and pins before any provider probes.
    ///
    /// # Errors
    /// Rejects a different project or a changed skill.
    pub fn verify_extensions(&self, source: &std::path::Path) -> Result<(), WorkflowError> {
        if self
            .document
            .gates
            .iter()
            .any(|gate| gate.is_extension() && gate.program().is_none())
        {
            return Err(crate::gates::GateError::Extension.into());
        }
        for (_, grant) in self.grants() {
            grant.verify_project(source)?;
            grant.guidance()?;
        }
        Ok(())
    }

    pub(super) fn recheck_skills(&self, role: Role) -> Result<(), WorkflowError> {
        if let Some(agent) = self.bound_agent(role)? {
            agent.grant.guidance()?;
        }
        Ok(())
    }
}
