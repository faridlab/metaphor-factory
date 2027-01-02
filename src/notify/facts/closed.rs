use super::{Fact, Facts, Kind, project};
use rusqlite::{Connection, Result};

// A measured recovery can still need delivery after the watcher switches off.
// Check closed notices too. A successful or uncertain handoff is final.
pub(super) fn collect(db: &Connection, facts: &mut Facts, now: i64) -> Result<()> {
    let mut query = db.prepare(
        "SELECT i.id,i.target,i.production,
                json_extract(i.details,'$.started_at') AS started,
                json_extract(i.details,'$.recovered_at') AS recovered
         FROM incidents i
         WHERE i.reason IS NULL AND i.closed_at > ?1-86400 AND i.closed_at <= ?1
           AND typeof(started)='integer' AND typeof(recovered)='integer'
           AND started >= 0 AND recovered BETWEEN started AND i.closed_at
           AND 'incident:'||i.id IN (SELECT fact FROM notices
                                     WHERE kind='incident' AND sent_at IS NOT NULL)
           AND 'incident_closed:'||i.id NOT IN (SELECT fact FROM notices
               WHERE kind='incident_closed' AND state NOT IN ('waiting','retry'))",
    )?;
    let mut rows = query.query([now])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let name: String = row.get(1)?;
        let kind = Kind::IncidentClosed(row.get(2)?);
        let started: i64 = row.get(3)?;
        let recovered: i64 = row.get(4)?;
        facts.insert(
            format!("{}:{id}", kind.name()),
            Fact {
                kind,
                run: 0,
                text: format!(
                    "{} {} after {}. metaphor-factory watch show {id}",
                    project(&name),
                    kind.sentence(),
                    duration(recovered - started)
                ),
            },
        );
    }
    Ok(())
}

fn duration(seconds: i64) -> String {
    let minutes = seconds / 60;
    let hours = minutes / 60;
    if minutes == 0 {
        return "less than a minute".into();
    }
    if hours == 0 {
        return format!("{minutes} min");
    }
    let days = hours / 24;
    let (main, rest, unit) = match days {
        0 => (format!("{hours} h"), minutes % 60, "min"),
        1 => ("1 day".into(), hours % 24, "h"),
        _ => (format!("{days} days"), hours % 24, "h"),
    };
    if rest == 0 {
        main
    } else {
        format!("{main} {rest} {unit}")
    }
}
