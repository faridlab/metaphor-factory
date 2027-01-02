use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use metaphor_factory::approval::Findings;
use metaphor_factory::dit::Tracker;
use metaphor_factory::gates::GateRecord;
use metaphor_factory::handoff::Handoff;
use metaphor_factory::presence::confirm_text;
use metaphor_factory::provider::Adapter;
use metaphor_factory::review::{Finding, Severity};
use metaphor_factory::run::{RunId, RunStatus};
use metaphor_factory::store::Store;

use super::{Config, ExecuteArgs, Target, execute_workflow, read_input};

mod api;
mod app;
pub(crate) mod data;
mod graph;
mod html;
mod now;
pub(crate) mod outcomes;
pub(crate) mod pages;
pub(crate) mod progress;
mod status;
mod web;
pub(crate) use data::text::command;
pub(crate) use web::serve_service;
mod work;

#[derive(Subcommand)]
pub(super) enum View {
    /// Print the read-only versioned console answer as JSON.
    Data {
        #[command(subcommand)]
        query: data::Query,
        #[arg(from_global)]
        config: PathBuf,
    },
    /// Serve the read-only console on 127.0.0.1 until stopped.
    Serve {
        /// Leave unset to let the system choose an available port.
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Preview a policy using the same compiler as plan.
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Inspect a draft alongside the catalogue without importing it.
        #[arg(long)]
        candidate: Option<PathBuf>,
        #[arg(from_global)]
        config: PathBuf,
    },
    /// Resolve a project and its configured environment.
    Project(Target),
    /// Read a run's DIT issue, including ownership, blockers and acceptance criteria.
    Task { id: RunId },
    /// Show the installed implementation and review capabilities.
    Agents,
    /// Show configured workspaces and local state paths.
    Settings,
    /// Total reported usage by run, issue, source project ID, provider and UTC week.
    Usage,
    /// Inspect a run and its current evidence.
    Show {
        id: RunId,
        #[arg(long)]
        findings: bool,
    },
    /// Display the validated execution plan recorded for a run.
    Plan { id: RunId },
    /// Display the recorded patch for a run.
    Patch { id: RunId },
    /// Follow a local run from an event cursor.
    Follow {
        id: RunId,
        #[arg(long, default_value_t = 0)]
        after: i64,
    },
    /// Execute a task while following its local events. Ctrl-C requests cancellation.
    Execute(ExecuteArgs),
    /// Confirm a tested revision or a decision on a technical plan.
    Approve(super::ApproveArgs),
}

pub(super) fn run(
    view: Option<View>,
    config: Result<Config, crate::config::ConfigError>,
    out: impl Write,
) -> anyhow::Result<()> {
    if let Some(View::Data {
        query,
        config: path,
    }) = view
    {
        return data::terminal(config.as_ref().ok(), &path, query, Terminal(out));
    }
    safely(config, out, |config, out| display(view, config, out))
}

fn display(view: Option<View>, config: &Config, mut out: impl Write) -> anyhow::Result<()> {
    match view {
        None => overview(config, &mut out),
        Some(View::Data { .. }) => unreachable!("handled before rendering"),
        Some(View::Serve {
            port,
            config: path,
            policy,
            candidate,
        }) => {
            let inspection =
                graph::Inspection::load(config, policy.as_deref(), candidate.as_deref())?;
            web::serve(config, &path, port, &inspection, &mut out)
        }
        Some(View::Project(target)) => super::write_json(out, &target.resolve(config)?),
        Some(View::Task { id }) => {
            let store = Store::open_for_read(&config.database_path())?;
            let task = store.run(id)?.task;
            let details = Tracker::Registered(task.tracker()).describe(task.issue())?;
            writeln!(out, "{}", multiline(&details))?;
            Ok(())
        }
        Some(View::Agents) => agents(config, &mut out),
        Some(View::Settings) => settings(config, &mut out),
        Some(View::Usage) => {
            let store = Store::open_for_read(&config.database_path())?;
            let totals = store.usage_totals()?;
            if config.workspace_limits.is_empty() {
                return super::write_json(out, &totals);
            }
            let store = store.with_workspace_limits(config.workspace_limits.clone());
            let mut result = serde_json::to_value(totals)?;
            result["workspace_limits"] = serde_json::to_value(store.workspace_usage()?)?;
            super::write_json(out, &result)
        }
        Some(View::Show { id, findings }) => show(config, id, findings, &mut out),
        Some(View::Plan { id }) => plan(config, id, &mut out),
        Some(View::Patch { id }) => patch(config, id, &mut out),
        Some(View::Follow { id, after }) => progress::follow(config, id, after, &mut out),
        Some(View::Execute(args)) => execute_workflow(&args, config, out, true),
        Some(View::Approve(args)) => crate::history_cli::console_approval(config, args, &mut out),
    }
}

fn overview(config: &Config, out: &mut impl Write) -> anyhow::Result<()> {
    writeln!(out, "Metaphor Factory")?;
    if let Some(message) = metaphor_factory::safety::reason(config.state_dir()) {
        writeln!(out, "Factory stopped: {}", printable(&message))?;
    }
    let database = config.database_path();
    if database.try_exists()? {
        let store = Store::open_for_read(&database)?;
        show_overlap(config, &store, None, out)?;
        for id in store.recent_runs(12)? {
            let audit = config.audit(&store, id)?;
            let run = audit.run;
            let status = if run.status == RunStatus::GateHeld
                && audit
                    .technical_plan
                    .is_some_and(|plan| plan.decision == "pending")
            {
                "technical plan pending".to_owned()
            } else {
                status::brief(run.status, audit.stop.as_ref())
            };
            writeln!(
                out,
                "{}  {}  {} #{}",
                run.id.get(),
                printable(&status),
                run.task.tracker(),
                run.task.issue()
            )?;
        }
    } else {
        writeln!(
            out,
            "No runs registered. Use run register to link a DIT issue."
        )?;
    }
    writeln!(
        out,
        "Use console show <run> for evidence or console --help for all views."
    )?;
    Ok(())
}

fn show_overlap(
    config: &Config,
    store: &Store,
    id: Option<RunId>,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    if config.overlap.mode != metaphor_factory::overlap::Mode::Off {
        for report in store.overlap_estimates(id)? {
            let action = if report["held"] == true {
                "held"
            } else {
                "advisory"
            };
            let partial = if report["partial"] == true {
                " (partial)"
            } else {
                ""
            };
            writeln!(
                out,
                "Run {}  overlap estimate  {}  {action}{partial}  {}",
                report["run_id"],
                report["estimate"].as_str().unwrap_or_default(),
                printable(&report["files"].to_string())
            )?;
            if let Some(status) = report["pull_requests"].as_str() {
                writeln!(out, "  Pull requests  {status}")?;
            }
            for pair in report["comparisons"].as_array().into_iter().flatten() {
                let peer = pair["other_run"].as_i64().map_or_else(
                    || format!("PR {}", pair["pull_request"]),
                    |id| format!("run {id}"),
                );
                let evidence = pair["symbol"]
                    .as_str()
                    .or_else(|| pair["contract"].as_str())
                    .unwrap_or_default();
                writeln!(
                    out,
                    "  {peer}  {}  {}  {} / {}",
                    pair["estimate"].as_str().unwrap_or_default(),
                    printable(evidence),
                    printable(&pair["files"].to_string()),
                    printable(&pair["other_files"].to_string())
                )?;
                if let Some(revision) = pair["revision"].as_str() {
                    writeln!(out, "    Revision  {}", printable(revision))?;
                }
                if let Some(order) = pair["order"].as_str() {
                    writeln!(out, "    {}", printable(order))?;
                }
                if let Some(reason) = pair["override"]["reason"].as_str() {
                    writeln!(
                        out,
                        "    Override  {}  {}",
                        printable(&pair["override"]["operator"].to_string()),
                        printable(reason)
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn agents(config: &Config, out: &mut impl Write) -> anyhow::Result<()> {
    use metaphor_factory::model_policy::Provider;
    use metaphor_factory::provider::Role;
    for entry in config.providers.entries() {
        let adapter = entry.install(&metaphor_factory::spaces::Account::default());
        let (label, limit) = match entry.adapter {
            Provider::Codex if adapter.supports_role(Role::Review) => {
                ("Codex  review in a read-only sandbox", "")
            }
            Provider::Claude if adapter.supports_role(Role::Implement) => (
                "Claude Code  implementation with file edits in the worktree, no commands",
                "",
            ),
            Provider::Codex => ("Codex", "implementation with worktree writes"),
            Provider::Claude => ("Claude Code", "review with tools disabled"),
            Provider::Generic => ("Generic CLI", "operator-defined roles"),
        };
        if config.providers.is_explicit() {
            writeln!(out, "{}  {label}", entry.id)?;
        } else {
            writeln!(out, "{label}  {limit}")?;
        }
        match adapter.probe() {
            Ok(capabilities) => super::write_json(&mut *out, &capabilities)?,
            Err(_) => writeln!(out, "Capability probe unavailable")?,
        }
    }
    Ok(())
}

fn settings(config: &Config, out: &mut impl Write) -> anyhow::Result<()> {
    writeln!(
        out,
        "Local state  {}",
        printable(&config.state_dir().display().to_string())
    )?;
    for (name, workspace) in &config.workspaces {
        writeln!(
            out,
            "{}  {}",
            printable(name),
            printable(&workspace.root.display().to_string())
        )?;
        for environment in workspace.environment_names() {
            writeln!(out, "  {}", printable(environment))?;
        }
    }
    Ok(())
}

fn directory(config: &Config, id: RunId) -> PathBuf {
    config
        .state_dir()
        .join("artifacts")
        .join(format!("run-{}", id.get()))
}

fn plan(config: &Config, id: RunId, out: &mut impl Write) -> anyhow::Result<()> {
    Store::open_for_read(&config.database_path())?.run(id)?;
    let path = directory(config, id).join("plan.json");
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            anyhow::bail!("no execution plan recorded for run {}", id.get());
        }
        Err(error) => return Err(error.into()),
    };
    // Keep UTF-8 characters whole when passing the stored JSON to the terminal.
    for line in io::BufReader::new(file).lines() {
        writeln!(out, "{}", line?)?;
    }
    Ok(())
}

fn show_plan(
    plan: &metaphor_factory::audit::PlanAudit,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    writeln!(out, "Technical plan  {}", printable(&plan.decision))?;
    writeln!(out, "Base  {}", printable(&plan.base))?;
    writeln!(out, "Policy  {}", printable(&plan.policy))?;
    writeln!(out, "Plan digest  {}", printable(&plan.digest))?;
    if let Some(finding) = &plan.finding {
        writeln!(out, "Plan finding  {}", printable(finding))?;
    }
    if let (Some(name), Some(at)) = (&plan.operator, &plan.decided_at) {
        writeln!(
            out,
            "Plan decision by {} at {}",
            printable(name),
            printable(at)
        )?;
    }
    // Re-encode string fields on one line each. Terminal escapes unsafe Unicode.
    let document: serde_json::Value = serde_json::from_str(&plan.document)?;
    if let Some(evidence) = plan.topic_files() {
        writeln!(out, "Plan topics  {}", printable(&evidence))?;
    }
    writeln!(out, "Untrusted planner JSON")?;
    serde_json::to_writer_pretty(&mut *out, &document)?;
    writeln!(out)?;
    Ok(())
}

fn show_slot(slot: &metaphor_factory::audit::SlotAudit, out: &mut impl Write) -> io::Result<()> {
    let state = if slot.recovery_required {
        "recovery required"
    } else {
        "reserved"
    };
    writeln!(out, "Ports {}–{}  {state}", slot.first_port, slot.last_port)
}

fn show_limits(audit: &metaphor_factory::audit::RunAudit, out: &mut impl Write) -> io::Result<()> {
    for message in [&audit.limit_hold, &audit.limit_warning]
        .into_iter()
        .flatten()
    {
        writeln!(out, "{}", printable(message))?;
    }
    Ok(())
}

fn show_health(health: &serde_json::Value, out: &mut impl Write) -> io::Result<()> {
    if health["status"] == "partial" {
        writeln!(
            out,
            "Health comparison partial  only changed files were compared"
        )?;
        writeln!(
            out,
            "Reason  {}",
            printable(health["reason"].as_str().unwrap_or_default())
        )?;
        writeln!(
            out,
            "{}",
            printable(health["not_compared"].as_str().unwrap_or_default())
        )?;
        if health["added"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        {
            return writeln!(
                out,
                "Advisory health additions  none found in changed files"
            );
        }
    } else if let Some(reason) = health["reason"].as_str() {
        return writeln!(out, "Health comparison skipped  {}", printable(reason));
    }
    writeln!(
        out,
        "Advisory health additions  {}",
        printable(&health["added"].to_string())
    )
}

fn show_planning(
    audit: &metaphor_factory::audit::RunAudit,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    if let Some(team) = &audit.team {
        writeln!(
            out,
            "Team  {}  open disagreements {}",
            serde_json::to_string(&team.by_kind)?,
            team.open_disagreements
        )?;
    }
    if let Some(size) = &audit.change_size {
        writeln!(
            out,
            "Change size  {}",
            printable(&serde_json::to_string(size)?)
        )?;
    }
    if let Some(slice) = &audit.slice {
        writeln!(
            out,
            "Slice {} of {}  plan run {}  {} later slice(s){}",
            slice.position,
            slice.total,
            slice.root,
            slice.total.saturating_sub(slice.position),
            if slice.stopped { " (stopped)" } else { "" }
        )?;
    }
    if let Some(plan) = &audit.technical_plan {
        show_plan(plan, out)?;
    }
    Ok(())
}

fn show_preview(store: &Store, id: RunId, out: &mut impl Write) -> anyhow::Result<()> {
    if let Some(view) = store.preview(id)? {
        writeln!(
            out,
            "Preview  {}  {}  healthy={}  {}",
            view.address,
            view.state,
            view.healthy,
            view.revision.as_str()
        )?;
    }
    Ok(())
}

fn show_switches(
    audit: &metaphor_factory::audit::RunAudit,
    out: &mut impl Write,
) -> io::Result<()> {
    for change in &audit.provider_switches {
        writeln!(out, "{}", printable(&change.summary()))?;
    }
    Ok(())
}

fn provider_note(audit: &metaphor_factory::audit::RunAudit) -> Option<&'static str> {
    audit
        .approvals
        .iter()
        .any(|approval| approval.presence.covers_providers == Some(false))
        .then_some("An approval proof does not cover providers.")
}

fn show_status(audit: &metaphor_factory::audit::RunAudit, out: &mut impl Write) -> io::Result<()> {
    writeln!(
        out,
        "Run {}  {}  DIT {} #{}",
        audit.run.id.get(),
        status::label(audit),
        audit.run.task.tracker(),
        audit.run.task.issue()
    )?;
    if let Some(stop) = &audit.stop {
        writeln!(out, "{}", printable(&stop.to_string()))?;
    }
    Ok(())
}

fn show(config: &Config, id: RunId, findings: bool, out: &mut impl Write) -> anyhow::Result<()> {
    let store = config.configure_limits(Store::open_for_read(&config.database_path())?);
    let audit = config.audit(&store, id)?;
    show_status(&audit, out)?;
    show_overlap(config, &store, Some(id), out)?;
    if let Some(slot) = &audit.slot {
        show_slot(slot, out)?;
    }
    show_limits(&audit, out)?;
    if let Some(health) = &audit.health {
        show_health(health, out)?;
    }
    show_planning(&audit, out)?;
    show_preview(&store, id, out)?;
    show_comparisons(&audit, out)?;
    for attempt in &audit.attempts {
        show_attempt(out, attempt)?;
        show_usage(out, attempt)?;
    }
    show_switches(&audit, out)?;
    if let Some(review) = &audit.review {
        if let Some(notice) = &review.same_adapter_review {
            writeln!(out, "{}", printable(notice))?;
        }
        writeln!(out, "Tested revision  {}", printable(&review.revision))?;
        writeln!(out, "Environment  {}", printable(&review.environment))?;
        writeln!(out, "Policy  {}", printable(&review.policy))?;
        writeln!(out, "Review findings  {}", review.findings)?;
        if !review.criteria.is_empty() {
            show_criteria(&store, id, &audit, out)?;
        }
    }
    if let Some(totals) = &audit.finding_outcomes {
        outcomes::show(&store, id, totals, findings, out)?;
    }
    show_approvals(&audit, out)?;
    if let Some(previous) = audit.predecessor_run {
        writeln!(out, "Replaces run  {previous}")?;
    }
    if let Some(publication) = audit.dit_publication {
        writeln!(
            out,
            "DIT publication  {}",
            serde_json::to_string(&publication)?.trim_matches('"')
        )?;
    }
    let artifacts = directory(config, id);
    if artifacts.try_exists()? {
        for gate in &audit.baseline {
            let fixed = if gate.fixed { " (fixed)" } else { "" };
            writeln!(
                out,
                "Baseline  {}  {}{fixed}",
                printable(&gate.name),
                printable(&gate.outcome)
            )?;
        }
        if let Some(last) = audit
            .attempts
            .iter()
            .filter_map(|attempt| attempt.round)
            .max()
        {
            round_receipts(&artifacts, last, out)?;
        }
        gate_receipts(&artifacts, out)?;
        if audit.review.is_some() {
            resumed_receipts(&artifacts, "ci-resume-", "GitHub Actions", out)?;
            resumed_receipts(&artifacts, "extension-resume-", "Extensions", out)?;
        }
        if artifacts.join("plan.json").try_exists()? {
            writeln!(out, "Execution plan  console plan {}", id.get())?;
        }
        writeln!(
            out,
            "Artifacts  {}",
            printable(&artifacts.display().to_string())
        )?;
    }
    if findings {
        let path = artifacts.join("review-details.json");
        if path.try_exists()? {
            let review: Findings = serde_json::from_slice(&read_input(&path)?)?;
            writeln!(out, "{}", printable(&review.summary))?;
            show_findings(&review, out)?;
        } else {
            writeln!(out, "Review text unavailable for this run.")?;
        }
    }
    Ok(())
}

fn show_approvals(
    audit: &metaphor_factory::audit::RunAudit,
    out: &mut impl Write,
) -> io::Result<()> {
    if let Some(note) = provider_note(audit) {
        writeln!(out, "{note}")?;
    }
    for approval in &audit.approvals {
        writeln!(
            out,
            "{}  {}  {}",
            status::approval(audit, approval.attempt, "Recorded approval"),
            printable(&approval.revision),
            printable(&approval.recorded_at)
        )?;
    }
    Ok(())
}

fn show_comparisons(
    audit: &metaphor_factory::audit::RunAudit,
    out: &mut impl Write,
) -> io::Result<()> {
    for decision in &audit.gate_decisions {
        if decision.outcome == "failed"
            && let Some(reason) = &decision.reason
        {
            writeln!(
                out,
                "Gate  {}  failed  {}",
                printable(&decision.gate),
                printable(reason)
            )?;
        }
    }
    Ok(())
}

fn show_attempt(
    out: &mut impl Write,
    attempt: &metaphor_factory::audit::AttemptAudit,
) -> io::Result<()> {
    let duration = attempt
        .duration_seconds
        .map_or_else(|| "in progress".to_owned(), |seconds| format!("{seconds}s"));
    if let Some(round) = attempt.round {
        write!(out, "Round {round}  ")?;
    }
    writeln!(
        out,
        "Attempt {}  {}  {}  {}  {} events",
        attempt.id,
        printable(attempt.role.as_deref().unwrap_or("unavailable")),
        printable(&attempt.status),
        duration,
        attempt.event_count
    )?;
    if let Some(provider) = &attempt.provider {
        writeln!(
            out,
            "  {}  version {}  requested {}  reported {}  permissions {}",
            printable(provider),
            printable(attempt.tool_version.as_deref().unwrap_or("unknown")),
            printable(attempt.requested_model.as_deref().unwrap_or("unknown")),
            printable(attempt.reported_model.as_deref().unwrap_or("unknown")),
            printable(attempt.permission_profile.as_deref().unwrap_or("unknown"))
        )?;
    }
    Ok(())
}

fn show_usage(
    out: &mut impl Write,
    attempt: &metaphor_factory::audit::AttemptAudit,
) -> anyhow::Result<()> {
    if let Some(usage) = &attempt.usage {
        writeln!(
            out,
            "  Usage  {}  {}",
            printable(attempt.provider.as_deref().unwrap_or("unknown")),
            serde_json::to_string(usage)?
        )?;
    }
    Ok(())
}

fn show_criteria(
    store: &Store,
    id: RunId,
    audit: &metaphor_factory::audit::RunAudit,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let cell = |text: &str| {
        printable(text)
            .replace(['\n', '\t'], " ")
            .replace('|', "\\|")
    };
    writeln!(out, "Criterion ID | Acceptance criterion | Evidence")?;
    for (key, criterion) in store.review_criteria(id)? {
        let accepted = audit.finding_decisions.iter().any(|decision| {
            audit
                .review
                .as_ref()
                .is_some_and(|review| review.attempt == decision.attempt)
                && decision.finding == key
                && decision.disposition == "accepted"
        });
        let suffix = if accepted { " (accepted)" } else { "" };
        writeln!(
            out,
            "{} | {} | {}{suffix}",
            cell(&key),
            cell(&criterion.text),
            cell(&criterion.evidence_label())
        )?;
    }
    Ok(())
}

fn show_findings(review: &Findings, out: &mut impl Write) -> anyhow::Result<()> {
    for severity in Severity::DESCENDING {
        let mut group = review
            .findings
            .iter()
            .filter_map(|finding| match finding {
                Finding::Structured(finding) if finding.details.severity == severity => {
                    Some(finding)
                }
                _ => None,
            })
            .peekable();
        if group.peek().is_none() {
            continue;
        }
        writeln!(out, "  {}", severity.as_str())?;
        for finding in group {
            let details = &finding.details;
            let file = details
                .file
                .as_deref()
                .and_then(Path::to_str)
                .unwrap_or("no file");
            let mut location = printable(file);
            if let Some(line) = details.line {
                use std::fmt::Write as _;
                write!(location, ":{line}")?;
            }
            let anchor = if finding.anchored {
                ""
            } else {
                " (unanchored)"
            };
            writeln!(
                out,
                "    {} {}{anchor}  {}",
                printable(&finding.id),
                location,
                printable(&details.summary)
            )?;
            writeln!(
                out,
                "      Scenario  {}",
                printable(&details.failure_scenario)
            )?;
            writeln!(
                out,
                "      Suggested fix  {}",
                printable(&details.suggested_fix)
            )?;
        }
    }
    for finding in &review.findings {
        if let Finding::Legacy(message) = finding {
            writeln!(out, "  - {}", printable(message))?;
        }
    }
    Ok(())
}

fn round_receipts(artifacts: &Path, last: u8, out: &mut impl Write) -> anyhow::Result<()> {
    for round in 1..=last {
        let dir = artifacts.join(format!("round-{round}"));
        writeln!(out, "Round {round}")?;
        let changes = dir.join("changes.json");
        if changes.try_exists()? {
            let details: serde_json::Value = serde_json::from_slice(&read_input(&changes)?)?;
            writeln!(
                out,
                "  Revision  {}",
                printable(details["tested"].as_str().unwrap_or_default())
            )?;
        }
        let protected = dir.join("protected-path.json");
        if protected.try_exists()? {
            let path: String = serde_json::from_slice(&read_input(&protected)?)?;
            writeln!(out, "  Protected path changed  {}", printable(&path))?;
        }
        gate_receipts(&dir, out)?;
    }
    Ok(())
}

fn gate_receipts(artifacts: &Path, out: &mut impl Write) -> anyhow::Result<()> {
    for index in 0..256 {
        let path = artifacts.join(format!("gate-{index}.json"));
        if !path.try_exists()? {
            break;
        }
        show_gate(&path, out)?;
        for prefix in ["repeat", "base"] {
            let stem = artifacts.join(format!("{prefix}-{index}"));
            for extra in [stem.with_extension("json"), stem.join("gate-0.json")] {
                if extra.try_exists()? {
                    writeln!(out, "  Comparison  {prefix}")?;
                    show_gate(&extra, out)?;
                }
            }
        }
    }
    if artifacts.join("browser-skipped.json").try_exists()? {
        writeln!(out, "Browser  not needed (no interface paths changed)")?;
    }
    let completion = artifacts.join("completion.json");
    if completion.try_exists()? {
        show_gate(&completion, out)?;
    }
    Ok(())
}

fn resumed_receipts(
    artifacts: &Path,
    prefix: &str,
    label: &str,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let mut indices = Vec::new();
    for entry in fs::read_dir(artifacts)? {
        let entry = entry?;
        if let Some(index) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_prefix(prefix))
            .and_then(|s| s.strip_suffix(".json"))
            .and_then(|s| s.parse::<usize>().ok())
            && entry.file_type()?.is_file()
        {
            indices.push(index);
        }
    }
    if !indices.is_empty() {
        writeln!(out, "{label} checked on resume")?;
        indices.sort_unstable();
        for index in indices {
            show_gate(&artifacts.join(format!("{prefix}{index}.json")), out)?;
        }
    }
    Ok(())
}

fn show_gate(path: &Path, out: &mut impl Write) -> anyhow::Result<()> {
    let receipt: GateRecord = serde_json::from_slice(&read_input(path)?)?;
    let outcome = serde_json::to_string(&receipt.outcome)?;
    writeln!(
        out,
        "Gate  {}  {}",
        printable(&receipt.name),
        receipt
            .ci
            .as_ref()
            .map_or(outcome.trim_matches('"'), |ci| ci.state())
    )?;
    if let Some(skipped) = receipt.skipped {
        writeln!(
            out,
            "  {}  {}",
            printable(&skipped.reason),
            printable(&serde_json::to_string(&skipped.files)?)
        )?;
    }
    if let Some(path) = receipt.reused_from {
        writeln!(out, "  Reused  {}", printable(&path.to_string_lossy()))?;
    }
    if let Some(url) = receipt.ci.as_ref().and_then(|ci| ci.job_url()) {
        writeln!(out, "  GitHub Actions  {url}")?;
    }
    if let Some(scope) = receipt.ci.as_ref().and_then(|ci| ci.scope()) {
        writeln!(out, "  {scope}")?;
    }
    if let Some(extension) = receipt.extension {
        writeln!(
            out,
            "  Extension  {}",
            printable(&serde_json::to_string(&extension)?)
        )?;
    }
    if let Some(hidden) = receipt.hidden {
        writeln!(
            out,
            "  Private scenario details  {}",
            printable(&hidden.details.to_string_lossy())
        )?;
    }
    if let Some(browser) = receipt.browser {
        let gallery = path.with_file_name("browser.html");
        if gallery.try_exists()? {
            writeln!(
                out,
                "  Browser review  {}",
                printable(&gallery.to_string_lossy())
            )?;
        } else {
            writeln!(out, "  Browser pictures unavailable")?;
        }
        writeln!(out, "  {}", printable(&browser.limits))?;
        if let Some(note) = browser.comparison {
            writeln!(out, "  {}", printable(&note))?;
        }
    }
    if let Some(details) = receipt.diagnostics {
        writeln!(
            out,
            "  Command  {}",
            printable(&serde_json::to_string(&details.command)?)
        )?;
        writeln!(out, "  Duration  {} ms", details.duration_ms)?;
        if let Some(reason) = details.failure_reason {
            writeln!(
                out,
                "  Reason  {}",
                serde_json::to_string(&reason)?.trim_matches('"')
            )?;
            if let Some(name) = details.output_artifact.as_deref() {
                show_gate_output(path, name, out)?;
            }
        }
        if details.output_truncated {
            writeln!(out, "  Output truncated")?;
        }
    }
    Ok(())
}

fn show_gate_output(receipt: &Path, name: &Path, out: &mut impl Write) -> anyhow::Result<()> {
    const LIMIT: u64 = 256 * 1024;
    use std::os::unix::fs::OpenOptionsExt;

    let stem = receipt.file_stem().and_then(std::ffi::OsStr::to_str);
    let filename = name.file_name().and_then(std::ffi::OsStr::to_str);
    let valid_name = stem.zip(filename).is_some_and(|(stem, filename)| {
        name.as_os_str() == filename
            && filename
                .strip_prefix(stem)
                .is_some_and(|suffix| suffix.starts_with('-'))
            && name.extension().is_some_and(|extension| extension == "log")
    });
    anyhow::ensure!(valid_name, "invalid gate output artifact name");
    let log = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(receipt.with_file_name(name))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            writeln!(out, "  Gate output unavailable.")?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        log.metadata()?.is_file(),
        "gate output is not a regular file"
    );
    let mut bytes = Vec::new();
    log.take(LIMIT + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        u64::try_from(bytes.len())? <= LIMIT,
        "gate output exceeds the size limit"
    );
    let output = String::from_utf8_lossy(&bytes);
    let lines: Vec<_> = output.lines().rev().take(8).collect();
    for line in lines.into_iter().rev() {
        writeln!(out, "  {}", printable(line))?;
    }
    Ok(())
}

fn patch(config: &Config, id: RunId, out: &mut impl Write) -> anyhow::Result<()> {
    let artifacts = directory(config, id);
    let handoff = match read_input(&artifacts.join("handoff.json")) {
        Ok(bytes) => Handoff::decode(&bytes)?,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            let Some((round, path)) = latest_round_patch(&artifacts)? else {
                let worktree = config
                    .state_dir()
                    .join(format!("worktrees/run-{}", id.get()));
                if worktree.is_dir() {
                    anyhow::bail!(
                        "No patch recorded for run {}. Work was not committed. Inspect {}.",
                        id.get(),
                        printable(&worktree.display().to_string())
                    );
                }
                anyhow::bail!("No patch recorded for run {}.", id.get());
            };
            let bytes = fs::read(path)?;
            writeln!(out, "Round {round} patch was not reviewed.")?;
            writeln!(out, "{}", multiline(&String::from_utf8_lossy(&bytes)))?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let details = handoff.details();
    anyhow::ensure!(
        details.run_id == id.get(),
        "handoff belongs to a different run"
    );
    let root = config
        .state_dir()
        .join("worktrees")
        .join(format!("run-{}", id.get()));
    // Repairs add commits, so show the whole change since the approved base.
    let repaired = artifacts.join("round-1").try_exists()?;
    let base = repaired.then_some(&details.base);
    let patch = metaphor_factory::worktree::show_patch(&root, base, &details.tested)?;
    writeln!(out, "{}", multiline(&String::from_utf8_lossy(&patch)))?;
    Ok(())
}

fn latest_round_patch(artifacts: &Path) -> io::Result<Option<(u8, PathBuf)>> {
    let entries = match fs::read_dir(artifacts) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut latest = None;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(round) = name
            .to_str()
            .and_then(|name| name.strip_prefix("round-"))
            .and_then(|number| number.parse::<u8>().ok())
        else {
            continue;
        };
        let path = entry.path().join("changes.patch");
        if latest.as_ref().is_none_or(|(last, _)| round > *last)
            && entry.file_type()?.is_dir()
            && path.try_exists()?
        {
            latest = Some((round, path));
        }
    }
    Ok(latest)
}

pub(super) fn confirm(
    config: &Config,
    args: &super::ApproveArgs,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    if args.plan.is_none()
        && let Some(approval) = &config.approval
    {
        approval.require_operator()?;
    }
    let id = args.id;
    let revision = args.revision.as_str();
    let operator = args.operator.as_str();
    let store = Store::open_for_read(&config.database_path())?;
    let audit = config.audit(&store, id)?;
    if let Some(digest) = &args.plan {
        let plan = audit
            .technical_plan
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no technical plan"))?;
        anyhow::ensure!(
            plan.base == revision && plan.digest == *digest && plan.decision == "pending",
            "pending plan does not match base and digest"
        );
        show_plan(plan, out)?;
        let action = if args.reject { "Reject" } else { "Approve" };
        writeln!(
            out,
            "{action} plan for run {} as {}. Type the plan digest to confirm.",
            id.get(),
            printable(operator)
        )?;
        return confirm_text(digest, out);
    }
    let review = audit
        .review
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("run has no review receipt"))?;
    anyhow::ensure!(
        review.revision == revision,
        "revision does not match recorded review"
    );
    show_switches(&audit, out)?;
    if !review.criteria.is_empty() {
        show_criteria(&store, id, &audit, out)?;
    }
    writeln!(
        out,
        "Approve run {} in {} as {}.",
        id.get(),
        printable(&review.environment),
        printable(operator)
    )?;
    if config.approval.is_some() {
        out.flush()?;
        return Ok(());
    }
    writeln!(out, "Type the tested revision to confirm: {revision}")?;
    confirm_text(revision, out)
}

fn unsafe_char(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\t'))
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180e}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

fn multiline(text: &str) -> String {
    text.chars().filter(|&c| !unsafe_char(c)).collect()
}

fn printable(text: &str) -> String {
    multiline(text).replace(['\n', '\t'], " ")
}

// Filter both the view and its error. Either can repeat untrusted text.
pub(super) fn safely<W: Write>(
    config: Result<Config, impl Into<anyhow::Error>>,
    out: W,
    view: impl FnOnce(&Config, Terminal<W>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    config
        .map_err(Into::into)
        .and_then(|config| view(&config, Terminal(out)))
        .map_err(|error| anyhow::anyhow!("{}", multiline(&format!("{error:#}"))))
}

// Console views write formatted text or JSON string fragments. Escape controls
// in JSON too, preserving the exact value for readers that parse the output.
pub(super) struct Terminal<W>(pub(super) W);

impl<W: Write> Write for Terminal<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
        let mut start = 0;
        for (offset, c) in text.char_indices().filter(|&(_, c)| unsafe_char(c)) {
            self.0.write_all(&bytes[start..offset])?;
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(self.0, "\\u{unit:04x}")?;
            }
            start = offset + c.len_utf8();
        }
        self.0.write_all(&bytes[start..])?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod health_tests {
    use serde_json::{Value, json};

    fn render(note: &Value) -> String {
        let mut bytes = Vec::new();
        super::show_health(note, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn partial_health_explains_scope_even_without_additions() {
        let mut note = json!({
            "status": "partial", "reason": "file limit", "not_compared": "No totals.",
            "added": {}
        });
        let text = render(&note);
        assert_eq!(
            text,
            "Health comparison partial  only changed files were compared\nReason  file limit\nNo totals.\nAdvisory health additions  none found in changed files\n"
        );
        note["added"] = json!({"cycles":[{"value":2}]});
        assert!(
            render(&note).ends_with("Advisory health additions  {\"cycles\":[{\"value\":2}]}\n")
        );
    }

    #[test]
    fn skipped_and_full_health_keep_their_original_output() {
        assert_eq!(
            render(&json!({"status":"skipped","reason":"time limit"})),
            "Health comparison skipped  time limit\n"
        );
        assert_eq!(
            render(&json!({"added":{"copies":[{"value":1}]}})),
            "Advisory health additions  {\"copies\":[{\"value\":1}]}\n"
        );
    }
}
