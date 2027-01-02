use super::{CANCELLED, ExecutionError, INTERRUPTED, PROVIDER, Summary};
use crate::provider::ProviderError;

const START: Summary = (
    "provider",
    "Factory could not find or start the provider program.",
);
const OUTPUT: Summary = (
    "provider",
    "The provider output did not match the expected format.",
);

pub(super) fn execution(error: &ExecutionError) -> Summary {
    match error {
        ExecutionError::Cleanup { .. } => INTERRUPTED,
        ExecutionError::Cancelled => CANCELLED,
        ExecutionError::TimedOut => ("provider", "The provider exceeded its time limit."),
        ExecutionError::Protocol(cause) => protocol(cause),
        ExecutionError::Io(cause)
            if matches!(
                cause.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            START
        }
        ExecutionError::Encoding(_) | ExecutionError::PartialEvent => OUTPUT,
        ExecutionError::OutputLimit => ("provider", "The provider exceeded the output limit."),
        ExecutionError::IncompleteInput => {
            ("provider", "The provider did not receive the full request.")
        }
        ExecutionError::Io(_) | ExecutionError::Record(_) => PROVIDER,
    }
}

const LOST: Summary = (
    "provider",
    "The provider lost its connection to the model service and could not restore it.",
);

pub(super) fn exhausted(error: &crate::store::StoreError) -> Summary {
    match error {
        crate::store::StoreError::Execution(ExecutionError::TimedOut) => (
            "provider",
            "The provider exceeded its time limit and used its retry budget.",
        ),
        crate::store::StoreError::Execution(ExecutionError::Protocol(
            ProviderError::ConnectionLost,
        )) => LOST,
        _ => ("provider", "The provider failed and used its retry budget."),
    }
}

fn protocol(error: &ProviderError) -> Summary {
    use ProviderError as E;
    match error {
        E::Unavailable { .. } => START,
        E::ProbeFailed(_) => (
            "provider",
            "Factory could not identify the installed provider program.",
        ),
        E::ProbeExecution(cause) => execution(cause),
        E::AuthenticationUnavailable
        | E::Compatibility {
            reason: "sign-in required",
            ..
        } => ("provider", "The provider requires sign-in."),
        E::ConnectionLost
        | E::Compatibility {
            reason: "connection lost",
            ..
        } => LOST,
        E::ModelUnavailable { .. } | E::ModelSelection | E::Compatibility { .. } => (
            "provider",
            "The selected model is unavailable or incompatible with this provider.",
        ),
        E::VersionChanged { .. } => (
            "provider",
            "The provider version changed and needs validation.",
        ),
        E::InvalidCompletion { error, .. } => protocol(error),
        E::Malformed(_)
        | E::InvalidField(_)
        | E::InvalidSlice(_)
        | E::Incomplete
        | E::EventOrder => OUTPUT,
        E::ReviewContext
        | E::ReviewOperation
        | E::ToolBoundary
        | E::UnsupportedRole(_)
        | E::Isolation(_) => (
            "provider",
            "The provider could not meet the required role or isolation policy.",
        ),
        E::Failed => PROVIDER,
    }
}
