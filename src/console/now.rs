//! What every run is doing right now, from recorded state only.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use metaphor_factory::{
    audit::{AttemptAudit, RunAudit},
    overlap::Mode,
    queue::{Decision, QueueItem},
    run::{Run, RunId, RunStatus},
    store::Store,
};
use rusqlite::Connection;
use serde_json::Value;

use super::{
    Config,
    html::Html,
    pages::{factory, project_name},
};
use crate::queue_cli;

const NOT_KNOWN: &str = "not known";

struct Moving {
    audit: RunAudit,
    project: Option<(String, String)>,
}

struct Stopped {
    run: Run,
    project: Option<(String, String)>,
    why: String,
}

#[derive(Default)]
struct Floor {
    moving: Vec<Moving>,
    queued: Vec<Stopped>,
    held: Vec<Stopped>,
}

pub(super) fn page(h: &mut Html, config: &Config, path: &Path) -> Result<()> {
    let database = config.database_path();
    let store = database
        .try_exists()?
        .then(|| Store::open_for_read(&database))
        .transpose()?;
    let mut status = queue_cli::Status::default();
    let items = queue_cli::queue_counts(config, &mut status)?;
    let decisions = match &store {
        Some(store) => store.queue_decisions_with_presence(config.approval.as_ref())?,
        None => Vec::new(),
    };
    let floor = match &store {
        Some(store) => collect(config, store, &status, &items, &decisions)?,
        None => Floor::default(),
    };
    h.note(format_args!(
        "Moving now: {} · Waiting on you: {} · Queued: {} · Held: {}",
        floor.moving.len(),
        decisions.len(),
        floor.queued.len(),
        floor.held.len()
    ));
    moving(h, path, store.as_ref(), &floor.moving)?;
    waiting(h, store.as_ref(), &decisions)?;
    stopped(h, "Queued", &floor.queued, "Nothing is queued.");
    stopped(h, "Held", &floor.held, "Nothing is held.");
    shared_work(h, config, store.as_ref())?;
    Ok(())
}

fn collect(
    config: &Config,
    store: &Store,
    status: &queue_cli::Status,
    items: &[QueueItem],
    decisions: &[Decision],
) -> Result<Floor> {
    let queued: BTreeMap<i64, &QueueItem> =
        items.iter().map(|item| (item.run.id.get(), item)).collect();
    let waiting: BTreeSet<i64> = decisions.iter().map(|d| d.item.run.id.get()).collect();
    let mut floor = Floor::default();
    for entry in store.run_page(None, None)? {
        let id = entry.id.get();
        let item = queued.get(&id).copied();
        if waiting.contains(&id) || item.is_some_and(|item| !item.current) {
            continue;
        }
        // Skip finished history without reading its complete evidence.
        let open = matches!(
            entry.recorded_status,
            RunStatus::Implementing
                | RunStatus::Checking
                | RunStatus::Reviewing
                | RunStatus::Cancelling
                | RunStatus::GateHeld
                | RunStatus::TrackerHeld
                | RunStatus::NeedsInput
                | RunStatus::Interrupted
        ) || (entry.recorded_status == RunStatus::Registered
            && (entry.attempted || entry.hold_reason.is_some()));
        if item.is_none() && !open {
            continue;
        }
        let audit = config.audit(store, entry.id)?;
        let state = audit.run.status;
        let pending = item.is_some_and(|item| !item.dispatched) && state == RunStatus::Registered;
        let hold = item
            .and_then(|item| item.hold_reason.as_deref())
            .or(entry.hold_reason.as_deref())
            .or_else(|| status.health_held(id).then_some("health_limit"));
        let running = matches!(
            state,
            RunStatus::Implementing
                | RunStatus::Checking
                | RunStatus::Reviewing
                | RunStatus::Cancelling
        );
        let starting = item.is_some_and(|item| item.dispatched)
            && state == RunStatus::Registered
            && hold.is_none();
        // A dispatched queue entry cannot move without its worker.
        let orphaned = item.is_some_and(|item| item.dispatched) && !status.worker_active;
        let why = if pending && hold.is_none() {
            let why = if status.stopped {
                "The queue is stopped."
            } else if status.worker_active {
                "Waiting for the worker to pick it up."
            } else {
                "No worker is running."
            };
            floor.queued.push(Stopped {
                why: why.into(),
                run: audit.run,
                project: entry.project,
            });
            continue;
        } else if pending {
            held_reason(&audit, hold)
        } else if (running || starting) && !orphaned {
            floor.moving.push(Moving {
                audit,
                project: entry.project,
            });
            continue;
        } else if running || starting {
            "The worker that was running this is gone.".into()
        } else if matches!(
            state,
            RunStatus::GateHeld
                | RunStatus::TrackerHeld
                | RunStatus::NeedsInput
                | RunStatus::Interrupted
        ) || (state == RunStatus::Registered && hold.is_some())
        {
            held_reason(&audit, hold)
        } else {
            continue;
        };
        floor.held.push(Stopped {
            why,
            run: audit.run,
            project: entry.project,
        });
    }
    Ok(floor)
}

fn held_reason(audit: &RunAudit, hold: Option<&str>) -> String {
    if let Some(limit) = &audit.limit_hold
        && hold != Some("operator_paused")
    {
        return format!("A usage limit was reached. {limit}");
    }
    let text = match hold {
        Some("operator_paused") => "You paused it.",
        Some("rate_limited") => "The provider is limiting requests.",
        Some("inputs_changed") => "Its task or rules changed after it was queued.",
        Some("inputs_unavailable") => "Its task or rules cannot be read.",
        Some("dit_claim_lost") => "Another worker took the tracker issue.",
        Some("dit_unavailable") => "The tracker cannot be reached.",
        Some("repository_busy") => "Other work is using the same repository.",
        Some("overlap") => "It would change the same area as other open work.",
        Some("isolation_required") => "It needs an isolated worker.",
        Some("health_limit") => "It is over a code health limit.",
        Some("question") => "It needs an answer from you.",
        Some("exception") => "It needs an exception from you.",
        _ => {
            return audit.stop.as_ref().map_or_else(
                || "The reason is not known.".into(),
                |stop| stop.reason.clone(),
            );
        }
    };
    text.into()
}

/// How long ago a recorded UTC time was, in plain words.
fn since(at: Option<&str>) -> Result<String> {
    let Some(at) = at else {
        return Ok(NOT_KNOWN.into());
    };
    let seconds: Option<i64> = Connection::open_in_memory()?.query_row(
        "SELECT unixepoch() - unixepoch(?1)",
        [at],
        |row| row.get(0),
    )?;
    Ok(match seconds {
        None => NOT_KNOWN.into(),
        Some(s) if s < 60 => "under a minute".into(),
        Some(s) if s < 3600 => format!("{} min", s / 60),
        Some(s) if s < 86_400 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        Some(s) => format!("{} d {} h", s / 86_400, s % 86_400 / 3600),
    })
}

/// The start of the check that has not finished yet, and its name.
fn open_check(store: &Store, id: RunId) -> Result<Option<(String, Option<String>)>> {
    // The newest events are enough: only the latest check can still be open.
    let (end, ..) = store.progress_cursor(id, None)?;
    let events = store.events_after(id, (end - 64).max(0))?;
    Ok(events
        .into_iter()
        .rev()
        .find(|event| {
            matches!(
                event.name.as_str(),
                "gate_started" | "gate_finished" | "baseline_started" | "baseline_finished"
            )
        })
        .filter(|event| event.name.ends_with("_started"))
        .map(|event| (event.observed_at, event.summary)))
}

fn role(attempt: &AttemptAudit) -> &'static str {
    match attempt.role.as_deref() {
        Some("implement") => "Builder",
        Some("review") => "Reviewer",
        Some("plan") => "Planner",
        Some("report") => "Report writer",
        Some("compatibility") => "Compatibility check",
        _ => "Role not known",
    }
}

fn project(target: Option<&(String, String)>) -> String {
    target.map_or_else(|| NOT_KNOWN.into(), |target| project_name(Some(target)))
}

fn run_link(h: &mut Html, id: i64) {
    h.link(&format!("/runs/{id}"), format_args!("Run {id}"));
}

fn moving(h: &mut Html, path: &Path, store: Option<&Store>, rows: &[Moving]) -> Result<()> {
    h.heading("Moving now");
    let Some(store) = store.filter(|_| !rows.is_empty()) else {
        h.note("No run is moving.");
        return Ok(());
    };
    h.markup("<div class=\"cards\">");
    for row in rows {
        let run = &row.audit.run;
        let attempt = row
            .audit
            .attempts
            .last()
            .filter(|attempt| attempt.status == "running");
        let check = if run.status == RunStatus::Checking
            || (attempt.is_none() && store.baseline_open(run)?)
        {
            open_check(store, run.id)?
        } else {
            None
        };
        let stage = match run.status {
            RunStatus::Implementing if store.baseline_open(run)? => "Checking the starting code",
            RunStatus::Implementing => "Building",
            RunStatus::Checking => "Running checks",
            RunStatus::Reviewing => "Reviewing",
            RunStatus::Cancelling => "Stopping",
            _ => "Starting",
        };
        h.markup("<section class=\"card\"><h3>");
        run_link(h, run.id.get());
        h.markup("</h3><small>");
        h.text(format_args!(
            "{} #{} · {}",
            run.task.tracker(),
            run.task.issue(),
            project(row.project.as_ref())
        ));
        h.markup("</small>");
        h.note(stage);
        if let Some(attempt) = attempt {
            h.note(format_args!(
                "{} · {}",
                role(attempt),
                attempt.provider.as_deref().unwrap_or("provider not known")
            ));
        } else if run.status == RunStatus::Checking || check.is_some() {
            h.note("No agent. The Factory is running the checks.");
        } else {
            h.note("Agent not known");
        }
        if let Some(round) = attempt.and_then(|attempt| attempt.round) {
            h.note(format_args!("Review round {round}"));
        }
        if let Some(name) = check.as_ref().and_then(|(_, name)| name.as_deref()) {
            h.note(format_args!("Current check: {name}"));
        }
        let started = attempt
            .map(|attempt| attempt.started_at.as_str())
            .or_else(|| check.as_ref().map(|(at, _)| at.as_str()));
        h.note(format_args!("Time in this step: {}", since(started)?));
        if run.status != RunStatus::Cancelling {
            h.note("To stop it:");
            factory(h, path, &format!("run cancel {}", run.id.get()));
        }
        h.markup("</section>");
    }
    h.markup("</div>");
    Ok(())
}

fn waiting(h: &mut Html, store: Option<&Store>, decisions: &[Decision]) -> Result<()> {
    h.heading("Waiting on you");
    if store.is_none() || decisions.is_empty() {
        h.note("Nothing is waiting on you.");
        return Ok(());
    }
    h.table(&["Run / DIT", "Project", "Waiting for", "Waiting"]);
    for decision in decisions {
        let reason = if decision.technical_plan.is_some() {
            "Your decision on the technical plan"
        } else {
            match decision.reason {
                "approval" => "Your approval of the result",
                "question" => "Your answer to a question",
                "exception" => "Your decision on an exception",
                "changes_required" => "Your decision on review findings",
                "dependency_review" => "Your review of a new dependency",
                "integration_conflict" => "Your help with a merge conflict",
                "publication" => "Publishing the result to the tracker",
                "gate_failure" => "Your decision on a failed check",
                "limit" => "Your decision on a usage limit",
                "architecture_decision" => "Your architecture decision",
                "product_plan" => "Your decision on a product plan",
                _ => "Your decision",
            }
        };
        h.run_row(
            &decision.item.run,
            &[
                &project(decision.project.as_ref()),
                reason,
                &since(decision.waiting_since.as_deref())?,
            ],
        );
    }
    h.end_table();
    h.link("/", "Open Needs you");
    Ok(())
}

fn stopped(h: &mut Html, title: &str, rows: &[Stopped], empty: &str) {
    h.heading(title);
    if rows.is_empty() {
        h.note(empty);
        return;
    }
    h.table(&["Run / DIT", "Project", "Why"]);
    for row in rows {
        h.run_row(&row.run, &[&project(row.project.as_ref()), &row.why]);
    }
    h.end_table();
}

fn shared_work(h: &mut Html, config: &Config, store: Option<&Store>) -> Result<()> {
    h.heading("Shared work");
    if config.overlap.mode == Mode::Off {
        h.note("Not known. The overlap check between tasks is turned off.");
        return Ok(());
    }
    let reports = match store {
        Some(store) => store.overlap_estimates(None)?,
        None => Vec::new(),
    };
    let mut seen = BTreeSet::new();
    for report in &reports {
        let Some(id) = report["run_id"].as_i64() else {
            continue;
        };
        for pair in report["comparisons"].as_array().into_iter().flatten() {
            let area = match pair["estimate"].as_str() {
                Some("same_area") => "change the same area",
                Some("same_contract") => "depend on the same contract",
                _ => continue,
            };
            let other = pair["other_run"].as_i64();
            let pull = pair["pull_request"].as_u64();
            if !seen.insert((
                other.map_or(id, |other| id.min(other)),
                other.map(|other| id.max(other)),
                pull,
            )) {
                continue;
            }
            overlap(h, report, pair, (id, other, pull), area);
        }
    }
    if seen.is_empty() {
        h.note("No shared work is recorded between open runs.");
    }
    Ok(())
}

fn overlap(
    h: &mut Html,
    report: &Value,
    pair: &Value,
    (id, other, pull): (i64, Option<i64>, Option<u64>),
    area: &str,
) {
    h.markup("<section class=\"card\"><p>");
    run_link(h, id);
    h.markup(" and ");
    if let Some(other) = other {
        run_link(h, other);
    } else if let Some(pull) = pull {
        h.text(format_args!("open pull request {pull}"));
    } else {
        h.text("other work");
    }
    h.markup(" ");
    h.text(area);
    h.markup(".</p>");
    if !pair["override"].is_null() {
        h.note("You allowed this overlap.");
    } else if report["held"] == true {
        h.note(format_args!("Run {id} is held for this."));
    } else {
        h.note("This is a warning only.");
    }
    if let Some(order) = pair["order"].as_str() {
        h.note(format_args!("Advice for run {id}: {order}"));
    }
    if report["partial"] == true {
        h.note("The estimate is incomplete.");
    }
    h.markup("</section>");
}
