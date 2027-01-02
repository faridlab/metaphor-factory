//! Describe the file access that review calls will use.

use serde::Serialize;

use super::agents::ReviewAssignment;
use super::{Kind, Policy, Role, definition};
use crate::agent::{Agent, Origin};

#[derive(Serialize)]
pub(crate) struct AccessPlan<'a> {
    reviewers: Vec<Reviewer<'a>>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct Reviewer<'a> {
    #[serde(rename = "reviewer")]
    name: &'a str,
    provider: &'a str,
    access: &'static str,
    detail: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<AgentLabel<'a>>,
}

#[derive(Clone, Copy, Serialize)]
struct AgentLabel<'a> {
    id: &'a str,
    version: &'a str,
}

struct ReviewAccess<'a> {
    policy: &'a Policy,
    agent: Option<&'a Agent>,
}

impl Policy {
    #[must_use]
    pub fn review_with_files(&self) -> bool {
        self.allows_review_files()
            && self
                .agents
                .get("review")
                .is_none_or(crate::agent::Agent::reads_files)
    }

    fn review_access(&self) -> Option<ReviewAccess<'_>> {
        if self.is_report() || !self.flow.steps.iter().any(|step| step.kind == Kind::Review) {
            return None;
        }
        Some(ReviewAccess {
            policy: self,
            agent: self.bound_agent(Role::Review).ok()?,
        })
    }

    pub(super) fn review_access_plan(&self) -> Option<AccessPlan<'_>> {
        let access = self.review_access()?;
        Some(AccessPlan {
            reviewers: access.reviewers(),
            warnings: access.warning().into_iter().collect(),
        })
    }

    /// Explain when the selected review agent disables file access requested by the policy.
    #[must_use]
    pub fn review_access_warning(&self) -> Option<String> {
        self.review_access()?.warning()
    }
}

impl<'a> ReviewAccess<'a> {
    fn reviewers(&self) -> Vec<Reviewer<'a>> {
        let (access, detail) = if self.policy.review_with_files() {
            (
                "reads_files",
                "The prompt includes guidance from the base commit. The reviewer can read a filtered, read-only copy of the tested commit.",
            )
        } else {
            (
                "patch_only",
                "The reviewer receives the patch and has no file tools.",
            )
        };
        let agent = self.agent.map(|agent| AgentLabel {
            id: agent.id(),
            version: agent.version(),
        });
        let row = |name, provider| Reviewer {
            name,
            provider,
            access,
            detail,
            agent,
        };
        // The active provider can change during a run. Keep the approved order in the plan.
        let primary = self.policy.choices.as_ref().map_or_else(
            || self.policy.provider_id(Role::Review),
            super::fallback::Choices::primary_review_provider,
        );
        let names = &self.policy.document.parallel.reviewers;
        let mut reviewers = if names.is_empty() {
            vec![row("main reviewer", primary)]
        } else {
            names.iter().map(|name| row(name, primary)).collect()
        };
        if self.policy.document.remediation.settle_calls > 0 {
            reviewers.push(row("settling call", primary));
        }
        let substitutes = self
            .policy
            .document
            .providers
            .as_ref()
            .and_then(|policy| policy.fallback.as_ref());
        if let Some(substitutes) = substitutes {
            reviewers.extend(
                substitutes
                    .review
                    .iter()
                    .map(|selection| row("substitute reviewer", &selection.provider)),
            );
        }
        reviewers
    }

    fn assignment_advice(&self) -> (String, String) {
        let assignments = &self.policy.document.agents;
        let policy_key = assignments.review_source.map(|source| match source {
            ReviewAssignment::Policy => "policy agents.review".to_owned(),
            ReviewAssignment::Route(tier) => format!("routing.{tier}.agents.review"),
        });
        let step_key = assignments.review_step.as_ref().map(|step| {
            let workflow = self
                .policy
                .flow
                .identity
                .as_ref()
                .and_then(|identity| identity["id"].as_str())
                .unwrap_or(definition::DEFAULT);
            format!("the agent of review step {step} in workflow {workflow}")
        });
        let sources = policy_key
            .iter()
            .chain(&step_key)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" and ");
        let drop_advice = if matches!(assignments.review_source, Some(ReviewAssignment::Route(_))) {
            "Every routing profile must name a review agent, so choose one that reads files."
                .to_owned()
        } else {
            let mut advice = format!("To drop the review assignment, remove {sources}.");
            if assignments.review_step.is_some() {
                advice.push_str(" Update the workflow pin.");
            }
            advice
        };
        (sources, drop_advice)
    }

    fn warning(&self) -> Option<String> {
        let agent = self.agent?;
        if !self.policy.allows_review_files() || self.policy.review_with_files() {
            return None;
        }
        let (sources, drop_advice) = self.assignment_advice();
        let advice = match agent.origin {
            Origin::BuiltIn => {
                "Copy the built-in definition to an operator JSON file with a new id and set \
                 tool_permissions.review to \"filtered_read\". Import it through the agents \
                 list of the operator configuration with its version and SHA-256 pin. \
                 Use the new id in every assignment named above."
            }
            Origin::TextImport => {
                "A text import always disables review tools. Write an agent JSON file with the same \
                 id, context set to \"policy\", and tool_permissions.review set to \"filtered_read\". \
                 Replace the text import with a config entry containing the JSON path, matching \
                 version and SHA-256 pin."
            }
            Origin::JsonImport if agent.patch_only() => {
                "In the agent JSON file, set context to \"policy\" and tool_permissions.review \
                 to \"filtered_read\", then update the file version and its matching config \
                 version and SHA-256 pin."
            }
            Origin::JsonImport => {
                "In the agent JSON file, set tool_permissions.review to \"filtered_read\", then \
                 update the file version and its matching config version and SHA-256 pin."
            }
        };
        let repin = if matches!(agent.origin, Origin::BuiltIn)
            && self.policy.document.agents.review_step.is_some()
        {
            " Update the workflow pin after editing the step."
        } else {
            ""
        };
        let guidance = if agent.patch_only() {
            "The agent omits repository guidance."
        } else {
            "The prompt includes guidance from the base commit."
        };
        Some(format!(
            "The policy sets review.mode to \"context\". The agent {} (version {}), selected by \
             {sources}, has tool_permissions.review \"disabled\". The reviewer receives \
             the patch with no file tools. {guidance} {advice}{repin} {drop_advice} Set review.mode to \"patch_only\" if \
             patch-only review was intended.",
            agent.id(),
            agent.version(),
        ))
    }
}
