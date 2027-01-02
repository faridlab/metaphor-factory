use metaphor_factory::{audit::RunAudit, run::RunStatus, stop_reason::Stop};

const INVALID: &str = "approved (not valid)";

fn problem(stop: Option<&Stop>) -> Option<&str> {
    stop.filter(|stop| stop.code == "approval_invalid")
        .map(|stop| stop.reason.as_str())
}

pub(super) fn invalid(audit: &RunAudit) -> bool {
    problem(audit.stop.as_ref()).is_some()
}

// Detailed views print the full stop immediately after the status.
pub(super) fn label(audit: &RunAudit) -> &'static str {
    if invalid(audit) {
        INVALID
    } else {
        audit.run.status.as_str()
    }
}

pub(super) fn brief(status: RunStatus, stop: Option<&Stop>) -> String {
    problem(stop).map_or_else(
        || status.as_str().to_owned(),
        |reason| format!("{INVALID} · {reason}"),
    )
}

pub(super) fn approval(audit: &RunAudit, attempt: i64, usual: &'static str) -> &'static str {
    if invalid(audit) && audit.attempts.last().is_some_and(|last| last.id == attempt) {
        "Approval (not valid)"
    } else {
        usual
    }
}
