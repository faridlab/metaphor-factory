//! What every run is doing right now, from recorded state only.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use metaphor_factory::{
    audit::{AttemptAudit, RunAudit},
    estimate::{gate_name, rest::Remaining},
    overlap::Mode,
    queue::{Decision, QueueItem},
    run::{Run, RunId, RunStatus},
    spend,
    store::Store,
};
use rusqlite::Connection;

use super::{
    Config,
    data::{self, Words},
    html::Html,
    pages::{factory, project_name},
    work,
};
use crate::queue_cli;

const NOT_KNOWN: &str = "not known";

pub(super) struct Moving {
    pub audit: RunAudit,
    pub project: Option<(String, String)>,
    pub check: Option<(String, Option<String>)>,
    pub baseline: bool,
    pub can_cancel: bool,
}

impl Moving {
    pub fn attempt(&self) -> Option<&AttemptAudit> {
        self.audit
            .attempts
            .last()
            .filter(|attempt| attempt.status == "running")
    }

    pub fn step_start(&self) -> Option<&str> {
        self.check
            .as_ref()
            .map(|(at, _)| at.as_str())
            .or_else(|| self.attempt().map(|a| a.started_at.as_str()))
    }
}

pub(super) struct Stopped {
    pub run: Run,
    pub project: Option<(String, String)>,
    pub reason: Words,
    pub action: Option<String>,
    /// The worker's order among queued runs.
    pub turn: usize,
    pub decision_limit: bool,
    pub since: Option<String>,
}

#[derive(Default)]
pub(super) struct Floor {
    pub queue_stopped: bool,
    pub moving: Vec<Moving>,
    pub queued: Vec<Stopped>,
    pub held: Vec<Stopped>,
    pub decisions: Vec<Decision>,
    pub overlaps: Vec<Overlap>,
}

impl Floor {
    pub fn sentence(&self) -> String {
        self.with_services(0)
    }
    pub fn with_services(&self, services: usize) -> String {
        format!(
            "Moving now: {} · Waiting on you: {} · Queued: {} · Held: {}{}",
            self.moving.len(),
            self.decisions.len() + services,
            self.queued.len(),
            self.held.len(),
            if self.queue_stopped {
                " · Queue stopped"
            } else {
                ""
            }
        )
    }
}

pub(super) fn page(h: &mut Html, config: &Config, path: &Path) -> Result<()> {
    let store = data::read(config)?;
    let floor = collect(config, store.as_ref())?;
    h.note(floor.sentence());
    moving(h, path, &floor.moving)?;
    waiting(h, &floor.decisions)?;
    stopped(h, "Queued", &floor.queued, "Nothing is queued.");
    stopped(h, "Held", &floor.held, "Nothing is held.");
    shared_work(h, config, &floor.overlaps);
    Ok(())
}

// A live queue preview also asks the tracker about repair labels. The
// console can only report holds that the worker has already recorded.
pub(super) fn queue(
    config: &Config,
    store: Option<&Store>,
    decisions: usize,
) -> Result<(queue_cli::Status, Vec<QueueItem>)> {
    let mut status = queue_cli::Status::recorded(config);
    let Some(store) = store else {
        return Ok((status, Vec::new()));
    };
    status.stopped |= store.queue_stopped()?;
    status.worker_active = store.queue_worker_active()?;
    status.decisions = decisions;
    let items = store.queue_items_with_presence(config.approval.as_ref())?;
    status.count(&items);
    Ok((status, items))
}

pub(super) fn overview(
    config: &Config,
    store: Option<&Store>,
) -> Result<(Floor, Option<Remaining>, serde_json::Value)> {
    let floor = collect(config, store)?;
    let history = store
        .filter(|_| !floor.moving.is_empty())
        .map(Remaining::load);
    let report = spend::report(
        store,
        None,
        None,
        &config.provider_limits,
        &config.providers,
    )?;
    Ok((floor, history, report))
}

/// The worker's order, and whether a run passes the limit of open decisions.
fn turns(store: &Store) -> Result<BTreeMap<i64, (usize, bool)>> {
    Ok(store
        .queued_requests()?
        .iter()
        .enumerate()
        .map(|(turn, request)| (request.run.get(), (turn, request.hotfix || request.repair)))
        .collect())
}

fn running(state: RunStatus) -> bool {
    matches!(
        state,
        RunStatus::Implementing
            | RunStatus::Checking
            | RunStatus::Reviewing
            | RunStatus::Cancelling
    )
}

pub(super) fn collect(config: &Config, store: Option<&Store>) -> Result<Floor> {
    let mut decisions = data::decisions(config, store)?;
    decisions.retain(|d| config.includes_project(d.project.as_ref()));
    let (status, items) = queue(config, store, decisions.len())?;
    let mut floor = Floor {
        queue_stopped: status.stopped,
        ..Floor::default()
    };
    let Some(store) = store else {
        return Ok(floor);
    };
    let queued: BTreeMap<i64, &QueueItem> =
        items.iter().map(|item| (item.run.id.get(), item)).collect();
    let waiting: BTreeSet<i64> = decisions.iter().map(|d| d.item.run.id.get()).collect();
    let turns = turns(store)?;
    for entry in store.run_page(None, None)? {
        if !config.includes_project(entry.project.as_ref()) {
            continue;
        }
        let id = entry.id.get();
        let item = queued.get(&id).copied();
        if waiting.contains(&id) || item.is_some_and(|item| !item.current) {
            continue;
        }
        if item.is_none() && !open(&entry) {
            continue;
        }
        let audit = config.audit(store, entry.id)?;
        let state = audit.run.status;
        let pending = item.is_some_and(|item| !item.dispatched) && state == RunStatus::Registered;
        let hold = item
            .and_then(|item| item.hold_reason.as_deref())
            .or(entry.hold_reason.as_deref());
        let running = running(state);
        let starting = item.is_some_and(|item| item.dispatched)
            && state == RunStatus::Registered
            && hold.is_none();
        // A dispatched queue entry cannot move without its worker.
        let orphaned = item.is_some_and(|item| item.dispatched) && !status.worker_active;
        if pending && hold.is_none() {
            let (turn, passes) = turns.get(&id).copied().unwrap_or((usize::MAX, false));
            let full = !passes
                && config
                    .decision_limits
                    .full(&decisions, entry.project.as_ref());
            let reason = queue_reason(&status, full);
            floor.queued.push(Stopped {
                action: None,
                turn,
                decision_limit: full,
                reason,
                run: audit.run,
                project: entry.project,
                since: None,
            });
            continue;
        }
        if (running || starting) && !orphaned {
            floor.moving.push(moving_run(store, audit, entry.project)?);
            continue;
        }
        let reason = if running || starting {
            work::WORKER_GONE
        } else if pending
            || matches!(
                state,
                RunStatus::GateHeld
                    | RunStatus::TrackerHeld
                    | RunStatus::NeedsInput
                    | RunStatus::Interrupted
            )
            || (state == RunStatus::Registered && hold.is_some())
        {
            work::hold(&audit, hold).unwrap_or(Words::new("unknown", "The reason is not known."))
        } else {
            continue;
        };
        let since = if state == entry.recorded_status && state != RunStatus::Registered && !orphaned
        {
            let record = store.stage_record(entry.id)?;
            record
                .stopped_at
                .or_else(|| record.changed_at.map(|s| s.to_string()))
        } else {
            None
        };
        floor.held.push(Stopped {
            turn: usize::MAX,
            decision_limit: false,
            action: held_command(store, &audit)?,
            reason,
            run: audit.run,
            project: entry.project,
            since,
        });
    }
    floor.decisions = decisions;
    if config.overlap.mode != Mode::Off {
        floor.overlaps = overlaps(store, &floor.held)?;
    }
    Ok(floor)
}

fn held_command(store: &Store, audit: &RunAudit) -> Result<Option<String>> {
    if audit
        .stop
        .as_ref()
        .is_some_and(|stop| stop.code == "secret")
    {
        return Ok(Some(format!("run attempts {}", audit.run.id.get())));
    }
    Ok(store
        .next_command(audit)?
        .map(metaphor_factory::stop_reason::NextCommand::args))
}

fn open(entry: &metaphor_factory::audit::RunEntry) -> bool {
    matches!(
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
        && (entry.attempted || entry.hold_reason.is_some()))
}

fn queue_reason(status: &queue_cli::Status, full: bool) -> Words {
    if status.stopped {
        Words::new("stopped", "The queue is stopped.")
    } else if !status.worker_active {
        Words::new("no_worker", "No worker is running.")
    } else if full {
        Words::new(
            "decision_limit",
            "Waiting until you decide on other runs. Too many decisions are open.",
        )
    } else {
        Words::new(
            "waiting_for_worker",
            "Waiting for the worker to pick it up.",
        )
    }
}

fn moving_run(store: &Store, audit: RunAudit, project: Option<(String, String)>) -> Result<Moving> {
    let baseline = store.baseline_open(&audit.run)?;
    let check = if audit.run.status == RunStatus::Checking || baseline {
        open_check(store, audit.run.id)?
    } else {
        None
    };
    Ok(Moving {
        can_cancel: audit.cancel_requested_at.is_none()
            && store.stage_record(audit.run.id)?.can_cancel,
        audit,
        project,
        baseline,
        check,
    })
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
    let mut cursor = 0;
    let mut pending = Vec::new();
    loop {
        let events = store.events_after(id, cursor)?;
        let full = events.len() == 64;
        for event in events {
            cursor = event.id;
            match event.name.as_str() {
                "gate_started" | "baseline_started" => {
                    pending.push((event.observed_at, event.summary));
                }
                "gate_finished" | "baseline_finished" => {
                    if let Some(index) = pending.iter().rposition(|(_, name)| {
                        name.as_deref().map(gate_name) == event.summary.as_deref().map(gate_name)
                    }) {
                        pending.remove(index);
                    } else if !matches!(event.result.as_deref(), Some("skipped" | "reused")) {
                        let _ = pending.pop();
                    }
                }
                _ => {}
            }
        }
        if !full {
            return Ok(pending.pop());
        }
    }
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

fn moving(h: &mut Html, path: &Path, rows: &[Moving]) -> Result<()> {
    h.heading("Moving now");
    if rows.is_empty() {
        h.note("No run is moving.");
        return Ok(());
    }
    h.markup("<div class=\"cards\">");
    for row in rows {
        let run = &row.audit.run;
        let attempt = row.attempt();
        let check = &row.check;
        let stage = match run.status {
            RunStatus::Implementing if row.baseline => "Checking the starting code",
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
        let started = row.step_start();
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

fn waiting(h: &mut Html, decisions: &[Decision]) -> Result<()> {
    h.heading("Waiting on you");
    if decisions.is_empty() {
        h.note("Nothing is waiting on you.");
        return Ok(());
    }
    h.table(&["Run / DIT", "Project", "Waiting for", "Waiting"]);
    for decision in decisions {
        let reason = data::meaning(decision).sentence;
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
        let why = match row.reason.code {
            "operator_paused" => "You paused it.",
            "rate_limited" => "The provider is limiting requests.",
            "inputs_changed" => "Its task or rules changed after it was queued.",
            "inputs_unavailable" => "Its task or rules cannot be read.",
            "dit_claim_lost" => "Another worker took the tracker issue.",
            "dit_unavailable" => "The tracker cannot be reached.",
            "repository_busy" => "Other work is using the same repository.",
            "overlap" => "It would change the same area as other open work.",
            "workspace_rules" => "Check workspace guidance and the allowed write paths.",
            "isolation_required" => "It needs an isolated worker.",
            "gate" => "A mandatory quality gate did not pass.",
            _ => row.reason.sentence,
        };
        h.run_row(&row.run, &[&project(row.project.as_ref()), why]);
    }
    h.end_table();
}

pub(super) const NOT_CHECKED: &str = "Not known. The overlap check between tasks is turned off.";

pub(super) struct Overlap {
    pub id: i64,
    pub other: Option<i64>,
    pub pull: Option<u64>,
    pub area: &'static str,
    pub held: bool,
    allowed: bool,
    pub order: Option<String>,
    partial: bool,
}

pub(super) fn overlaps(store: &Store, held: &[Stopped]) -> Result<Vec<Overlap>> {
    let reports = store.overlap_estimates(None)?;
    let mut seen = BTreeMap::new();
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
            let key = (
                other.map_or(id, |other| id.min(other)),
                other.map(|other| id.max(other)),
                pull,
            );
            let allowed = !pair["override"].is_null();
            let blocked = !allowed
                && report["held"] == true
                && held
                    .iter()
                    .any(|item| item.run.id.get() == id && item.reason.code == "overlap");
            let item = Overlap {
                id,
                other,
                pull,
                area,
                held: blocked,
                allowed,
                order: pair["order"].as_str().map(str::to_owned),
                partial: report["partial"] == true,
            };
            if blocked {
                seen.insert(key, item);
            } else {
                seen.entry(key).or_insert(item);
            }
        }
    }
    Ok(seen.into_values().collect())
}

fn shared_work(h: &mut Html, config: &Config, rows: &[Overlap]) {
    h.heading("Shared work");
    if config.overlap.mode == Mode::Off {
        h.note(NOT_CHECKED);
    } else if rows.is_empty() {
        h.note("No shared work is recorded between open runs.");
    }
    for row in rows {
        overlap(h, row);
    }
}

fn overlap(h: &mut Html, row: &Overlap) {
    let id = row.id;
    h.markup("<section class=\"card\"><p>");
    run_link(h, id);
    h.markup(" and ");
    if let Some(other) = row.other {
        run_link(h, other);
    } else if let Some(pull) = row.pull {
        h.text(format_args!("open pull request {pull}"));
    } else {
        h.text("other work");
    }
    h.markup(" ");
    h.text(row.area);
    h.markup(".</p>");
    if row.allowed {
        h.note("You allowed this overlap.");
    } else if row.held {
        h.note(format_args!("Run {id} is held for this."));
    } else {
        h.note("This is a warning only.");
    }
    if let Some(order) = &row.order {
        h.note(format_args!("Advice for run {id}: {order}"));
    }
    if row.partial {
        h.note("The estimate is incomplete.");
    }
    h.markup("</section>");
}
