//! Classify by type before the CLI adds retry advice or hides private evidence.
use crate::{
    approval::ApprovalError, dit::DitError, integration::IntegrationError, store::StoreError,
    workflow::WorkflowError,
};

#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("an interactive operator terminal is required")]
    Terminal,
    #[error("{0}")]
    Confirmation(&'static str),
    #[error("{0}")]
    Evidence(&'static str),
    #[error("{0}")]
    Policy(String),
}

impl Refused {
    fn code(&self) -> &'static str {
        match self {
            Self::Terminal => "operator-required",
            Self::Confirmation(_) => "confirmation",
            Self::Evidence(_) => "evidence",
            Self::Policy(_) => "policy",
        }
    }
}

// Keep the deployment CLI's short error without disclosing the underlying file or program.
pub(crate) fn verification_error(error: &anyhow::Error, message: &'static str) -> anyhow::Error {
    if let Some(Refused::Policy(problem)) = error.downcast_ref::<Refused>() {
        return Refused::Policy(problem.clone()).into();
    }
    if error.is::<Refused>() || error.is::<serde_json::Error>() {
        Refused::Evidence(message).into()
    } else {
        anyhow::anyhow!(message)
    }
}

pub(super) fn classify(error: &anyhow::Error) -> Option<&'static str> {
    if let Some(reason) = error.downcast_ref::<Refused>() {
        return Some(reason.code());
    }
    if error.is::<crate::presence::Refused>() {
        return Some("confirmation");
    }
    error.chain().find_map(cause)
}

// Transparent wrappers can forward source() past the error we need.
fn cause(error: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    if let Some(refused) = error.downcast_ref::<Refused>() {
        return Some(refused.code());
    }
    if let Some(reason) = error.downcast_ref::<WorkflowError>() {
        return match reason {
            WorkflowError::Approval(inner) => cause(inner),
            WorkflowError::Store(inner) => cause(inner),
            WorkflowError::Dit(inner) => cause(inner),
            WorkflowError::Integration(_) => Some("policy"),
            _ => None,
        };
    }
    if let Some(reason) = error.downcast_ref::<IntegrationError>() {
        return match reason {
            IntegrationError::Retry { error, .. } => classify(error),
            IntegrationError::ApprovalState(inner) => cause(inner),
            IntegrationError::Store(inner) => cause(inner),
            IntegrationError::SharedReview(inner) => cause(inner),
            IntegrationError::Approval | IntegrationError::Unpublished => Some("approval-required"),
            IntegrationError::Policy => Some("policy"),
            IntegrationError::Branch => Some("branch"),
            IntegrationError::Remote => Some("remote"),
            IntegrationError::Conflict => Some("conflict"),
            IntegrationError::Evidence | IntegrationError::InvalidMarker => Some("evidence"),
            _ => None,
        };
    }
    if let Some(reason) = error.downcast_ref::<StoreError>() {
        return match reason {
            StoreError::Claim(inner) => cause(inner.as_ref()),
            StoreError::NotRunning(_) | StoreError::WorkerGone(_) => Some("not-running"),
            StoreError::QueueStopped
            | StoreError::QueuePaused(_)
            | StoreError::QueuePauseUnavailable(_) => Some("queue-unavailable"),
            StoreError::Superseded(_) | StoreError::NotFound(_) => Some("run-unavailable"),
            StoreError::RecoveryRequired | StoreError::Resources(..) => Some("recovery-required"),
            _ => None,
        };
    }
    if let Some(reason) = error.downcast_ref::<ApprovalError>() {
        return match reason {
            ApprovalError::Presence(inner) => classify(inner),
            ApprovalError::Store(inner) => cause(inner),
            ApprovalError::Tracker(inner) => cause(inner),
            ApprovalError::FindingConfirmation => Some("confirmation"),
            ApprovalError::MissingOperator => Some("operator-required"),
            ApprovalError::Stale | ApprovalError::PlanMismatch => Some("stale"),
            ApprovalError::Evidence | ApprovalError::Unproven => Some("evidence"),
            ApprovalError::Unresolved(_)
            | ApprovalError::FindingDecided
            | ApprovalError::FindingUnavailable
            | ApprovalError::MissingReview
            | ApprovalError::CompletionRequired
            | ApprovalError::ReadingRequired(_) => Some("approval-required"),
            _ => None,
        };
    }
    match error.downcast_ref::<DitError>()? {
        DitError::Presence(inner) => classify(inner),
        DitError::MutationLock(inner) => cause(inner),
        DitError::StaleClaim | DitError::IssueIdentity => Some("stale"),
        DitError::NotInReview(_) | DitError::DifferentApproval(_) => Some("approval-required"),
        _ => None,
    }
}
