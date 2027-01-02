use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use metaphor_factory::{
    agent,
    approval::ApprovalError,
    audit::{AuditEvent, Cost, RunAudit, RunEntry, StageRecord, TokenUsage},
    estimate::rest::Remaining,
    handoff::Revision,
    limits::Limits,
    provider::{Adapter, Role},
    queue::Decision,
    run::{RunId, RunStatus},
    store::{Store, StoreError},
    workflow::definition,
};

use super::{
    Config,
    data::{self, Problem},
    directory, graph,
    html::Html,
    now, work,
};
use crate::queue_cli;

const UNKNOWN: &str = "unknown";
// Group, address and name. A group name is shown once, above its first page.
const NAV: [(&str, &str, &str); 9] = [
    ("", "/", "Needs you"),
    ("", "/now", "Factory now"),
    ("", "/work", "Work"),
    ("", "/runs", "Runs"),
    ("", "/queue", "Queue"),
    ("Set up", "/projects", "Projects"),
    ("Set up", "/agents", "Agents"),
    ("Set up", "/workflows", "Workflows"),
    ("Set up", "/limits", "Limits"),
];

#[derive(Clone, Copy)]
enum Page<'a> {
    Workflows(&'a str),
    Start,
    Now,
    Projects,
    Runs(Option<RunId>),
    Detail(RunId, i64),
    Queue,
    Agents,
    Limits,
    Work(Option<&'a str>),
}

fn route(target: &str) -> Option<Page<'_>> {
    match target {
        "/workflows" => Some(Page::Workflows("")),
        "/" => Some(Page::Start),
        "/now" => Some(Page::Now),
        "/projects" => Some(Page::Projects),
        "/runs" => Some(Page::Runs(None)),
        "/queue" => Some(Page::Queue),
        "/agents" => Some(Page::Agents),
        "/limits" => Some(Page::Limits),
        "/work" => Some(Page::Work(None)),
        _ => {
            if let Some(tail) = target.strip_prefix("/workflows/") {
                return Some(Page::Workflows(tail));
            }
            if let Some(project) = target.strip_prefix("/work?project=") {
                return Some(Page::Work(Some(project)));
            }
            if let Some(value) = target.strip_prefix("/runs?before=") {
                return Some(Page::Runs(Some(value.parse().ok()?)));
            }
            let tail = target.strip_prefix("/runs/")?;
            let (id, after) = tail.split_once("?after=").unwrap_or((tail, "0"));
            let cursor = after.parse::<i64>().ok()?;
            (cursor >= 0).then_some(Page::Detail(id.parse().ok()?, cursor))
        }
    }
}

pub(super) fn render(
    config: &Config,
    path: &Path,
    prefix: &str,
    target: &str,
    inspection: &graph::Inspection,
) -> Result<String, Problem> {
    let page = route(target).ok_or(Problem::NOT_FOUND)?;
    let mut h = Html::new(prefix);
    let title = match page {
        Page::Workflows(_) => "Workflows".into(),
        Page::Start => "Needs you".into(),
        Page::Now => "Factory now".into(),
        Page::Projects => "Projects and environments".into(),
        Page::Runs(_) => "Runs".into(),
        Page::Detail(id, _) => format!("Run {}", id.get()),
        Page::Queue => "Queue".into(),
        Page::Agents => "Agents and workflows".into(),
        Page::Limits => "Limits and usage".into(),
        Page::Work(_) => "Work".into(),
    };
    h.markup("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>");
    h.text(&title);
    h.markup(" · Metaphor Factory</title><style>");
    h.markup(include_str!("style.css"));
    h.markup("</style></head><body><a class=\"skip\" href=\"#main\">Skip to content</a><header><strong>Factory</strong><nav aria-label=\"Main\">");
    let mut shown = "";
    for (group, url, name) in NAV {
        if group != shown {
            shown = group;
            h.markup("<small>");
            h.text(group);
            h.markup("</small>");
        }
        h.markup("<a href=\"");
        h.url(url);
        h.markup("\"");
        if url == target
            || (url == "/workflows" && matches!(page, Page::Workflows(_)))
            || (url == "/work" && matches!(page, Page::Work(_)))
            || (url == "/runs" && target.starts_with("/runs"))
        {
            h.markup(" aria-current=\"page\"");
        }
        h.markup(">");
        h.text(name);
        h.markup("</a>");
    }
    h.markup("</nav></header><main id=\"main\" tabindex=\"-1\"><div class=\"bar\"><h1>");
    h.text(title);
    h.markup("</h1>");
    h.link(target, "Refresh");
    h.markup("</div><small>Local · Read only</small>");
    content(&mut h, page, config, path, inspection).map_err(|error| Problem::from_error(&error))?;
    h.markup("</main></body></html>");
    Ok(h.finish())
}

fn content(
    h: &mut Html,
    page: Page<'_>,
    config: &Config,
    path: &Path,
    inspection: &graph::Inspection,
) -> Result<()> {
    let read = || data::read(config);
    match page {
        Page::Workflows(tail) => inspection.page(h, config, path, tail)?,
        Page::Projects => projects(h, config, read()?.as_ref())?,
        Page::Limits => limits(h, config, read()?.as_ref())?,
        Page::Detail(id, after) => {
            let store = read()?.ok_or(StoreError::NotFound(id.get()))?;
            detail(h, config, path, &store, id, after)?;
        }
        Page::Start => dashboard(h, config, read()?.as_ref())?,
        Page::Queue => queue(h, config, path)?,
        Page::Now => now::page(h, config, path)?,
        Page::Runs(before) => runs(h, config, read()?.as_ref(), before)?,
        Page::Agents => agents(h, config, path),
        Page::Work(project) => work::page(h, config, read()?.as_ref(), project)?,
    }
    Ok(())
}

pub(super) fn factory(h: &mut Html, path: &Path, args: &str) {
    h.command(data::text::command(path, args));
}

pub(super) fn project_name(project: Option<&(String, String)>) -> String {
    project.map_or_else(
        || UNKNOWN.into(),
        |(workspace, name)| {
            if name == "." {
                workspace.clone()
            } else {
                format!("{workspace} / {name}")
            }
        },
    )
}

fn label(name: &str) -> String {
    name.replace('_', " ")
}

fn decisions(h: &mut Html, config: &Config, store: Option<&Store>) -> Result<BTreeSet<i64>> {
    h.heading("Owner decisions");
    let decisions = data::decisions(config, store)?;
    let mut waiting = BTreeSet::new();
    if decisions.is_empty() {
        h.note("No decisions waiting. Check the queue for pending work.");
    } else {
        h.table(&["Run / DIT", "Project", "Decision", "Risk", "Waiting since"]);
        for decision in decisions {
            let reason = data::meaning(&decision).code;
            let run = decision.item.run;
            waiting.insert(run.id.get());
            h.run_row(
                &run,
                &[
                    &project_name(decision.project.as_ref()),
                    &label(reason),
                    decision.risk,
                    decision.waiting_since.as_deref().unwrap_or(UNKNOWN),
                ],
            );
        }
        h.end_table();
    }

    Ok(waiting)
}

enum Section {
    Running,
    Blocked,
    Recent,
}

fn section(status: RunStatus, entry: &RunEntry) -> Section {
    match status {
        RunStatus::Implementing
        | RunStatus::Checking
        | RunStatus::Reviewing
        | RunStatus::Cancelling => Section::Running,
        RunStatus::Failed
        | RunStatus::Interrupted
        | RunStatus::GateHeld
        | RunStatus::TrackerHeld
        | RunStatus::NotReproduced
        | RunStatus::NeedsInput
        | RunStatus::ChangesRequired => Section::Blocked,
        RunStatus::Registered if entry.hold_reason.is_some() => Section::Blocked,
        RunStatus::Registered
        | RunStatus::AwaitingApproval
        | RunStatus::ReportReady
        | RunStatus::Approved
        | RunStatus::Cancelled
        | RunStatus::Recovered => Section::Recent,
    }
}

fn dashboard(h: &mut Html, config: &Config, store: Option<&Store>) -> Result<()> {
    const PREVIEW: usize = 12;
    let waiting = decisions(h, config, store)?;
    let mut recent = Vec::new();
    let mut running = Vec::new();
    let mut blocked = Vec::new();
    if let Some(store) = store {
        for entry in store.run_page(None, None)? {
            if waiting.contains(&entry.id.get()) {
                continue;
            }
            // Old registrations with attempts can still be live. Avoid reading
            // the complete evidence for every completed run in the history.
            if entry.recorded_status != RunStatus::Registered || !entry.attempted {
                match section(entry.recorded_status, &entry) {
                    Section::Recent if recent.len() >= PREVIEW => continue,
                    Section::Blocked if blocked.len() >= PREVIEW => continue,
                    _ => {}
                }
            }
            let audit = config.audit(store, entry.id)?;
            match section(audit.run.status, &entry) {
                Section::Running => running.push((audit, entry)),
                Section::Blocked if blocked.len() < PREVIEW => blocked.push((audit, entry)),
                Section::Recent if recent.len() < PREVIEW => recent.push((audit, entry)),
                _ => {}
            }
        }
    }
    run_table(
        h,
        "Running",
        &running,
        "Nothing running. Check the queue for pending work.",
    );
    run_table(
        h,
        "Blocked or failed",
        &blocked,
        "No blocks recorded. See Runs for earlier outcomes.",
    );
    if blocked.len() == PREVIEW {
        h.note("Showing the latest 12. See Runs for the full history.");
    }
    run_table(
        h,
        "Recent",
        &recent,
        "See Runs for the full history or register a DIT issue with run register.",
    );
    Ok(())
}

fn run_table(h: &mut Html, title: &str, rows: &[(RunAudit, RunEntry)], empty: &str) {
    h.heading(title);
    if rows.is_empty() {
        h.note(empty);
        return;
    }
    h.table(&["Run / DIT", "Project", "Status"]);
    for (audit, entry) in rows {
        let run = &audit.run;
        let mut status = label(super::status::label(audit));
        if let Some(hold) = &entry.hold_reason {
            status.push_str(" · ");
            status.push_str(hold);
        }
        h.run_row(run, &[&project_name(entry.project.as_ref()), &status]);
        if let Some(stop) = &audit.stop {
            h.markup("<tr><td colspan=\"3\">");
            h.text(stop);
            h.markup("</td></tr>");
        }
    }
    h.end_table();
}

fn runs(h: &mut Html, config: &Config, store: Option<&Store>, before: Option<RunId>) -> Result<()> {
    let Some(store) = store else {
        h.note("Use run register to link a DIT issue.");
        return Ok(());
    };
    let mut entries = store.run_page(before, Some(51))?;
    let more = entries.len() > 50;
    entries.truncate(50);
    let mut rows = Vec::new();
    for entry in entries {
        rows.push((config.audit(store, entry.id)?, entry));
    }
    run_table(
        h,
        "Run history",
        &rows,
        "No runs on this page. Use run register to link a DIT issue.",
    );
    if more && let Some((audit, _)) = rows.last() {
        h.link(
            &format!("/runs?before={}", audit.run.id.get()),
            "Older runs",
        );
    }
    if before.is_none() {
        h.heading("Repeated findings");
        let report = store.repeated_findings(None)?;
        if report.groups.is_empty() {
            h.note("No patterns across three distinct issues. Open a run to inspect its review.");
        } else {
            h.table(&["Tracker", "Severity", "Repeated wording", "Issues"]);
            for group in report.groups {
                h.row(&[
                    &group.tracker,
                    &group.severity,
                    &group.cause,
                    &group.cases.to_string(),
                ]);
            }
            h.end_table();
        }
        if report.findings_left_out > 0 {
            h.note(format_args!(
                "{} findings omitted by field and secret checks.",
                report.findings_left_out
            ));
        }
    }
    Ok(())
}

fn projects(h: &mut Html, config: &Config, store: Option<&Store>) -> Result<()> {
    h.heading("Recorded projects");
    let mut latest = BTreeMap::new();
    if let Some(store) = store {
        for entry in store.run_page(None, None)? {
            if let Some(project) = entry.project {
                latest.entry(project).or_insert(entry.id);
            }
        }
        if !latest.is_empty() {
            h.table(&["Latest run / DIT", "Workspace", "Project", "Status"]);
            for ((workspace, project), id) in &latest {
                let audit = config.audit(store, *id)?;
                let status = super::status::brief(audit.run.status, audit.stop.as_ref());
                h.run_row(&audit.run, &[workspace, project, &label(&status)]);
            }
            h.end_table();
        }
    }
    if latest.is_empty() {
        h.note(
            "No project targets recorded. Choose a workspace and environment when executing a run.",
        );
    }
    h.heading("Environments");
    if config.workspaces.is_empty() {
        h.note("Add a workspace and its environments to the Factory configuration.");
    } else {
        h.table(&["Workspace", "Root", "Environment", "Orcargo target"]);
        for (name, workspace) in &config.workspaces {
            let root = workspace.root.display().to_string();
            let mut names = workspace.environment_names().peekable();
            if names.peek().is_none() {
                h.row(&[name, &root, UNKNOWN, UNKNOWN]);
            }
            for environment in names {
                h.row(&[
                    name,
                    &root,
                    environment,
                    workspace
                        .orcargo_environment(environment)
                        .unwrap_or(UNKNOWN),
                ]);
            }
        }
        h.end_table();
    }
    h.heading("Open a local tool");
    h.note("Edit tasks in DIT or inspect stacks in Orcargo from the project directory.");
    h.command("dit ui");
    h.command("orcargo web");
    Ok(())
}

fn queue(h: &mut Html, config: &Config, path: &Path) -> Result<()> {
    let store = data::read(config)?;
    let decisions = data::decisions(config, store.as_ref())?;
    let (status, items) = now::queue(config, store.as_ref(), decisions.len())?;
    h.note(if status.stopped {
        "Queue stopped"
    } else if status.worker_active {
        "Worker active"
    } else {
        "Worker inactive"
    });
    h.table(&["Running", "Pending", "Paused", "Held", "Decisions"]);
    h.row(&[
        &status.running.to_string(),
        &status.pending.to_string(),
        &status.paused.to_string(),
        &status.held.to_string(),
        &status.decisions.to_string(),
    ]);
    h.end_table();
    h.heading("Current entries");
    let mut current = items.iter().filter(|item| item.current).peekable();
    if current.peek().is_none() {
        h.note("Use queue enqueue to add a registered run.");
    } else {
        h.table(&["Run / DIT", "Run status", "Dispatched", "Hold reason"]);
        for item in current {
            h.run_row(
                &item.run,
                &[
                    &label(&super::status::brief(item.run.status, item.stop.as_ref())),
                    if item.dispatched { "yes" } else { "no" },
                    item.hold_reason.as_deref().unwrap_or("none recorded"),
                ],
            );
        }
        h.end_table();
    }
    factory(h, path, "queue status");
    Ok(())
}

fn timeline(h: &mut Html, id: RunId, after: i64, events: &[AuditEvent]) {
    h.heading("Timeline");
    if events.is_empty() {
        h.note("No events here. Refresh after the next step.");
    } else {
        h.table(&["Time", "Attempt", "Stage", "Source", "Event", "Summary"]);
        for event in events {
            h.row(&[
                &event.observed_at,
                &event.attempt.to_string(),
                &event.stage,
                &event.source,
                &event.name,
                event.summary.as_deref().unwrap_or(UNKNOWN),
            ]);
        }
        h.end_table();
        if events.len() == 64
            && let Some(last) = events.last()
        {
            h.link(
                &format!("/runs/{}?after={}", id.get(), last.id),
                "Next events",
            );
        }
    }
    if after != 0 {
        h.link(&format!("/runs/{}", id.get()), "First events");
    }
}

fn gates(h: &mut Html, audit: &RunAudit, events: &[AuditEvent]) {
    h.heading("Gates");
    if !audit.gate_decisions.is_empty() {
        h.table(&["Gate", "Revision", "Outcome", "Reason"]);
        for decision in &audit.gate_decisions {
            h.row(&[
                &decision.gate,
                &decision.revision,
                &decision.outcome,
                decision.reason.as_deref().unwrap_or(""),
            ]);
        }
        h.end_table();
    }
    if audit.baseline.is_empty() && audit.gate_decisions.is_empty() {
        if events.iter().any(|event| event.name == "ci_required") {
            h.note("This review requires GitHub Actions evidence. Inspect the job link and attempt in the terminal.");
        } else {
            h.note("Gate outcomes unknown. Inspect local receipts in the terminal.");
        }
    } else if !audit.baseline.is_empty() {
        h.table(&["Gate", "Baseline", "After change"]);
        for gate in &audit.baseline {
            h.row(&[
                &gate.name,
                &gate.outcome,
                gate.after_change.as_deref().unwrap_or(UNKNOWN),
            ]);
        }
        h.end_table();
    }
    let mut activity = events
        .iter()
        .filter(|e| {
            matches!(
                e.name.as_str(),
                "gate_started" | "gate_finished" | "baseline_started" | "baseline_finished"
            )
        })
        .peekable();
    if activity.peek().is_some() {
        h.table(&["Gate on this page", "Event", "Time"]);
        for event in activity {
            h.row(&[
                event.summary.as_deref().unwrap_or(UNKNOWN),
                &event.name,
                &event.observed_at,
            ]);
        }
        h.end_table();
    }
}

pub(super) struct Detail {
    pub audit: RunAudit,
    pub events: Vec<AuditEvent>,
    pub summaries: Vec<metaphor_factory::findings::FindingSummary>,
}

pub(super) fn collect(config: &Config, store: &Store, id: RunId, after: i64) -> Result<Detail> {
    let audit = config.audit(store, id)?;
    let summaries = audit
        .review
        .as_ref()
        .map(|r| store.review_summaries(r.attempt))
        .transpose()?
        .unwrap_or_default();
    Ok(Detail {
        audit,
        events: store.events_after(id, after)?,
        summaries,
    })
}

pub(crate) fn visit_events(
    store: &Store,
    id: RunId,
    first: &[AuditEvent],
    mut visit: impl FnMut(&AuditEvent),
) -> Result<()> {
    for event in first {
        visit(event);
    }
    if first.len() == 64 {
        let mut cursor = first[63].id;
        loop {
            let page = store.events_after(id, cursor)?;
            for event in &page {
                visit(event);
            }
            if page.len() < 64 {
                break;
            }
            cursor = page[63].id;
        }
    }
    Ok(())
}

pub(super) struct RunContext {
    pub planned: bool,
    pub entry: RunEntry,
    pub record: StageRecord,
    pub place: work::Place,
    pub waiting: Option<Decision>,
    pub messages: Vec<serde_json::Value>,
    pub history: Remaining,
    pub action: Result<Option<String>, String>,
    pub next: Option<metaphor_factory::stop_reason::NextCommand>,
}

pub(super) fn run_context(config: &Config, store: &Store, audit: &RunAudit) -> Result<RunContext> {
    let id = audit.run.id;
    // Run pages start just below an exclusive ID. At the maximum ID
    // the first entry is already the one we want.
    let before = id
        .get()
        .checked_add(1)
        .and_then(|n| n.to_string().parse().ok());
    let entry = store
        .run_page(before, Some(1))?
        .into_iter()
        .find(|r| r.id.get() == id.get() && config.includes_project(r.project.as_ref()))
        .ok_or(StoreError::NotFound(id.get()))?;
    let record = store.stage_record(id)?;
    let closed = work::closed(audit.run.status, &record);
    let waiting = data::decisions(config, Some(store))?
        .into_iter()
        .find(|d| !closed && d.item.run.id.get() == id.get());
    let place = work::place(store, audit, &entry, &record, waiting.as_ref())?;
    let next = if closed {
        None
    } else {
        store.next_command(audit)?
    };
    let planned = audit.technical_plan.is_some()
        || audit
            .attempts
            .iter()
            .any(|attempt| attempt.role.as_deref() == Some("plan"))
        || store.workflow_snapshot(audit).is_ok_and(|saved| {
            saved.plan["steps"]
                .as_array()
                .is_some_and(|steps| steps.iter().any(|step| step["kind"] == "plan"))
        });
    Ok(RunContext {
        planned,
        entry,
        record,
        place,
        waiting,
        next,
        messages: store.messages(id)?,
        history: Remaining::load(store),
        action: data_command(store, audit),
    })
}

fn detail(
    h: &mut Html,
    config: &Config,
    path: &Path,
    store: &Store,
    id: RunId,
    after: i64,
) -> Result<()> {
    let Detail {
        audit,
        events,
        summaries,
    } = collect(config, store, id, after)?;
    let task = &audit.run.task;
    h.note(format_args!(
        "{} · DIT {} #{}",
        label(super::status::label(&audit)),
        task.tracker(),
        task.issue()
    ));
    if let Some(stop) = &audit.stop {
        h.note(stop);
    }
    for notice in [&audit.limit_hold, &audit.limit_warning]
        .into_iter()
        .flatten()
    {
        h.note(notice);
    }
    if let Some(plan) = &audit.technical_plan {
        h.note(format_args!(
            "Technical plan {} · base {} · digest {}",
            plan.decision, plan.base, plan.digest
        ));
        if let Some(evidence) = plan.topic_files() {
            h.note(format_args!("Plan topics  {}", super::printable(&evidence)));
        }
    }
    if let Some(review) = &audit.review {
        h.note(format_args!(
            "Tested revision {} · environment {} · policy {}",
            review.revision, review.environment, review.policy
        ));
        if let Some(notice) = &review.same_adapter_review {
            h.note(notice);
        }
    }
    preview(h, config, path, store, &audit)?;
    if let Some(note) = super::provider_note(&audit) {
        h.note(note);
    }
    for approval in &audit.approvals {
        h.note(format_args!(
            "{} {} at {}",
            super::status::approval(&audit, approval.attempt, "Approved"),
            approval.revision,
            approval.recorded_at
        ));
    }
    graph::run(h, store, &audit);
    timeline(h, id, after, &events);
    gates(h, &audit, &events);
    h.heading("Findings");
    if let Some(totals) = &audit.finding_outcomes {
        h.note(totals);
    }
    if let Some(review) = &audit.review {
        h.note(format_args!(
            "{} findings · {} blocking",
            review.findings, review.blocking_findings
        ));
        if !summaries.is_empty() {
            h.table(&["ID", "Severity", "Review summary"]);
            for finding in &summaries {
                h.row(&[&finding.id, &finding.severity, &finding.title]);
            }
            h.end_table();
        }
        if summaries.len() < usize::try_from(review.findings)? {
            h.note("Some findings have no displayable summary. Inspect the local review in the terminal.");
        }
    } else {
        h.note("Review unknown. Refresh when a review is recorded.");
    }
    attempts(h, &audit);
    local_commands(h, config, path, store, &audit);
    Ok(())
}

fn preview(
    h: &mut Html,
    config: &Config,
    path: &Path,
    store: &Store,
    audit: &RunAudit,
) -> Result<()> {
    let id = audit.run.id;
    if let Some(view) = store.preview(id)? {
        h.heading("Private preview");
        let health = if view.healthy { "healthy" } else { "unhealthy" };
        h.note(format_args!(
            "{} · {} · {}",
            view.address,
            health,
            view.revision.as_str()
        ));
        if view.state == "healthy"
            && audit
                .review
                .as_ref()
                .is_some_and(|r| r.revision == view.revision.as_str())
        {
            h.markup(r#"<p><a rel="noreferrer noopener" target="_blank" href="http://"#);
            h.text(view.address);
            h.markup(r#"/">Open preview</a></p>"#);
        } else if view.state == "outdated" {
            h.note("outdated");
        }
        factory(h, path, &format!("preview stop {}", id.get()));
    } else if config.preview.is_some()
        && audit.review.is_some()
        && matches!(
            audit.run.status,
            RunStatus::AwaitingApproval | RunStatus::ChangesRequired
        )
    {
        h.heading("Private preview");
        factory(h, path, &format!("preview start {}", id.get()));
    }
    Ok(())
}

fn local_commands(h: &mut Html, config: &Config, path: &Path, store: &Store, audit: &RunAudit) {
    let id = audit.run.id;
    let task = &audit.run.task;
    h.heading("Inspect locally");
    let number = id.get();
    let artifacts = directory(config, id);
    if artifacts.is_dir() {
        h.note(format_args!("Artifact directory · {}", artifacts.display()));
    } else {
        h.note("Artifact directory · unknown");
    }
    factory(h, path, &format!("console show {number} --findings"));
    factory(h, path, &format!("console follow {number}"));
    h.command(format_args!(
        "dit -W {} issue show '#{}'",
        task.tracker(),
        task.issue()
    ));
    h.command(format_args!("dit -W {} ui", task.tracker()));

    if let Ok(Some(args)) = decision_command(store, audit) {
        if audit.run.status == RunStatus::ReportReady {
            h.heading("Local report ready");
        } else {
            h.heading("Decide in the terminal");
            h.note("Review the evidence and set OPERATOR to your operator name. The console asks for confirmation.");
        }
        factory(h, path, &args);
    }
}

pub(super) fn refusal(error: &ApprovalError) -> String {
    match error {
        ApprovalError::Unresolved(1) => "1 unresolved finding prevents approval.",
        ApprovalError::Unresolved(n) => {
            return format!("{n} unresolved findings prevent approval.");
        }
        ApprovalError::Store(StoreError::Superseded(_)) => "A newer run replaced this one.",
        ApprovalError::Store(StoreError::Resources(..)) => "Run resources still need cleanup.",
        ApprovalError::CompletionRequired => {
            "The tested revision needs a passing completion check."
        }
        ApprovalError::MissingReview => "The latest attempt has no final review.",
        ApprovalError::ReadingRequired(_) => {
            "The owner must choose how to handle the reading questions with --reading."
        }
        ApprovalError::PlanMismatch => {
            "The pending plan does not match the latest completed attempt."
        }
        ApprovalError::Tracker(_) => "The review lacks current acceptance criteria.",
        ApprovalError::Unproven => "The recorded regression proof is missing or inconsistent.",
        _ => "The recorded evidence does not establish that this run can be approved.",
    }
    .into()
}

pub(super) fn data_command(store: &Store, audit: &RunAudit) -> Result<Option<String>, String> {
    let action = decision_command(store, audit)?;
    if action.is_some()
        && audit.run.status != RunStatus::ReportReady
        && !store
            .approval_checkout_present(audit.run.id, audit.run.status)
            .unwrap_or(false)
    {
        return Err("The recorded checkout is unavailable for approval.".into());
    }
    Ok(action)
}

fn decision_command(store: &Store, audit: &RunAudit) -> Result<Option<String>, String> {
    let id = audit.run.id;
    let number = id.get();
    let (base, plan) = match audit.run.status {
        RunStatus::ReportReady => {
            return Ok(store
                .local_report(id)
                .ok()
                .map(|_| format!("run report show {number}")));
        }
        RunStatus::GateHeld => {
            let Some(plan) = audit
                .technical_plan
                .as_ref()
                .filter(|plan| plan.decision == "pending")
            else {
                return Ok(None);
            };
            (&plan.base, Some(&plan.digest))
        }
        RunStatus::AwaitingApproval => {
            if !matches!(queue_cli::is_shared(store, id), Ok(false)) {
                return Err("Local approval requires a verified, unshared run.".into());
            }
            (
                &audit
                    .review
                    .as_ref()
                    .ok_or("The run lacks a recorded review.")?
                    .revision,
                None,
            )
        }
        _ => return Ok(None),
    };
    let revision =
        Revision::try_from(base.clone()).map_err(|_| "The recorded revision is invalid.")?;
    let extra = if let Some(digest) = plan {
        store
            .check_plan_approval(id, &revision, digest)
            .map_err(|e| refusal(&e))?;
        format!(" --plan {digest}")
    } else {
        store
            .check_approval(id, revision)
            .map_err(|e| refusal(&e))?;
        String::new()
    };
    Ok(Some(format!(
        "console approve {number} --revision {base}{extra} --operator \"$OPERATOR\""
    )))
}

fn amount<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| UNKNOWN.to_owned(), |n| n.to_string())
}

fn usage(h: &mut Html, label: &str, tokens: Option<&TokenUsage>, cost: Option<&Cost>) {
    let cost = cost.map_or_else(
        || UNKNOWN.into(),
        |c| format!("{} {} ({})", c.amount, c.currency, c.source),
    );
    h.row(&[
        label,
        &amount(tokens.and_then(|t| t.input_tokens)),
        &amount(tokens.and_then(|t| t.cached_input_tokens)),
        &amount(tokens.and_then(|t| t.output_tokens)),
        &amount(tokens.and_then(|t| t.reasoning_tokens)),
        &cost,
    ]);
}

fn attempts(h: &mut Html, audit: &RunAudit) {
    h.heading("Attempts");
    if audit.attempts.is_empty() {
        h.note("No attempts recorded. Check the queue for dispatch.");
    } else {
        h.table(&[
            "Attempt",
            "Role",
            "Provider",
            "Reported model",
            "Status",
            "Seconds",
        ]);
        for attempt in &audit.attempts {
            h.row(&[
                &attempt.id.to_string(),
                attempt.role.as_deref().unwrap_or(UNKNOWN),
                attempt.provider.as_deref().unwrap_or(UNKNOWN),
                attempt.reported_model.as_deref().unwrap_or(UNKNOWN),
                &attempt.status,
                &amount(attempt.duration_seconds),
            ]);
        }
        h.end_table();
    }
    h.heading("Usage");
    h.table(&[
        "Attempt",
        "Input",
        "Cached input",
        "Output",
        "Reasoning",
        "Cost",
    ]);
    for attempt in &audit.attempts {
        let report = attempt.usage.as_ref();
        usage(
            h,
            &attempt.id.to_string(),
            report.map(|r| &r.tokens),
            report.and_then(|r| r.cost.as_ref()),
        );
    }
    usage(
        h,
        "Run total",
        audit.token_usage.as_ref(),
        audit.cost.as_ref(),
    );
    h.end_table();
}

fn agents(h: &mut Html, config: &Config, path: &Path) {
    h.heading("Configured providers");
    h.note("Availability unknown. The console does not start providers.");
    h.table(&["Provider", "Adapter", "Implementation", "Review"]);
    for entry in config.providers.entries() {
        let provider = entry.install(&metaphor_factory::spaces::Account::default());
        let role = |role| {
            if provider.supports_role(role) {
                "allowed"
            } else {
                "disabled"
            }
        };
        h.row(&[
            &entry.id,
            provider.adapter_name(),
            role(Role::Implement),
            role(Role::Review),
        ]);
    }
    h.end_table();
    h.heading("Agents");
    if let Ok(catalogue) = agent::Catalogue::load(&config.agents) {
        h.table(&["Agent", "Role", "Group", "Version"]);
        for agent in catalogue.agents() {
            let data = agent.summary();
            h.row(
                &["id", "role", "group", "version"]
                    .map(|key| data[key].as_str().unwrap_or(UNKNOWN)),
            );
        }
        h.end_table();
    } else {
        h.note("Agent catalogue unavailable. Check the configured imports.");
    }
    factory(h, path, "agent list");
    h.heading("Workflows");
    h.link("/workflows", "View graphs and compare versions");
    if let Ok(catalogue) = definition::Catalogue::load(&config.workflows) {
        h.table(&["Workflow", "Version"]);
        for workflow in catalogue.files() {
            let data = workflow.summary();
            h.row(&["id", "version"].map(|key| data[key].as_str().unwrap_or(UNKNOWN)));
        }
        h.end_table();
    } else {
        h.note("Workflow catalogue unavailable. Check the configured imports.");
    }
    factory(h, path, "workflow list");
}

fn budgets(h: &mut Html, limits: &Limits) -> Result<()> {
    if limits.is_empty() {
        h.note("No budget configured here. Check provider and policy limits before dispatch.");
        return Ok(());
    }
    h.table(&["Scope", "Sessions", "Attempts", "Seconds", "Tokens", "USD"]);
    for (scope, budget) in limits {
        let data = serde_json::to_value(budget)?;
        let value = |key: &str| {
            if data[key].is_null() {
                "unset".to_owned()
            } else {
                data[key].to_string()
            }
        };
        h.row(&[
            &scope.to_string(),
            &value("sessions"),
            &value("attempts"),
            &value("wall_seconds"),
            &value("tokens"),
            &value("cost_usd"),
        ]);
    }
    h.end_table();
    Ok(())
}

fn limits(h: &mut Html, config: &Config, store: Option<&Store>) -> Result<()> {
    h.heading("Owner decisions");
    h.note(format_args!(
        "{} total · {} per project",
        config.decision_limits.total, config.decision_limits.per_project
    ));
    h.heading("Provider budgets");
    budgets(h, &config.provider_limits)?;
    for (name, budget) in &config.workspace_limits {
        h.heading(&format!("Workspace {name}"));
        budgets(h, &budget.limits())?;
    }
    for entry in config.providers.entries() {
        if let Some(extra) = entry
            .install(&metaphor_factory::spaces::Account::default())
            .extra_limits()
        {
            h.heading(&entry.id);
            budgets(h, extra)?;
        }
    }
    h.heading("Reported usage");
    let totals = store
        .map(Store::usage_totals)
        .transpose()?
        .unwrap_or_default();
    if let Some(providers) = totals.get("provider") {
        h.table(&[
            "Provider",
            "Input",
            "Cached input",
            "Output",
            "Reasoning",
            "Cost",
        ]);
        for provider in providers {
            usage(
                h,
                provider.key.as_deref().unwrap_or(UNKNOWN),
                provider.token_usage.as_ref(),
                provider.cost.as_ref(),
            );
        }
        h.end_table();
    } else {
        h.note("Usage unknown. Open a run after a provider reports usage.");
    }
    h.heading("Settings");
    h.note(format_args!(
        "State directory · {}",
        config.state_dir().display()
    ));
    h.note(format_args!(
        "Retention in days · {}",
        amount(config.retention_days)
    ));
    Ok(())
}
