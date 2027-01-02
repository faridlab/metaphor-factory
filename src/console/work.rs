//! Show every run as a card under the stage it has reached.
use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::Result;
use metaphor_factory::{
    audit::{RunAudit, RunEntry, StageRecord},
    queue::{self, Decision},
    run::{Run, RunStatus},
    store::Store,
};

use super::{
    Config,
    data::{self, Agent, Words},
    html::Html,
    pages::project_name,
};

pub(super) const WORKER_GONE: Words =
    Words::new("worker_gone", "The worker that was running this is gone.");
const CARDS: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Waiting,
    Progress,
    Checks,
    Review,
    Approval,
    Done,
}
pub(super) const STAGES: [Stage; 6] = [
    Stage::Waiting,
    Stage::Progress,
    Stage::Checks,
    Stage::Review,
    Stage::Approval,
    Stage::Done,
];

impl Stage {
    pub fn words(self) -> Words {
        match self {
            Self::Waiting => Words::new("waiting", "Waiting to start"),
            Self::Progress => Words::new("in_progress", "In progress"),
            Self::Checks => Words::new("checks", "Checks"),
            Self::Review => Words::new("review", "Review"),
            Self::Approval => Words::new("approval", "Your approval"),
            Self::Done => Words::new("done", "Done"),
        }
    }
}

pub(super) struct Card {
    pub run: Run,
    pub project: Option<(String, String)>,
    pub seconds: Option<i64>,
    pub updated: Option<i64>,
    pub agent: Agent,
    pub held: Option<Words>,
    pub decision: Option<Words>,
    pub risk: Option<&'static str>,
    page_hold: Option<&'static str>,
    note: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct Column {
    // Held work comes first so that the card limit never hides it.
    held: Vec<Card>,
    moving: Vec<Card>,
    pub total: usize,
    held_total: usize,
}

impl Column {
    pub fn cards(self) -> impl Iterator<Item = Card> {
        self.held.into_iter().chain(self.moving).take(CARDS)
    }

    fn add(&mut self, card: Card) {
        self.total += 1;
        let list = if card.page_hold.is_some() || card.decision.is_some() {
            self.held_total += usize::from(card.page_hold.is_some());
            &mut self.held
        } else {
            &mut self.moving
        };
        if list.len() < CARDS {
            list.push(card);
        }
    }
}

// Built-in links distinguish projects with the same name in two workspaces.
fn key((workspace, project): &(String, String)) -> String {
    let mut key = String::new();
    for byte in workspace.bytes().chain([0]).chain(project.bytes()) {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

pub(super) fn page(
    h: &mut Html,
    config: &Config,
    store: Option<&Store>,
    selected: Option<&str>,
) -> Result<()> {
    let Some(store) = store else {
        h.note("No work recorded. Use run register to link a DIT issue.");
        return Ok(());
    };
    let Board {
        projects,
        columns,
        closed,
        ..
    } = collect(
        config,
        Some(store),
        |_| true,
        |target| selected.is_none_or(|wanted| target.map(key).as_deref() == Some(wanted)),
    )?;
    filter(h, &projects, selected);
    board(h, columns);
    if closed > 0 {
        h.markup("<p>");
        h.text(format_args!(
            "Cancelled or replaced runs not shown: {closed}. "
        ));
        h.link("/runs", "See all runs");
        h.markup("</p>");
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Board {
    pub projects: BTreeMap<String, (String, String)>,
    pub columns: [Column; 6],
    pub closed: usize,
    pub replaced: usize,
}

pub(super) fn collect(
    config: &Config,
    store: Option<&Store>,
    include: impl Fn(&Card) -> bool,
    matches: impl Fn(Option<&(String, String)>) -> bool,
) -> Result<Board> {
    let mut board = Board::default();
    let Some(store) = store else { return Ok(board) };
    let decisions = data::decisions(config, Some(store))?;
    let waiting: BTreeMap<_, _> = decisions
        .iter()
        .map(|item| (item.item.run.id.get(), item))
        .collect();
    for entry in store.run_page(None, None)? {
        if let Some(project) = &entry.project {
            board
                .projects
                .entry(key(project))
                .or_insert_with(|| project.clone());
        }
        if !config.includes_project(entry.project.as_ref()) || !matches(entry.project.as_ref()) {
            continue;
        }
        let record = store.stage_record(entry.id)?;
        if closed(entry.recorded_status, &record) {
            board.closed += 1;
            board.replaced += usize::from(record.replaced);
            continue;
        }
        let decision = waiting.get(&entry.id.get()).copied();
        let (run, agent, place) = if entry.recorded_status == RunStatus::Registered
            && !entry.attempted
            && record.dispatched != Some(true)
        {
            let hold = entry.hold_reason.as_deref().map(queue_hold);
            (
                store.run(entry.id)?,
                Agent::default(),
                Place::new(Stage::Waiting, hold, None, decision),
            )
        } else {
            let audit = config.audit(store, entry.id)?;
            if closed(audit.run.status, &record) {
                board.closed += 1;
                board.replaced += usize::from(record.replaced);
                continue;
            }
            let place = place(store, &audit, &entry, &record, decision)?;
            let agent =
                Agent::from_attempt(audit.attempts.last().filter(|a| a.status == "running"));
            (audit.run, agent, place)
        };
        let seconds = if run.status == RunStatus::Approved {
            record.approval_seconds
        } else if run.status == entry.recorded_status {
            record.status_seconds
        } else {
            None
        };
        let card = Card {
            run,
            project: entry.project,
            seconds,
            updated: record.changed_at,
            agent,
            held: place.held,
            decision: decision.map(data::meaning),
            risk: decision.map(|item| item.risk),
            page_hold: place.page_hold,
            note: place.note,
        };
        if include(&card) {
            board.columns[place.stage as usize].add(card);
        }
    }
    Ok(board)
}

pub(super) fn closed(status: RunStatus, record: &StageRecord) -> bool {
    record.replaced || matches!(status, RunStatus::Cancelled | RunStatus::Recovered)
}

pub(super) struct Place {
    pub stage: Stage,
    pub held: Option<Words>,
    page_hold: Option<&'static str>,
    note: Option<&'static str>,
}

impl Place {
    fn new(
        stage: Stage,
        held: Option<Words>,
        note: Option<&'static str>,
        decision: Option<&Decision>,
    ) -> Self {
        Self {
            stage,
            // The original board labels all stops together. The app
            // separates owner decisions from Factory holds.
            page_hold: held.map(|words| words.sentence),
            held: held.filter(|_| decision.is_none()),
            note,
        }
    }
}

pub(super) fn moving_stage(audit: &RunAudit, baseline: bool) -> Stage {
    match audit.run.status {
        RunStatus::Registered => Stage::Waiting,
        RunStatus::Implementing if !baseline => Stage::Progress,
        RunStatus::Reviewing => Stage::Review,
        RunStatus::Cancelling => stopped_at(audit, ""),
        _ => Stage::Checks,
    }
}

pub(super) fn place(
    store: &Store,
    audit: &RunAudit,
    entry: &RunEntry,
    record: &StageRecord,
    decision: Option<&Decision>,
) -> Result<Place> {
    let pending_plan = audit
        .technical_plan
        .as_ref()
        .is_some_and(|p| p.decision == "pending");
    let mut note = None;
    let mut held = hold(audit, entry.hold_reason.as_deref());
    let stage = match audit.run.status {
        RunStatus::Registered
        | RunStatus::Implementing
        | RunStatus::Checking
        | RunStatus::Reviewing => moving_stage(audit, store.baseline_open(&audit.run)?),
        RunStatus::ChangesRequired => {
            held = Some(stop_words("review_findings"));
            Stage::Review
        }
        RunStatus::AwaitingApproval => Stage::Approval,
        RunStatus::Approved if record.conflict => {
            held = Some(Words::new(
                "integration_conflict",
                "Merging hit a conflict.",
            ));
            Stage::Approval
        }
        RunStatus::Approved if super::status::invalid(audit) => Stage::Approval,
        RunStatus::ReportReady
            if audit
                .report
                .as_ref()
                .and_then(queue::report_action)
                .is_some() =>
        {
            note = Some("A report needs your decision.");
            Stage::Approval
        }
        RunStatus::Approved
        | RunStatus::Cancelled
        | RunStatus::Recovered
        | RunStatus::ReportReady => Stage::Done,
        RunStatus::GateHeld if pending_plan => {
            held = held.filter(|reason| reason.code == "limit");
            note = Some("The technical plan needs your approval.");
            Stage::Approval
        }
        RunStatus::Cancelling => {
            return Ok(Place {
                stage: moving_stage(audit, false),
                held: None,
                page_hold: Some("It is being cancelled."),
                note: None,
            });
        }
        RunStatus::Failed
        | RunStatus::Interrupted
        | RunStatus::GateHeld
        | RunStatus::TrackerHeld
        | RunStatus::NeedsInput
        | RunStatus::NotReproduced => {
            let code = audit.stop.as_ref().map_or("", |s| s.code.as_str());
            held.get_or_insert_with(|| stop_words(code));
            stopped_at(audit, code)
        }
    };
    if stage == Stage::Done {
        held = None;
    }
    if record.dispatched == Some(true)
        && decision.is_none()
        && held.is_none()
        && matches!(
            audit.run.status,
            RunStatus::Registered
                | RunStatus::Implementing
                | RunStatus::Checking
                | RunStatus::Reviewing
        )
        && !store.queue_worker_active()?
    {
        held = Some(WORKER_GONE);
    }
    Ok(Place::new(stage, held, note, decision))
}

pub(super) fn hold(audit: &RunAudit, queued: Option<&str>) -> Option<Words> {
    if queued == Some("operator_paused") {
        return Some(queue_hold("operator_paused"));
    }
    if audit.limit_hold.is_some() {
        return Some(Words::new(
            "limit",
            "A spending or usage limit was reached.",
        ));
    }
    queued
        .map(queue_hold)
        .or_else(|| audit.stop.as_ref().map(|stop| stop_words(&stop.code)))
}

fn stopped_at(audit: &RunAudit, code: &str) -> Stage {
    match code {
        "plan_topic"
        | "gate"
        | "gate_decision"
        | "secret"
        | "outside_paths"
        | "workspace_protected"
        | "protected_change"
        | "repair_own_file"
        | "repair_base_file" => Stage::Checks,
        "review" | "review_independence" | "review_repeat" | "review_findings" => Stage::Review,
        "approval_refused" | "approval_missing" => Stage::Approval,
        _ => match audit.attempts.last() {
            None => Stage::Waiting,
            Some(attempt)
                if matches!(attempt.role.as_deref(), Some("review" | "compatibility")) =>
            {
                Stage::Review
            }
            Some(_) => Stage::Progress,
        },
    }
}

pub(super) fn stop_words(code: &str) -> Words {
    match code {
        "plan_topic" => Words::new(
            "plan_topic",
            "The change touches a topic missing from the plan.",
        ),
        "gate" => Words::new("gate", "A required check did not pass."),
        "gate_decision" => Words::new("gate_decision", "A check result needs your decision."),
        "secret" => Words::new("secret", "A possible secret was found in the change."),
        "outside_paths" => Words::new(
            "outside_paths",
            "The change went outside the allowed files.",
        ),
        "repair_own_file" => Words::new(
            "repair_own_file",
            "A repair broke the test rules for a file this run added.",
        ),
        "repair_base_file" => Words::new(
            "repair_base_file",
            "A repair changed a protected file in the approved base.",
        ),
        "workspace_protected" => Words::new(
            "workspace_protected",
            "The workspace protects a file in this change.",
        ),
        "protected_change" => Words::new(
            "protected_change",
            "The change touched something protected.",
        ),
        "repository" => Words::new(
            "repository",
            "The code repository was not in the expected state.",
        ),
        "fallback_profile" => {
            Words::new("fallback_profile", "The AI provider could not do the work.")
        }
        "provider" => Words::new("provider", "The AI provider could not do the work."),
        "provider_limit" => Words::new("provider_limit", "A provider limit paused the work."),
        "tracker" => Words::new("tracker", "The issue tracker could not be updated."),
        "review" => Words::new("review", "The review could not be completed."),
        "review_independence" => Words::new(
            "review_independence",
            "No independent reviewer was available.",
        ),
        "review_repeat" => Words::new("review_repeat", "The same review fix came back again."),
        "approval_refused" => Words::new("approval_refused", "The approval was declined."),
        "approval_missing" => Words::new(
            "approval_missing",
            "The approval is missing or no longer valid.",
        ),
        "question" => Words::new("question", "A question is waiting for your answer."),
        "plan" => Words::new("plan", "The technical plan could not be used."),
        "not_reproduced" => Words::new("not_reproduced", "The fault could not be reproduced."),
        "input" => Words::new(
            "input",
            "The task or its acceptance criteria could not be checked.",
        ),
        "report" => Words::new("report", "The report could not be checked."),
        "state" => Words::new("state", "The run record could not be verified."),
        "policy" => Words::new("policy", "The work rules could not be applied."),
        "interrupted" => Words::new(
            "interrupted",
            "It stopped before all its programs were confirmed ended.",
        ),
        "approval_invalid" => Words::new("approval_invalid", "The approval is no longer valid."),
        "review_findings" => Words::new(
            "review_findings",
            "The review found problems that must be fixed.",
        ),
        _ => Words::new("not_recorded", "It stopped. Open the run to see why."),
    }
}

fn queue_hold(reason: &str) -> Words {
    match reason {
        "rate_limited" => Words::new("rate_limited", "The provider asked to wait."),
        "inputs_changed" => Words::new(
            "inputs_changed",
            "The task or settings changed after it was queued.",
        ),
        "inputs_unavailable" => Words::new(
            "inputs_unavailable",
            "The task or settings could not be read.",
        ),
        "dit_claim_lost" => {
            Words::new("dit_claim_lost", "The claim on the tracker issue was lost.")
        }
        "dit_unavailable" => {
            Words::new("dit_unavailable", "The issue tracker could not be reached.")
        }
        "repository_busy" => Words::new(
            "repository_busy",
            "Other work is using the code repository.",
        ),
        "overlap" => Words::new("overlap", "It would change the same files as other work."),
        "workspace_rules" => Words::new(
            "workspace_rules",
            "Check workspace guidance and protected paths. Adjust the task or policy if needed. The worker retries on the next pass.",
        ),
        "isolation_required" => Words::new(
            "isolation_required",
            "It needs a separate environment first.",
        ),
        "operator_paused" => Words::new("operator_paused", "Paused by an operator."),
        "question" => Words::new("question", "A question is waiting for your answer."),
        "exception" => Words::new("exception", "An exception is waiting for your decision."),
        "health_limit" => Words::new("health_limit", "It is over a code health limit."),
        _ => Words::new("queue", "The queue is holding it."),
    }
}

fn filter(h: &mut Html, projects: &BTreeMap<String, (String, String)>, selected: Option<&str>) {
    h.markup("<nav class=\"filter\" aria-label=\"Project\">");
    let all = std::iter::once((None, "All projects".to_owned()));
    let each = projects
        .iter()
        .map(|(key, project)| (Some(key.as_str()), project_name(Some(project))));
    for (key, name) in all.chain(each) {
        h.markup("<a href=\"");
        match key {
            Some(key) => h.url(&format!("/work?project={key}")),
            None => h.url("/work"),
        }
        h.markup("\"");
        if key == selected {
            h.markup(" aria-current=\"true\"");
        }
        h.markup(">");
        h.text(name);
        h.markup("</a>");
    }
    h.markup("</nav>");
}

fn board(h: &mut Html, columns: [Column; 6]) {
    let done = columns[Stage::Done as usize].total;
    let open = columns.iter().map(|column| column.total).sum::<usize>() - done;
    let held = columns
        .iter()
        .map(|column| column.held_total)
        .sum::<usize>();
    h.note(format_args!("{open} open, {done} done. {held} held."));
    h.markup("<div class=\"board\">");
    for (stage, column) in STAGES.into_iter().zip(columns) {
        let name = stage.words().sentence;
        h.markup("<section><h2>");
        h.text(format_args!("{name} · {}", column.total));
        h.markup("</h2>");
        if column.total == 0 {
            h.note("Nothing here.");
        }
        let shown = (column.held.len() + column.moving.len()).min(CARDS);
        let total = column.total;
        for item in column.cards() {
            card(h, &item);
        }
        if total > shown {
            h.markup("<p>");
            h.text(format_args!("{} more. ", total - shown));
            h.link("/runs", "See all runs");
            h.markup("</p>");
        }
        h.markup("</section>");
    }
    h.markup("</div>");
}

fn card(h: &mut Html, card: &Card) {
    let run = &card.run;
    h.markup("<article>");
    h.link(
        &format!("/runs/{}", run.id.get()),
        format_args!("Run {}", run.id.get()),
    );
    h.markup("<small>");
    h.text(format_args!("{} #{}", run.task.tracker(), run.task.issue()));
    h.markup("</small><small>");
    match &card.project {
        Some(project) => h.text(project_name(Some(project))),
        None => h.text("Project not known"),
    }
    h.markup("</small><small>");
    h.text(format_args!("In this stage: {}", age(card.seconds)));
    h.markup("</small>");
    if let Some(reason) = card.page_hold {
        h.markup("<p><b>Held</b> ");
        h.text(reason);
        h.markup("</p>");
    }
    if let Some(note) = card.note {
        h.note(note);
    }
    h.markup("</article>");
}

fn age(seconds: Option<i64>) -> String {
    let Some(seconds) = seconds else {
        return "not known".into();
    };
    let (count, unit) = match seconds {
        ..60 => return "under a minute".into(),
        60..3600 => (seconds / 60, "minute"),
        3600..86400 => (seconds / 3600, "hour"),
        _ => (seconds / 86400, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}
