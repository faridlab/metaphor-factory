//! Resolve operator profiles before workflow limits and agent permissions are applied.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Policy, PolicyDocument, Remediation, WorkflowError, agents, definition, digest};
use crate::model_policy::{ProviderPolicy, valid_id};
use crate::registry::Registry;
use crate::secret_scan::Scanner;

mod month;
pub(crate) mod scope;
mod spaces;

#[derive(Clone, Copy, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
enum Tier {
    Economy,
    Balanced,
    Quality,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    agents: agents::Assignments,
    providers: ProviderPolicy,
    #[serde(default)]
    reviewers: Vec<String>,
    #[serde(default)]
    remediation: Remediation,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Override {
    operator: String,
    reason: String,
    profile: Tier,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    task_size: scope::Size,
    #[serde(default)]
    pub(super) sensitive_paths: Vec<PathBuf>,
    #[serde(default)]
    unavailable_providers: BTreeSet<String>,
    #[serde(default)]
    allow_fallback: bool,
    #[serde(rename = "override")]
    owner: Option<Override>,
    economy: Profile,
    balanced: Profile,
    quality: Profile,
    #[serde(skip)]
    expected: BTreeSet<PathBuf>,
}

impl Settings {
    pub(super) fn validate(&self, doc: &PolicyDocument) -> Result<(), WorkflowError> {
        if doc.is_report()
            || doc.providers.is_some()
            || doc.agents.implement.is_some()
            || doc.agents.review.is_some()
            || doc.remediation.enabled()
            || doc.remediation.settle_calls > 0
            || !doc.parallel.reviewers.is_empty()
        {
            return Err(WorkflowError::Catalogue(
                "routing needs a change workflow with agents, providers, reviewers and repairs set only in profiles",
            ));
        }
        if self.sensitive_paths.iter().any(|path| {
            path.as_os_str().is_empty()
                || path
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
        }) || self
            .unavailable_providers
            .iter()
            .any(|name| !valid_id(name))
        {
            return Err(WorkflowError::Catalogue("invalid routing path or provider"));
        }
        for path in &doc.write_paths {
            Scanner::default().check("route write path", &path.to_string_lossy())?;
        }
        if let Some(owner) = &self.owner {
            if !valid_id(&owner.operator)
                || owner.reason.trim().is_empty()
                || owner.reason.len() > 512
                || owner.reason.chars().any(char::is_control)
            {
                return Err(WorkflowError::Catalogue(
                    "route override needs an operator and a single-line reason",
                ));
            }
            Scanner::default().check("route override", &owner.reason)?;
        }
        for profile in [&self.economy, &self.balanced, &self.quality] {
            if profile.providers.fallback.is_some() {
                return Err(WorkflowError::Catalogue(
                    "routing profiles cannot contain providers.fallback",
                ));
            }
            if !profile.providers.valid()
                || !(1..=3600).contains(&profile.providers.compatibility_timeout_seconds)
                || profile
                    .agents
                    .implement
                    .as_deref()
                    .is_none_or(|id| !valid_id(id))
                || profile
                    .agents
                    .review
                    .as_deref()
                    .is_none_or(|id| !valid_id(id))
            {
                return Err(WorkflowError::Catalogue(
                    "invalid routing agents or providers",
                ));
            }
            profile.remediation.validate()?;
            doc.parallel.check_reviewers(&profile.reviewers)?;
        }
        Ok(())
    }

    fn choose(
        &self,
        facts: &scope::Facts<'_>,
        registry: &Registry,
        saved: Option<&Value>,
    ) -> Result<(Tier, Value), WorkflowError> {
        let (classified, mut reasons) = facts.classify();
        let requested = self.owner.as_ref().map_or(classified, |owner| {
            reasons.push("owner override");
            owner.profile
        });
        let forbidden = facts.sensitive_paths > 0 && requested == Tier::Economy;
        // Availability of other profiles may have changed since dispatch.
        // Only resolve the saved pair. Never substitute a different profile.
        if let Some(previous) = saved {
            let tier: Tier = serde_json::from_value(previous["selected"].clone())?;
            if forbidden
                || tier < requested
                || (tier > requested && !self.allow_fallback)
                || previous["facts"] != json!(facts)
                || previous["requested"] != json!(requested)
                || previous["override"] != json!(self.owner)
            {
                return Err(WorkflowError::Resume("saved route changed".into()));
            }
            return Ok((tier, previous.clone()));
        }
        let mut rejected = BTreeMap::new();
        let mut selected = None;
        for (tier, profile) in [
            (Tier::Economy, &self.economy),
            (Tier::Balanced, &self.balanced),
            (Tier::Quality, &self.quality),
        ] {
            let pair = &profile.providers.current;
            let unavailable = [&pair.implement.provider, &pair.review.provider]
                .into_iter()
                .find(|id| self.unavailable_providers.contains(*id));
            let reason = if let Some(id) = unavailable {
                format!("provider {id} unavailable")
            } else if let Err(error) = registry.resolve(Some(&mut profile.providers.clone())) {
                format!("unavailable: {error}")
            } else if forbidden {
                "sensitive work cannot be overridden to economy".into()
            } else if tier < requested {
                "below requested profile".into()
            } else if selected.is_some() {
                "higher than necessary".into()
            } else if tier > requested && !self.allow_fallback {
                "fallback disabled".into()
            } else {
                selected = Some(tier);
                continue;
            };
            rejected.insert(tier, reason);
        }
        if selected.is_some_and(|tier| tier > requested) {
            reasons.push("requested profile unavailable, operator permits upward fallback");
        }
        let decision = json!({"facts":facts,"classified":classified,"requested":requested,
            "selected":selected,"reasons":reasons,"rejected":rejected,"override":self.owner});
        match selected {
            Some(tier) => Ok((tier, decision)),
            None => Err(WorkflowError::Routing(Box::new(decision))),
        }
    }
}

impl PolicyDocument {
    pub(super) fn select_route(
        &mut self,
        root: &Path,
        base: &str,
        registry: &Registry,
        bytes: &[u8],
        saved: Option<&Value>,
    ) -> Result<(), WorkflowError> {
        let Some(mut settings) = self.routing.take() else {
            if saved.is_some() {
                return Err(WorkflowError::Resume("routing removed".into()));
            }
            return Ok(());
        };
        let facts = settings.measure(self, root, base)?;
        let (tier, mut decision) = settings.choose(&facts, registry, saved)?;
        let (profile, tier_name) = match tier {
            Tier::Economy => (&mut settings.economy, "economy"),
            Tier::Balanced => (&mut settings.balanced, "balanced"),
            Tier::Quality => (&mut settings.quality, "quality"),
        };
        // Revalidate the selected provider IDs and registry model preferences.
        let entries = registry.resolve(Some(&mut profile.providers))?;
        decision["registry_digest"] = json!(digest(&serde_json::to_vec(&entries)?));
        decision["policy_digest"] = json!(digest(bytes));
        decision["providers"] = json!(profile.providers.current);
        decision["agents"] = json!(profile.agents);
        decision["review_passes"] = json!(profile.reviewers.len().max(1));
        decision["reviewers"] = json!(profile.reviewers);
        decision["requested_repairs"] = json!({
            "gate_attempts": profile.remediation.gate_attempts,
            "review_rounds": profile.remediation.review_rounds,
        });
        if profile.remediation.settle_calls > 0 {
            decision["requested_repairs"]["settle_calls"] = json!(profile.remediation.settle_calls);
        }
        if saved.is_some_and(|previous| previous != &decision) {
            return Err(WorkflowError::Resume("route definition changed".into()));
        }
        self.route = Some(decision);
        self.providers = Some(profile.providers.clone());
        self.agents = std::mem::take(&mut profile.agents);
        self.agents.review_source = Some(agents::ReviewAssignment::Route(tier_name));
        self.parallel.reviewers = std::mem::take(&mut profile.reviewers);
        self.remediation = std::mem::take(&mut profile.remediation);
        self.routing = Some(settings);
        Ok(())
    }
}

impl Policy {
    /// Resolve an opt-in route against the approved tree before compiling workflow limits.
    ///
    /// # Errors
    /// Rejects invalid policies, unavailable routes and changed checkpoints.
    pub fn decode_scoped(
        bytes: &[u8],
        imports: &[definition::Import],
        registry: &Registry,
        root: &Path,
        base: &str,
        saved: Option<&Value>,
    ) -> Result<Self, WorkflowError> {
        let mut document = Self::parse_policy(bytes)?;
        document.select_route(root, base, registry, bytes, saved)?;
        let flow = definition::Program::resolve(&mut document, imports)?;
        Ok(Self::bound(bytes, document, flow))
    }

    /// Resolve a run with the current operator settings, including on resume.
    /// These settings never come from the project policy or saved route.
    ///
    /// # Errors
    /// Rejects invalid policies, unavailable routes and changed checkpoints.
    pub fn decode_for_execution(
        bytes: &[u8],
        imports: &[definition::Import],
        registry: &Registry,
        root: &Path,
        base: &str,
        saved: Option<&Value>,
        approval: Option<&crate::presence::Settings>,
    ) -> Result<Self, WorkflowError> {
        let mut policy = Self::decode_scoped(bytes, imports, registry, root, base, saved)?;
        policy.approval = approval.cloned();
        Ok(policy)
    }

    #[must_use]
    pub fn route(&self) -> Option<&Value> {
        self.document.route.as_ref()
    }

    pub(super) fn require_route(&self) -> Result<(), WorkflowError> {
        if self.document.routing.is_some() && self.route().is_none() {
            return Err(WorkflowError::Catalogue(
                "routing requires a source and base revision",
            ));
        }
        Ok(())
    }

    pub(super) fn check_route_base(&self, base: &super::Revision) -> Result<(), WorkflowError> {
        if self
            .route()
            .is_some_and(|route| route["facts"]["base"] != base.as_str())
        {
            return Err(WorkflowError::Base);
        }
        Ok(())
    }

    pub(super) fn check_staged_route(&self, root: &Path) -> Result<(), WorkflowError> {
        if self.route().is_some() || self.protects_paths() {
            let paths = crate::git::text(
                root,
                &[
                    "diff",
                    "--cached",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    "--",
                ],
            )
            .map_err(super::WorktreeError::from)?;
            let files: Vec<_> = paths.split_terminator('\0').map(PathBuf::from).collect();
            self.check_route_paths(&files)?;
        }
        Ok(())
    }

    pub(super) fn check_route_paths(&self, files: &[PathBuf]) -> Result<(), WorkflowError> {
        self.check_workspace_paths(files)?;
        if let Some(settings) = &self.document.routing
            && files.iter().any(|file| {
                settings.sensitive(file)
                    && !settings.expected.contains(file)
                    && !self
                        .document
                        .write_paths
                        .iter()
                        .any(|p| file.starts_with(p) && settings.sensitive(p))
                    && !settings.sensitive_paths.iter().any(|p| file.starts_with(p))
            })
        {
            return Err(WorkflowError::GateHeld("unexpected sensitive path. Ask the owner to review the scope and register a fresh run".into()));
        }
        Ok(())
    }
}
