//! Check every executable role, including profiles that were not selected.
use crate::{
    agent::{Catalogue, Import},
    model_policy::{Provider, ProviderPolicy},
    registry::Registry,
    workflow::Policy,
};
use anyhow::{Result, ensure};

fn providers(registry: &Registry, policy: &ProviderPolicy, report: bool) -> Result<()> {
    for (role, first, extra) in [
        (
            "implement",
            &policy.current.implement,
            policy.fallback.as_ref().map(|f| &f.implement),
        ),
        (
            "review",
            &policy.current.review,
            policy.fallback.as_ref().map(|f| &f.review),
        ),
    ] {
        for selection in std::iter::once(first).chain(extra.into_iter().flatten()) {
            let entry = registry.lookup(&selection.provider)?;
            ensure!(
                !entry.unknown_isolation(),
                "providers.{role} {} needs verified CLI isolation to protect other workspaces",
                entry.id
            );
            ensure!(
                entry.adapter != Provider::Codex || (role == "implement" && !report),
                "providers.{role} {} uses Codex for review, planning or reporting and cannot guarantee private host files",
                entry.id
            );
        }
    }
    Ok(())
}

impl Policy {
    /// Reject provider roles and agent tools that can read other clients' files.
    ///
    /// # Errors
    /// Returns the offending setting or an unavailable operator registration.
    pub fn verify_space(&self, registry: &Registry, imports: &[Import]) -> Result<()> {
        self.verify_worker()?;
        // Parallel review names are focus labels. All passes and the planner
        // use the same review entry, including any selected substitute.
        if let Some(policy) = &self.document.providers {
            providers(registry, policy, self.is_report())?;
        } else {
            let [writer, reader] = registry.default_pair()?;
            ensure!(
                reader.adapter != Provider::Codex
                    && (!self.is_report() || writer.adapter != Provider::Codex),
                "Codex review and report roles cannot guarantee private host files"
            );
            ensure!(
                !writer.unknown_isolation() && !reader.unknown_isolation(),
                "default providers need verified CLI isolation"
            );
        }
        for (role, agent) in &self.agents {
            ensure!(
                agent.grant.server.is_none(),
                "agents.{role} uses a tool server that can read host files"
            );
        }
        if let Some(routes) = &self.document.routing {
            let catalogue = Catalogue::load(imports)?;
            for profile in [&routes.economy, &routes.balanced, &routes.quality] {
                providers(registry, &profile.providers, false)?;
                for id in [&profile.agents.implement, &profile.agents.review]
                    .into_iter()
                    .flatten()
                {
                    ensure!(
                        !catalogue.get(id)?.requests_server(),
                        "routing agent {id} requests a tool server that can read host files"
                    );
                }
            }
        }
        Ok(())
    }
}
