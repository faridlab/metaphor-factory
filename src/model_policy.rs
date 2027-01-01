//! Explicit model choices and accepted provider CLI versions.

use serde::{Deserialize, Serialize};

#[cfg(unix)]
use crate::provider::Adapter;
use crate::provider::{ProviderError, Role};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Codex,
    Claude,
}

impl Provider {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSelection {
    pub provider: Provider,
    pub model: String,
    pub effort: Option<String>,
    pub accepted_tool_version: String,
}

impl ModelSelection {
    fn valid(&self, provider: Provider) -> bool {
        self.provider == provider
            && self.model != "unknown"
            && identifier(&self.model)
            && identifier(&self.accepted_tool_version)
            && self.effort.as_deref().is_none_or(identifier)
    }

    pub(crate) fn check_version(&self, current: &str) -> Result<(), ProviderError> {
        if current == self.accepted_tool_version {
            Ok(())
        } else {
            Err(ProviderError::VersionChanged {
                provider: self.provider.as_str(),
                accepted: self.accepted_tool_version.clone(),
                current: safe_identifier(current).unwrap_or("unknown").to_owned(),
            })
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderSet {
    pub(crate) implement: ModelSelection,
    pub(crate) review: ModelSelection,
}

impl ProviderSet {
    fn valid(&self) -> bool {
        self.implement.valid(Provider::Codex) && self.review.valid(Provider::Claude)
    }

    pub(crate) fn selection(&self, role: Role) -> &ModelSelection {
        match role {
            Role::Implement => &self.implement,
            Role::Review => &self.review,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderPolicy {
    pub(crate) current: ProviderSet,
    pub(crate) previous: Option<ProviderSet>,
}

impl ProviderPolicy {
    pub(crate) fn valid(&self) -> bool {
        self.current.valid() && self.previous.as_ref().is_none_or(ProviderSet::valid)
    }

    #[cfg(unix)]
    pub(crate) fn validate_models(
        &self,
        implementer: &mut impl Adapter,
        reviewer: &mut impl Adapter,
        timeout: std::time::Duration,
        cancel: &std::sync::atomic::AtomicBool,
        verify_claim: &dyn Fn() -> Result<(), crate::dit::DitError>,
    ) -> Result<(), crate::workflow::WorkflowError> {
        use crate::provider::Request;
        use crate::supervisor::{ExecutionError, execute};
        use crate::workflow::WorkflowError::ProviderCompatibility;

        for (adapter, role) in [
            (implementer as &dyn Adapter, Role::Implement),
            (reviewer as &dyn Adapter, Role::Review),
        ] {
            let capabilities = crate::provider::probe_for_run(adapter, timeout, cancel)
                .map_err(ProviderCompatibility)?;
            capabilities
                .require(role)
                .and_then(|()| {
                    self.current
                        .selection(role)
                        .check_version(&capabilities.version)
                })
                .map_err(|error| ProviderCompatibility(error.into()))?;
        }
        let fixture = tempfile::tempdir()?;
        let preflight = |role, selection: &ModelSelection, adapter: &mut dyn Adapter| {
            let request = Request {
                role,
                checkout: fixture.path(),
                prompt: "This is a synthetic model compatibility check. Do not use tools. Return an affirmative response. When a review schema is present, use an empty findings array.",
            };
            let invocation = adapter.prepare_probed(&request, Some(selection), true)?;
            execute(
                adapter,
                invocation,
                std::time::Duration::from_secs(30),
                cancel,
                |_, _| Ok(()),
            )
            .map_err(|error| match error {
                ExecutionError::Cancelled | ExecutionError::Cleanup { .. } => error,
                _ => ProviderError::ModelUnavailable {
                    provider: selection.provider.as_str(),
                    model: selection.model.clone(),
                }
                .into(),
            })?;
            Ok::<(), ExecutionError>(())
        };
        verify_claim()?;
        preflight(Role::Implement, &self.current.implement, implementer)
            .map_err(ProviderCompatibility)?;
        verify_claim()?;
        preflight(Role::Review, &self.current.review, reviewer).map_err(ProviderCompatibility)
    }
}

pub(crate) fn safe_identifier(value: &str) -> Option<&str> {
    identifier(value).then_some(value)
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/+".contains(&byte))
}

#[cfg(all(unix, test))]
#[path = "model_policy_tests.rs"]
mod tests;
