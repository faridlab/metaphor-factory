use super::{RunId, Store, Write, printable};
use metaphor_factory::outcomes::{Details, Totals};
use metaphor_factory::review::RecordedFinding;

fn location(row: &RecordedFinding) -> String {
    let file = row
        .details
        .file
        .as_deref()
        .and_then(std::path::Path::to_str)
        .unwrap_or("no file");
    let suffix = row
        .details
        .line
        .map_or_else(String::new, |n| format!(":{n}"));
    format!("{}{suffix}", printable(file))
}

fn sensitive(details: &Details, out: &mut impl Write) -> std::io::Result<()> {
    for (status, row) in &details.sensitive {
        writeln!(
            out,
            "Sensitive  {}  {}  {}  {}  {}",
            row.details.severity.as_str(),
            printable(&status.replace('_', " ")),
            location(row),
            printable(&row.details.failure_scenario),
            printable(&row.id)
        )?;
    }
    Ok(())
}

pub(crate) fn before_approval(store: &Store, id: RunId) -> anyhow::Result<()> {
    if let Some(totals) = store.audit(id)?.finding_outcomes {
        let mut out = std::io::stderr().lock();
        writeln!(out, "{totals}")?;
        sensitive(&store.finding_details(id)?, &mut out)?;
        out.flush()?;
    }
    Ok(())
}

pub(super) fn show(
    store: &Store,
    id: RunId,
    totals: &Totals,
    verbose: bool,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    writeln!(out, "{totals}")?;
    let details = store.finding_details(id)?;
    for item in &details.open {
        let row = &item.finding;
        write!(
            out,
            "If left open: {}  {}  {}",
            printable(&row.details.failure_scenario),
            location(row),
            printable(&row.id)
        )?;
        if let Some(reason) = &item.owner_choice {
            write!(out, "  needs your choice  {}", printable(reason))?;
        } else if let Some(reason) = &item.reason {
            write!(out, "  Kept open  {}", printable(reason))?;
        }
        writeln!(out)?;
    }
    sensitive(&details, out)?;
    if verbose {
        for item in details.dismissed {
            writeln!(
                out,
                "Dismissed  {}  {}",
                printable(&item.finding.id),
                printable(&item.finding.details.summary)
            )?;
            writeln!(out, "  Reason  {}", printable(&item.reason))?;
            for cite in item.evidence {
                writeln!(
                    out,
                    "  {}:{}  {}",
                    printable(&cite.file),
                    cite.line,
                    printable(&cite.quote)
                )?;
            }
        }
    }
    Ok(())
}
