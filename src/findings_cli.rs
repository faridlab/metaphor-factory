use std::io::Write;
use std::num::NonZeroU32;

use clap::Subcommand;
use metaphor_factory::findings::Group;
use metaphor_factory::store::Store;

use super::Config;

#[derive(Subcommand)]
pub(super) enum View {
    /// Show patterns seen on three or more distinct issues.
    Repeated {
        #[arg(long)]
        json: bool,
    },
    /// Preview a backlog proposal. Only --create writes to the registered tracker.
    Propose {
        group: String,
        #[arg(long)]
        create: bool,
    },
    /// Preview unreliable test issues. Only --create writes to the registered tracker.
    Unreliable {
        run: metaphor_factory::run::RunId,
        #[arg(long)]
        create: bool,
    },
    /// Record the UTC date an owner introduced a rule for this group.
    RecordRule {
        group: String,
        #[arg(long, value_name = "YYYY-MM-DD")]
        date: String,
    },
    /// Suggest reviewing recorded rules with no match during the entire window.
    StaleRules {
        #[arg(long)]
        days: NonZeroU32,
        #[arg(long)]
        json: bool,
    },
}

pub(super) fn run(view: View, config: &Config, mut out: impl Write) -> anyhow::Result<()> {
    let path = config.database_path();
    match view {
        View::Unreliable { run, create } => {
            let store = if create {
                Store::open_for_write(&path)?
            } else {
                Store::open_for_read(&path)?
            };
            writeln!(out, "{}", store.propose_unreliable(run, create)?)?;
        }
        View::Propose { group, create } => {
            let store = if create {
                Store::open_for_write(&path)?
            } else {
                Store::open_for_read(&path)?
            };
            writeln!(out, "{}", store.propose_finding(&group, create)?)?;
        }
        View::RecordRule { group, date } => {
            Store::open_for_write(&path)?.record_rule(&group, &date)?;
            writeln!(out, "Recorded rule for {group} on {date}")?;
        }
        View::Repeated { json } | View::StaleRules { json, .. } => {
            let days = match view {
                View::StaleRules { days, .. } => Some(days),
                _ => None,
            };
            let report = Store::open_for_read(&path)?.repeated_findings(days)?;
            if json {
                return super::write_json(out, &report);
            }
            match report.findings_left_out {
                0 => {}
                1 => writeln!(
                    out,
                    "1 finding left out: it failed the secret check or has invalid fields"
                )?,
                count => writeln!(
                    out,
                    "{count} findings left out: they failed the secret check or have invalid fields"
                )?,
            }
            if report.groups.is_empty() {
                writeln!(out, "No matching groups.")?;
            }
            for group in report.groups {
                show(&group, days, &mut out)?;
            }
        }
    }
    Ok(())
}

fn show(group: &Group, days: Option<NonZeroU32>, out: &mut impl Write) -> anyhow::Result<()> {
    writeln!(
        out,
        "{} · {} · {} · {} · {} distinct issues",
        group.id, group.tracker, group.category, group.severity, group.cases
    )?;
    writeln!(out, "Repeated wording  {}", group.cause)?;
    writeln!(
        out,
        "Suggestion ({})  {}",
        group.suggestion.kind, group.suggestion.text
    )?;
    if let Some(days) = days {
        writeln!(
            out,
            "No match in {days} days. Last seen {}.",
            group.last_seen
        )?;
    }
    if let Some(issue) = &group.proposal {
        writeln!(out, "Proposal  {} {issue}", group.tracker)?;
    }
    if let Some(rule) = &group.rule {
        writeln!(out, "Rule introduced {} UTC", rule.introduced)?;
        for (label, period) in [("Before", &rule.before), ("After", &rule.after)] {
            writeln!(
                out,
                "  {label}  {} cases, {} reviewed runs",
                period.cases, period.reviewed_runs
            )?;
        }
        if let Some(warning) = rule.warning {
            writeln!(out, "  {warning}")?;
        }
    }
    for evidence in &group.evidence {
        writeln!(out, "  {evidence}")?;
    }
    Ok(())
}
