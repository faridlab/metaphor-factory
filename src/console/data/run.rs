use super::{
    Clock, Config, Cost, Identity, List, Path, RunAudit, RunId, Serialize, Store, Words, command,
    decisions::OwnerDecision,
    forecast::{Forecast, forecast},
    options::{self, Choice},
    status::{self as data_status, Reason},
    steps::{self, Checks, Step},
    stuck,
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
    commands: Vec<Action>,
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
    held: Option<Reason>,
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
    let checks = Checks::read(store, &audit, &events, clock)?;
    let decision = context
        .waiting
        .as_ref()
        .map(|item| {
            OwnerDecision::new(
                &options::Context {
                    history: Some(&context.history),
                    config,
                    store,
                    path,
                    item,
                    audit: &audit,
                    action: &context.action,
                    next: context.next.as_ref(),
                    passed: checks.passed,
                },
                clock,
            )
        })
        .transpose()?;
    let held = context
        .place
        .held
        .filter(|_| !work::closed(audit.run.status, &context.record))
        .map(|words| Reason::new(config, store, id, words))
        .transpose()?;
    let findings = findings(&audit, summaries, decision.as_ref())?;
    let run = summary(&audit, &context, clock, decision, held);
    let active = run.state.code == "moving";
    let cancel = active && context.record.can_cancel && audit.cancel_requested_at.is_none();
    let mut steps = steps::list(context.planned, &audit, &checks, clock, active);
    let secret = audit
        .stop
        .as_ref()
        .is_some_and(|stop| stop.code == "secret");
    if !context.record.replaced {
        for mut failure in stuck::read(store, &audit, clock, &events)? {
            if let Some(step) = steps
                .items
                .iter_mut()
                .find(|step| step.description.code == failure.code)
            {
                failure.options = Some(if secret {
                    Vec::new()
                } else {
                    options::stuck(path, id.get(), cancel)
                });
                step.stuck = Some(failure);
            }
        }
    }
    let action = context
        .action
        .as_ref()
        .ok()
        .and_then(Option::as_deref)
        .filter(|_| {
            audit.run.status == RunStatus::ReportReady || !store.active_run(id).unwrap_or(true)
        });
    Ok(Detail {
        run,
        steps,
        findings,
        evidence: evidence(
            &audit,
            &checks,
            clock,
            context.action.as_ref().err().map(String::as_str),
        ),
        messages: messages(&context.messages, &audit, clock),
        commands: if secret {
            Vec::new()
        } else {
            commands(path, &audit, cancel, action, context.next)
        },
    })
}

fn summary(
    audit: &RunAudit,
    context: &pages::RunContext,
    clock: &Clock,
    decision: Option<OwnerDecision>,
    held: Option<Reason>,
) -> Summary {
    let run = &audit.run;
    let record = &context.record;
    let closed = work::closed(run.status, record);
    let place = &context.place;
    let state = if closed {
        Words::new("cancelled", "Cancelled or replaced.")
    } else if decision.is_some() {
        Words::new("waiting_on_owner", "Waits for your decision.")
    } else if matches!(run.status, RunStatus::Failed | RunStatus::NotReproduced) {
        Words::new("failed", "This run failed.")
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
    let finished = matches!(state.code, "done" | "cancelled" | "failed");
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
        stage: (!closed).then(|| data_status::stage(place.stage)),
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
    id: String,
    decider: Option<&'static str>,
    options: Option<Vec<Choice>>,
    title: String,
    severity: &'static str,
    state: &'static str,
    sentence: Option<&'static str>,
}

fn findings(
    audit: &RunAudit,
    mut rows: Vec<FindingSummary>,
    decision: Option<&OwnerDecision>,
) -> anyhow::Result<List<Finding>> {
    let response = decision.map(|d| &d.response);
    if let Some(reply) = response {
        for extra in &reply.rows {
            if !rows.iter().any(|f| f.id == extra.id) {
                rows.push(FindingSummary {
                    id: extra.id.clone(),
                    severity: extra.severity.clone(),
                    title: extra.title.clone(),
                    status: extra.status.clone(),
                });
            }
        }
    }
    let review = audit.review.as_ref();
    let total = usize::try_from(review.map_or(0, |r| r.findings))?.max(rows.len());
    if rows.len() > 10
        && let Some(reply) = response
    {
        // Keep the displayed findings aligned with the decision's first ten choices.
        rows.sort_by_key(|row| {
            reply
                .rows
                .iter()
                .position(|f| f.id == row.id)
                .unwrap_or(usize::MAX)
        });
        rows.truncate(10);
    }
    let items = rows
        .into_iter()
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
                    review.is_some_and(|r| {
                        decision.attempt == r.attempt
                            && decision.revision == r.revision
                            && decision.policy == r.policy
                    }) && decision.finding == row.id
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
            let options = response.and_then(|r| r.findings.get(&row.id)).cloned();
            let decider = options.as_ref().map(|_| {
                if audit.team.as_ref().is_some_and(|t| t.disputed(&row.id)) {
                    "You decide: the reviewer and the builder disagree."
                } else {
                    "You decide."
                }
            });
            Some(Finding {
                id: if options::finding_id(&row.id) {
                    row.id
                } else {
                    "[withheld]".into()
                },
                options,
                decider,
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
    Ok(List { items, total })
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
    topic: Option<String>,
    reply_to: Option<usize>,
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
                topic: row["topic"]
                    .as_str()
                    .filter(|topic| {
                        topic
                            .strip_prefix("finding:")
                            .is_none_or(options::finding_id)
                    })
                    .and_then(console_text),
                reply_to: rows
                    .iter()
                    .position(|m| m["id"] == row["reply_to"])
                    .map(|i| i + 1),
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
struct Action {
    sentence: &'static str,
    label: String,
    command: String,
}

fn commands(
    path: &Path,
    audit: &RunAudit,
    cancel: bool,
    action: Option<&str>,
    next: Option<NextCommand>,
) -> Vec<Action> {
    let number = audit.run.id.get();
    let mut commands = Vec::new();
    let mut add = |label: &str, sentence, args: &str| {
        commands.push(Action {
            label: label.to_owned(),
            sentence,
            command: command(path, args),
        });
    };
    add(
        "Show the findings",
        "Reads the run and its review findings.",
        &format!("console show {number} --findings"),
    );
    add(
        "Follow the run",
        "Prints recorded activity and follows new events.",
        &format!("console follow {number}"),
    );
    if let Some(args) = action {
        let (label, sentence) = if audit.run.status == RunStatus::ReportReady {
            ("Show the report", "Reads the local report.")
        } else if args.contains(" --plan ") {
            (
                "Approve",
                "Confirms the technical plan and permits a fresh dispatch.",
            )
        } else {
            ("Approve", "Records approval of the reviewed revision.")
        };
        add(label, sentence, args);
    }
    if let Some(command) = next {
        let text = match &command {
            NextCommand::Limit(id, guidance) => {
                for option in guidance.options(*id) {
                    add(
                        &option.label,
                        "Use your own terminal and confirm the run ID.",
                        &option.args,
                    );
                }
                None
            }
            NextCommand::Resume(_) => Some(("Resume the run", "Removes the manual pause.")),
            NextCommand::Questions(_) => Some((
                "Show the questions",
                "Reads the recorded questions and answers.",
            )),
            NextCommand::Findings(_) => None,
        };
        if let Some((label, sentence)) = text {
            add(label, sentence, &command.args());
        }
    }
    if cancel {
        add(
            "Cancel the run",
            "Asks the active worker to stop this run.",
            &format!("run cancel {number}"),
        );
    }
    commands
}
