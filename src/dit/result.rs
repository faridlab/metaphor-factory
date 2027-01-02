//! Describe one result consistently on first publication and on retry.
use super::{Disposition, RunId};
use crate::commands::{public_field, tracker as factory};
use crate::handoff::Revision;
#[cfg(unix)]
use crate::run::TaskRef;

impl<'a> Disposition<'a> {
    #[cfg(unix)]
    pub(crate) fn reviewed(blocking: u32, task: &'a TaskRef) -> Self {
        if blocking == 0 {
            Self::ReadyForReview
        } else {
            Self::ChangesRequired(blocking, task)
        }
    }

    #[cfg(unix)]
    pub(crate) fn is_reviewed(self) -> bool {
        matches!(self, Self::ReadyForReview | Self::ChangesRequired(..))
    }

    pub(super) fn evidence(self, id: RunId, tested: Option<&Revision>) -> (String, &'static str) {
        let run = id.get();
        let revision = tested.map_or_else(String::new, |value| {
            format!(" at tested revision {}", value.as_str())
        });
        let (message, status) = match self {
            Self::ReadyForReview => ("is ready for review", "review"),
            #[cfg(unix)]
            Self::ChangesRequired(count, task) => {
                let summary = crate::stop_reason::findings(count);
                let show = factory(&format!("console show {run} --findings"));
                let decide = factory(&format!(
                    "run finding accept {run} \"$FINDING\" --revision {} --operator \"$OPERATOR\" --reason \"$REASON\" --confirm-finding \"$SUMMARY\"",
                    tested.map_or("\"$REVISION\"", Revision::as_str)
                ));
                let register = factory(&format!(
                    "run register --tracker {} --issue {} --supersedes {run}",
                    task.tracker(),
                    task.issue()
                ));
                return (
                    format!(
                        "Factory run {run} requires changes{revision}. [review_findings] {summary} Inspect the findings with `{show}`. To accept a finding and its risk, use `{decide}`. For a fix, return the issue to todo and register a successor with `{register}`."
                    ),
                    "review",
                );
            }
            Self::Failed {
                code,
                reason,
                next_step,
            } => {
                let reason = public_field(reason);
                return (
                    format!(
                        "Factory run {run} did not pass its required steps. [{code}] {reason} {next_step}"
                    ),
                    "todo",
                );
            }
            Self::NeedsInput(message) => (public_field(message), "todo"),
            Self::NotReproduced => (
                "could not reproduce the fault. Please provide a failing example and exact reproduction steps. See the evidence in the run audit",
                "todo",
            ),
            Self::PlanPending => ("needs owner approval of the technical plan", "todo"),
            Self::OwnerStopped => ("was stopped by the owner", "todo"),
        };
        let command = match self {
            Self::NeedsInput(_) => factory(&format!("run questions {run}")),
            Self::PlanPending => factory(&format!("console show {run}")),
            _ => factory(&format!("run attempts {run}")),
        };
        (
            format!(
                "Factory run {run} {message}{revision}. Inspect the local run history with `{command}`."
            ),
            status,
        )
    }
}

#[cfg(all(test, unix))]
#[test]
fn comments_distinguish_results_and_counts() -> anyhow::Result<()> {
    let task = TaskRef::new("fixture".into(), 1.try_into()?)?;
    let revision: Revision = "a".repeat(40).try_into()?;
    let (failure, _) = Disposition::Failed {
        code: "protected_change",
        reason: "A protected file or sensitive path changed: /home/private-marker/check.",
        next_step: "Review the local audit.",
    }
    .evidence("2".parse()?, None);
    assert!(failure.contains("protected_change") && !failure.contains("private-marker"));
    let (question, _) =
        Disposition::NeedsInput("Use /home/private-marker/settings?").evidence("2".parse()?, None);
    assert!(question.contains("run questions 2") && !question.contains("private-marker"));
    for (count, summary) in [
        (0, "is ready for review"),
        (1, "1 unresolved blocking finding."),
        (3, "3 unresolved blocking findings."),
    ] {
        let result = Disposition::reviewed(count, &task);
        let (text, status) = result.evidence("2".parse()?, Some(&revision));
        assert_eq!(status, "review");
        assert!(result.is_reviewed());
        assert!(text.contains(summary) && text.contains(revision.as_str()));
        if count > 0 {
            for command in [
                "console show 2 --findings",
                "run finding accept 2",
                "run register --tracker fixture --issue 1 --supersedes 2",
            ] {
                assert!(text.contains(command));
            }
        }
    }
    Ok(())
}
