//! The compiled settings that can be inspected without a checkout.
use super::{Policy, Role, reports};
use serde_json::{Value, json};

impl Policy {
    #[must_use]
    pub fn policy_digest(&self) -> &str {
        &self.digest
    }

    #[must_use]
    pub fn needs_route(&self) -> bool {
        self.document.routing.is_some()
    }

    #[must_use]
    pub fn team_settings(&self) -> Value {
        let doc = &self.document;
        let repairs = &doc.remediation;
        json!({"planning":doc.planning,"size":doc.change_size.as_ref().and_then(|s|s.target),
            "dependency_review":doc.dependency_review.is_some(),"migrations":doc.migrations.is_some(),
            "settle_calls":repairs.settle_calls,"gate_attempts":repairs.gate_attempts,
            "review_rounds":repairs.review_rounds,"attempts":doc.attempts,
            "timeout":doc.timeout_seconds,"paths":doc.write_paths,"reviewers":doc.parallel.reviewers,
            "fallback":self.substitute_plan(),"substitutes":self.has_fallback(),"report":self.is_report(),"routing":self.needs_route()})
    }

    #[must_use]
    pub fn report_pair(&self) -> Option<[&'static str; 2]> {
        self.is_report()
            .then_some(if self.document.architecture.is_some() {
                reports::ARCHITECTURE_PAIR
            } else if self.document.security.is_some() {
                reports::SECURITY_PAIR
            } else {
                reports::PRODUCT_PAIR
            })
    }

    #[must_use]
    pub fn role_model(&self, role: Role) -> Option<&str> {
        self.model(role).map(|m| m.model.as_str())
    }

    #[must_use]
    pub fn role_agent(&self, role: Role) -> Option<&crate::agent::Agent> {
        self.bound_agent(role).ok().flatten()
    }

    #[must_use]
    pub fn role_timeout(&self, role: Role, agent: Option<&crate::agent::Agent>) -> u64 {
        if self.is_report()
            && let Some(agent) = agent
        {
            return agent.timeout(self.document.timeout_seconds);
        }
        self.agent_timeout(role).as_secs()
    }
}
