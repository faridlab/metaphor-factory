use super::{
    Clock, Config, Cost, Identity, List, Path, RunAudit, RunId, Serialize, Store, Words, command,
    decisions::OwnerDecision,
    forecast::{Forecast, forecast},
    steps::{self, Checks, Step},
};
use crate::console::{pages, status, work};
use metaphor_factory::{
    commands::console_text, findings::FindingSummary, run::RunStatus, stop_reason::NextCommand,
};

#[derive(Serialize)]
pub(super) struct Detail {
    run: Summary,
    steps: List<Step>,
    findings: List<Finding>,
    evidence: List<Evidence>,
    messages: Messages,
    commands: Vec<Command>,
}

#[derive(Serialize)]
struct Summary {
    #[serde(flatten)]
    identity: Identity,
    state: Words,
    stage: Option<Words>,
    started_at: Option<String>,
    finished_at: Option<String>,
    elapsed_seconds: Option<i64>,
    #[serde(flatten)]
    forecast: Forecast,
    cost: Cost,
    held: Option<Words>,
    decision: Option<OwnerDecision>,
}

pub(super) fn detail(
    config: &Config,
    path: &Path,
    store: &Store,
    id: RunId,
    clock: &Clock,
) -> anyhow::Result<Detail> {
    let pages::Detail {
        audit,
        events,
        summaries,
    } = pages::collect(config, store, id, 0)?;
    let context = pages::run_context(config, store, &audit)?;
    let run = summary(path, &audit, &context, clock);
    let checks = Checks::read(store, &audit, &events, clock)?;
    let active = run.state.code == "moving";
    let cancel = active && context.record.can_cancel && audit.cancel_requested_at.is_none();
    Ok(Detail {
        run,
        steps: steps::list(context.planned, &audit, &checks, clock, active),
        findings: findings(&audit, &summaries)?,
        evidence: evidence(
            &audit,
            &checks,
            clock,
            context.action.as_ref().err().map(String::as_str),
        ),
        messages: messages(&context.messages, &audit, clock),
        commands: commands(
            path,
            &audit,
            cancel,
            context.action.ok().flatten().as_deref(),
            context.next,
        ),
    })
}

fn summary(path: &Path, audit: &RunAudit, context: &pages::RunContext, clock: &Clock) -> Summary {
    let run = &audit.run;
    let record = &context.record;
    let closed = work::closed(run.status, record);
    let place = &context.place;
    let decision = context
        .waiting
        .as_ref()
        .map(|item| OwnerDecision::new(item, path, clock));
    let held = place.held.filter(|_| !closed);
    let state = if closed {
        Words::new("cancelled", "Cancelled or replaced.")
    } else if decision.is_some() {
        Words::new("waiting_on_owner", "Waits for your decision.")
    } else if held.is_some() {
        Words::new("held", "The Factory has stopped this run.")
    } else if place.stage == work::Stage::Done {
        Words::new("done", "Done.")
    } else if run.status == RunStatus::Registered && record.dispatched != Some(true) {
        Words::new("waiting", "Waiting to start.")
    } else {
        Words::new("moving", "Work is in progress.")
    };
    let start = steps::first(audit);
    let finished = matches!(state.code, "done" | "cancelled");
    let end = if !finished || record.replaced {
        None
    } else if run.status == RunStatus::Approved {
        audit
            .approvals
            .last()
            .and_then(|a| clock.seconds(&a.recorded_at))
    } else {
        record
            .changed_at
            .or_else(|| clock.seconds(audit.attempts.last()?.finished_at.as_deref()?))
    };
    let finished_at = end.and_then(|at| clock.unix(at));
    let elapsed_seconds = if finished {
        end.zip(start.and_then(|at| clock.seconds(at)))
            .and_then(|(until, from)| until.checked_sub(from))
            .filter(|&s| s >= 0)
    } else {
        start.and_then(|at| clock.elapsed(at, None))
    };
    Summary {
        identity: Identity::new(run, context.entry.project.as_ref()),
        state,
        stage: (!closed).then(|| place.stage.words()),
        started_at: start.and_then(|at| clock.time(at)),
        finished_at,
        elapsed_seconds,
        forecast: forecast(&context.history, run),
        cost: Cost::run(audit),
        held,
        decision,
    }
}

#[derive(Serialize)]
struct Finding {
    title: String,
    severity: &'static str,
    state: &'static str,
    sentence: Option<&'static str>,
}

fn findings(audit: &RunAudit, rows: &[FindingSummary]) -> anyhow::Result<List<Finding>> {
    let Some(review) = &audit.review else {
        return Ok(List::empty());
    };
    let items = rows
        .iter()
        .filter_map(|row| {
            let severity = match row.severity.as_str() {
                "critical" | "major" => "high",
                "minor" => "medium",
                "nit" => "low",
                _ => return None,
            };
            let disposition = audit
                .finding_decisions
                .iter()
                .find(|decision| {
                    decision.attempt == review.attempt
                        && decision.revision == review.revision
                        && decision.policy == review.policy
                        && decision.finding == row.id
                })
                .map_or(row.status.as_str(), |decision| {
                    decision.disposition.as_str()
                });
            let sentence = match disposition {
                "accepted" => Some("The owner accepted this finding."),
                "rejected" => Some("The owner rejected this finding."),
                "fixed" => Some("The change fixed this finding."),
                _ => None,
            };
            Some(Finding {
                title: console_text(&row.title).unwrap_or_else(|| "[withheld]".into()),
                severity,
                state: if sentence.is_some() {
                    "settled"
                } else {
                    "open"
                },
                sentence,
            })
        })
        .collect();
    Ok(List {
        items,
        total: usize::try_from(review.findings)?,
    })
}

#[derive(Serialize)]
struct Evidence {
    kind: &'static str,
    sentence: String,
    passed: Option<bool>,
    recorded_at: Option<String>,
}

fn evidence(
    audit: &RunAudit,
    checks: &Checks,
    clock: &Clock,
    refusal: Option<&str>,
) -> List<Evidence> {
    let mut items = Vec::new();
    if checks.recorded {
        items.push(Evidence {
            kind: "checks",
            sentence: match checks.passed {
                Some(true) => "The recorded checks passed.",
                Some(false) => "A check failed.",
                None => "Check activity was recorded.",
            }
            .into(),
            passed: checks.passed,
            recorded_at: checks.at.clone(),
        });
    }
    if let Some(review) = &audit.review {
        let passed = review.blocking_findings == 0;
        let recorded_at = audit
            .attempts
            .iter()
            .find(|a| a.id == review.attempt)
            .and_then(|a| a.finished_at.as_deref())
            .and_then(|at| clock.time(at));
        items.push(Evidence {
            kind: "review",
            sentence: if passed {
                "No blocking findings remain."
            } else {
                "Blocking findings remain."
            }
            .into(),
            passed: Some(passed),
            recorded_at,
        });
    }
    if let Some(approval) = audit.approvals.last() {
        let passed = if status::invalid(audit) {
            Some(false)
        } else if audit.run.status == RunStatus::Approved {
            Some(true)
        } else {
            None
        };
        items.push(Evidence {
            kind: "approval",
            sentence: if passed == Some(false) {
                "The approval is no longer valid."
            } else {
                "An approval was recorded."
            }
            .into(),
            passed,
            recorded_at: clock.time(&approval.recorded_at),
        });
    }
    if let Some(sentence) = refusal {
        items.push(Evidence {
            kind: "approval",
            sentence: sentence.to_owned(),
            passed: Some(false),
            recorded_at: None,
        });
    }
    items.into_iter().collect()
}

#[derive(Serialize)]
struct Message {
    id: usize,
    kind: String,
    sender: String,
    receiver: String,
    reason: Option<String>,
    settled: bool,
    created_at: Option<String>,
}

#[derive(Serialize)]
struct Messages {
    #[serde(flatten)]
    list: List<Message>,
    open_disagreements: u32,
}

fn messages(rows: &[serde_json::Value], audit: &RunAudit, clock: &Clock) -> Messages {
    let list = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let field = |key: &str| {
                row[key]
                    .as_str()
                    .and_then(console_text)
                    .unwrap_or_else(|| "[withheld]".into())
            };
            Message {
                id: index + 1,
                kind: field("kind"),
                sender: field("sender"),
                receiver: field("receiver"),
                reason: row["reason"].as_str().and_then(console_text),
                settled: !row["settled"].is_null(),
                created_at: row["created_at"].as_str().and_then(|at| clock.time(at)),
            }
        })
        .collect();
    Messages {
        list,
        open_disagreements: audit
            .team
            .as_ref()
            .map_or(0, |team| team.open_disagreements),
    }
}

#[derive(Serialize)]
struct Command {
    label: &'static str,
    command: String,
}

fn commands(
    path: &Path,
    audit: &RunAudit,
    cancel: bool,
    action: Option<&str>,
    next: Option<NextCommand>,
) -> Vec<Command> {
    let number = audit.run.id.get();
    let mut commands = Vec::new();
    let mut add = |label, args: &str| {
        commands.push(Command {
            label,
            command: command(path, args),
        });
    };
    add(
        "Show the findings",
        &format!("console show {number} --findings"),
    );
    add("Follow the run", &format!("console follow {number}"));
    if let Some(args) = action {
        let label = if audit.run.status == RunStatus::ReportReady {
            "Show the report"
        } else {
            "Approve"
        };
        add(label, args);
    }
    if let Some(command) = next {
        let label = match command {
            NextCommand::ReleaseLimit(_) => Some("Release the limit"),
            NextCommand::Resume(_) => Some("Resume the run"),
            NextCommand::Questions(_) => Some("Show the questions"),
            NextCommand::Findings(_) => None,
        };
        if let Some(label) = label {
            add(label, &command.args());
        }
    }
    if cancel {
        add("Cancel the run", &format!("run cancel {number}"));
    }
    commands
}
