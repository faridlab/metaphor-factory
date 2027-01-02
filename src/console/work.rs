//! Show every run as a card under the stage it has reached.
use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::Result;
use metaphor_factory::{
    audit::{RunAudit, RunEntry},
    queue,
    run::{Run, RunStatus},
    store::Store,
};

use super::{Config, html::Html, pages::project_name};

const STAGES: [&str; 6] = [
    "Waiting to start",
    "In progress",
    "Checks",
    "Review",
    "Your approval",
    "Done",
];
const CARDS: usize = 10;

#[derive(Clone, Copy)]
enum Stage {
    Waiting,
    Progress,
    Checks,
    Review,
    Approval,
    Done,
}

struct Card {
    run: Run,
    project: Option<(String, String)>,
    seconds: Option<i64>,
    held: Option<&'static str>,
    note: Option<&'static str>,
}

#[derive(Default)]
struct Column {
    // Held work comes first so that the card limit never hides it.
    held: Vec<Card>,
    moving: Vec<Card>,
    total: usize,
    held_total: usize,
}

impl Column {
    fn add(&mut self, card: Card) {
        self.total += 1;
        let list = if card.held.is_some() {
            self.held_total += 1;
            &mut self.held
        } else {
            &mut self.moving
        };
        if list.len() < CARDS {
            list.push(card);
        }
    }
}

// The request line accepts only a few characters, so a project travels as hex.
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
    let mut projects = BTreeMap::new();
    let mut columns: [Column; 6] = Default::default();
    let mut closed = 0_usize;
    for entry in store.run_page(None, None)? {
        if let Some(project) = &entry.project {
            projects
                .entry(key(project))
                .or_insert_with(|| project.clone());
        }
        if selected.is_some_and(|wanted| entry.project.as_ref().map(key).as_deref() != Some(wanted))
        {
            continue;
        }
        let record = store.stage_record(entry.id)?;
        if record.replaced
            || matches!(
                entry.recorded_status,
                RunStatus::Cancelled | RunStatus::Recovered
            )
        {
            closed += 1;
            continue;
        }
        // A run that never started needs no evidence to be placed.
        if entry.recorded_status == RunStatus::Registered && !entry.attempted {
            let held = entry.hold_reason.as_deref().map(queue_hold);
            columns[Stage::Waiting as usize].add(Card {
                run: store.run(entry.id)?,
                project: entry.project,
                seconds: record.status_seconds,
                held,
                note: None,
            });
            continue;
        }
        let audit = config.audit(store, entry.id)?;
        if matches!(
            audit.run.status,
            RunStatus::Cancelled | RunStatus::Recovered
        ) {
            closed += 1;
            continue;
        }
        let (stage, held, note) = place(&audit, &entry, record.conflict);
        // The recorded time belongs to the recorded status only.
        let seconds = if audit.run.status == RunStatus::Approved {
            record.approval_seconds
        } else if audit.run.status == entry.recorded_status {
            record.status_seconds
        } else {
            None
        };
        columns[stage as usize].add(Card {
            run: audit.run,
            project: entry.project,
            seconds,
            held,
            note,
        });
    }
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

fn place(
    audit: &RunAudit,
    entry: &RunEntry,
    conflict: bool,
) -> (Stage, Option<&'static str>, Option<&'static str>) {
    let status = audit.run.status;
    let paused = entry.hold_reason.as_deref().map(queue_hold);
    let limit = audit
        .limit_hold
        .is_some()
        .then_some("A spending or usage limit was reached.");
    let stopped = || {
        let code = audit.stop.as_ref().map_or("", |stop| stop.code.as_str());
        (stopped_at(audit, code), limit.or(Some(stop_words(code))))
    };
    let (stage, held) = match status {
        RunStatus::Registered => (Stage::Waiting, limit.or(paused)),
        RunStatus::Implementing => (Stage::Progress, limit.or(paused)),
        RunStatus::Checking => (Stage::Checks, limit.or(paused)),
        RunStatus::Reviewing => (Stage::Review, limit.or(paused)),
        RunStatus::AwaitingApproval => (Stage::Approval, limit.or(paused)),
        RunStatus::Approved if conflict => (Stage::Approval, Some("Merging hit a conflict.")),
        RunStatus::Approved | RunStatus::Cancelled | RunStatus::Recovered => (Stage::Done, None),
        RunStatus::ReportReady => {
            if audit
                .report
                .as_ref()
                .and_then(queue::report_action)
                .is_some()
            {
                return (
                    Stage::Approval,
                    paused,
                    Some("A report needs your decision."),
                );
            }
            (Stage::Done, None)
        }
        RunStatus::ChangesRequired => (
            Stage::Review,
            Some("The review found problems that must be fixed."),
        ),
        RunStatus::GateHeld
            if audit
                .technical_plan
                .as_ref()
                .is_some_and(|plan| plan.decision == "pending") =>
        {
            return (
                Stage::Approval,
                limit,
                Some("The technical plan needs your approval."),
            );
        }
        RunStatus::Cancelling => (stopped_at(audit, ""), Some("It is being cancelled.")),
        RunStatus::Failed
        | RunStatus::Interrupted
        | RunStatus::GateHeld
        | RunStatus::TrackerHeld
        | RunStatus::NeedsInput
        | RunStatus::NotReproduced => stopped(),
    };
    (stage, held, None)
}

fn stopped_at(audit: &RunAudit, code: &str) -> Stage {
    match code {
        "gate" | "gate_decision" | "secret" | "outside_paths" | "protected_change" => Stage::Checks,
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

fn stop_words(code: &str) -> &'static str {
    match code {
        "gate" => "A required check did not pass.",
        "gate_decision" => "A check result needs your decision.",
        "secret" => "A possible secret was found in the change.",
        "outside_paths" => "The change went outside the allowed files.",
        "protected_change" => "The change touched something protected.",
        "repository" => "The code repository was not in the expected state.",
        "provider" | "fallback_profile" => "The AI provider could not do the work.",
        "provider_limit" => "A provider limit paused the work.",
        "tracker" => "The issue tracker could not be updated.",
        "review" => "The review could not be completed.",
        "review_independence" => "No independent reviewer was available.",
        "review_repeat" => "The same review fix came back again.",
        "approval_refused" => "The approval was declined.",
        "approval_missing" => "The approval is missing or no longer valid.",
        "question" => "A question is waiting for your answer.",
        "plan" => "The technical plan could not be used.",
        "not_reproduced" => "The fault could not be reproduced.",
        "input" => "The task or its acceptance criteria could not be checked.",
        "report" => "The report could not be checked.",
        "state" => "The run record could not be verified.",
        "policy" => "The work rules could not be applied.",
        "interrupted" => "It stopped before all its programs were confirmed ended.",
        _ => "It stopped. Open the run to see why.",
    }
}

fn queue_hold(reason: &str) -> &'static str {
    match reason {
        "rate_limited" => "The provider asked to wait.",
        "inputs_changed" => "The task or settings changed after it was queued.",
        "inputs_unavailable" => "The task or settings could not be read.",
        "dit_claim_lost" => "The claim on the tracker issue was lost.",
        "dit_unavailable" => "The issue tracker could not be reached.",
        "repository_busy" => "Other work is using the code repository.",
        "overlap" => "It would change the same files as other work.",
        "isolation_required" => "It needs a separate environment first.",
        "operator_paused" => "Paused by an operator.",
        "question" => "A question is waiting for your answer.",
        "exception" => "An exception is waiting for your decision.",
        _ => "The queue is holding it.",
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
    for (name, column) in STAGES.into_iter().zip(columns) {
        h.markup("<section><h2>");
        h.text(format_args!("{name} · {}", column.total));
        h.markup("</h2>");
        if column.total == 0 {
            h.note("Nothing here.");
        }
        let shown = (column.held.len() + column.moving.len()).min(CARDS);
        for item in column.held.into_iter().chain(column.moving).take(CARDS) {
            card(h, &item);
        }
        if column.total > shown {
            h.markup("<p>");
            h.text(format_args!("{} more. ", column.total - shown));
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
    if let Some(reason) = card.held {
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
