use super::{
    Job, Result, Store,
    text::{signals, utc},
};
use crate::recovery::{Plan, message};
use std::fmt::Write as _;

impl Job {
    pub(super) fn recovery_comments(&mut self, store: &Store) -> Result<bool> {
        let db = &store.connection;
        let mut query = db.prepare(
            "SELECT e.id,e.at,e.state,e.reason,e.authority,e.measurements,r.plan
            FROM recovery_events e JOIN recoveries r USING(incident)
            WHERE incident=?1 AND e.id>?2 ORDER BY e.id",
        )?;
        let events = query
            .query_map(
                (self.id, self.work.recovery_event.unwrap_or_default()),
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<String>>(6)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, at, state, reason, authority, measurements, plan) in events {
            let facts = serde_json::from_str(&measurements)?;
            let action = if let Some(raw) = plan {
                let p: Plan = serde_json::from_str(&raw)?;
                format!("{} from {} to {}", p.step.name(), p.from, p.to)
            } else {
                "no step".into()
            };
            let mut text = format!(
                "Recovery {state} at {}\nStep  {action}\nResult  {reason} — {}\nAuthority  {}\n",
                utc(db, at)?,
                message(&reason),
                authority.as_deref().unwrap_or("none")
            );
            signals(db, &facts, &mut text)?;
            if let Some(time) = facts.recovered_at {
                writeln!(text, "Recovery measured at  {}", utc(db, time)?)?;
            }
            write!(text, "metaphor-factory recovery show {}", self.id)?;
            if self.comment(&format!("recovery{id}"), &text).is_err() {
                self.failed("recovery comment unavailable");
                return Ok(false);
            }
            self.work.recovery_event = Some(id);
            self.save(db, false)?;
        }
        Ok(true)
    }

    // Estimates can proceed while a step is pending. Only closure waits.
    pub(super) fn recovery_complete(&self, store: &Store) -> Result<bool> {
        let pending: bool = store.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_events WHERE incident=?1 AND id>?2)
            OR EXISTS(SELECT 1 FROM recovery_waits WHERE incident=?1)
            OR EXISTS(SELECT 1 FROM recoveries JOIN incidents ON incident=id
                WHERE incident=?1 AND (state IN ('proposed','approved','running','confirming')
                OR (state='recovered' AND json_extract(details,'$.returns')>returns)))",
            (self.id, self.work.recovery_event.unwrap_or_default()),
            |r| r.get(0),
        )?;
        Ok(!pending)
    }
}
