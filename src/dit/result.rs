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
fn stop_limit_commands_admit_the_next_call_for_every_scope() -> anyhow::Result<()> {
    check_limit_commands(false)
}

#[cfg(all(test, unix))]
#[test]
fn tracker_limit_commands_admit_the_next_call_for_every_scope() -> anyhow::Result<()> {
    const ABSOLUTE_CONFIG: &str = "/example/operator.json";
    const CHILD: &str = "FACTORY_LIMIT_COMMENT_FIXTURE";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "dit::result::tracker_limit_commands_admit_the_next_call_for_every_scope",
            ])
            .env(CHILD, "1")
            .status()?;
        anyhow::ensure!(status.success(), "limit command fixture failed");
        return Ok(());
    }
    crate::commands::set_config(std::path::Path::new(ABSOLUTE_CONFIG));
    check_limit_commands(true)
}

#[cfg(all(test, unix))]
fn check_limit_commands(tracker: bool) -> anyhow::Result<()> {
    use crate::{codex::Codex, limits::Scope, run::RunStatus, store::Store};

    for scope in [
        Scope::Run,
        Scope::Issue,
        Scope::Project,
        Scope::Day,
        Scope::Workspace,
        Scope::WorkspaceDay,
    ] {
        let directory = tempfile::tempdir()?;
        let store = Store::open_for_write(&directory.path().join("state"))?;
        let store = match scope {
            Scope::Workspace => store.with_workspace_limits(serde_json::from_str(
                r#"{"studio":{"total":{"attempts":1}}}"#,
            )?),
            Scope::WorkspaceDay => store.with_workspace_limits(serde_json::from_str(
                r#"{"studio":{"day":{"attempts":1}}}"#,
            )?),
            _ => store.with_limits(serde_json::from_value(serde_json::json!({
                (scope.to_string()): {"attempts": 1}
            }))?),
        };
        let run = store
            .register(TaskRef::new("fixture".into(), 1.try_into()?)?)?
            .id;
        store.connection.execute_batch(
                "INSERT INTO client_workspaces VALUES('studio',NULL,0);
                 INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
                 VALUES('studio','sample','target','app','/example/checkout','project',0);
                 INSERT INTO attempts(run_id,status,started_at,finished_at)
                 VALUES(1,'completed',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
                 INSERT INTO attempt_usage(attempt_id,project) VALUES(1,'project');",
            )?;
        if tracker {
            store.set_status(run, RunStatus::Checking)?;
        }
        assert!(matches!(
            store.admission(run, "project", &Codex::default()),
            Err(crate::store::StoreError::Limit(_))
        ));
        let text = if tracker {
            let next_step = store.failure_action("provider_limit", &store.run(run)?.task, run)?;
            let (comment, status) = Disposition::Failed {
                code: "provider_limit",
                reason: "A provider limit paused the run.",
                next_step: &next_step,
            }
            .evidence(run, None);
            assert_eq!(status, "todo");
            assert!(crate::commands::public_text(&comment));
            assert!(comment.contains("--config \"$FACTORY_CONFIG\""));
            assert!(
                !comment.contains("/example/operator.json")
                    && !comment.contains("/example/checkout")
            );
            store.set_status(run, RunStatus::GateHeld)?;
            comment
        } else {
            store.audit(run)?.stop.unwrap().next_step
        };
        apply_named_raise(&store, run, scope, &text)?;
        store
            .admission(run, "project", &Codex::default())?
            .rollback()?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
fn apply_named_raise(
    store: &crate::store::Store,
    run: RunId,
    scope: crate::limits::Scope,
    text: &str,
) -> anyhow::Result<()> {
    use clap::ValueEnum;

    assert!(
        text.contains("your own terminal") && text.contains("confirm the run ID"),
        "{text}"
    );
    assert!(!text.contains("release-limit"), "{text}");
    let args = text
        .split_once("run raise-limit ")
        .unwrap_or_else(|| panic!("{text}"))
        .1;
    let words: Vec<_> = args.split_once('`').unwrap().0.split_whitespace().collect();
    let [
        id,
        "--scope",
        named_scope,
        "--metric",
        metric,
        "--value",
        value,
        "--operator",
        "\"$OPERATOR\"",
        "--reason",
        "\"$REASON\"",
    ] = words.as_slice()
    else {
        panic!("{text}");
    };
    assert_eq!(id.parse::<RunId>()?.get(), run.get());
    assert_eq!(*named_scope, scope.to_string());
    assert_eq!(*metric, "attempts");
    assert_eq!(*value, "2");
    let named_scope =
        crate::limits::Scope::from_str(named_scope, false).map_err(anyhow::Error::msg)?;
    store.raise_limit(run, named_scope, metric, value, "owner", "continue review")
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
