//! Reconcile current owner decisions with a durable, one-way outbox.
mod channel;
pub(crate) mod facts;

use rusqlite::{Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::store::{LocalLease, NOTICE_VERSION, Store, schema_version};
use channel::{Channel, MAX_BYTES};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    channel: Channel,
    quiet_hours: Option<[Minute; 2]>,
    #[serde(default = "default_window")]
    group_seconds: u8,
    #[serde(default = "default_reminder")]
    reminder_seconds: u32,
}

fn default_window() -> u8 {
    10
}
fn default_reminder() -> u32 {
    3600
}

#[derive(Deserialize)]
#[serde(try_from = "String")]
struct Minute(u16);

impl TryFrom<String> for Minute {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let error = "expected local time HH:MM";
        let (hours, minutes) = value.split_once(':').ok_or(error)?;
        if hours.len() != 2
            || minutes.len() != 2
            || !hours
                .bytes()
                .chain(minutes.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return Err(error);
        }
        let hours: u16 = hours.parse().map_err(|_| error)?;
        let minutes: u16 = minutes.parse().map_err(|_| error)?;
        if hours >= 24 || minutes >= 60 {
            return Err(error);
        }
        Ok(Self(hours * 60 + minutes))
    }
}

#[derive(Clone, Copy)]
struct Clock {
    now: i64,
    minute: u16,
}

impl Settings {
    /// Resolve a named notification program against the operator configuration.
    #[must_use]
    pub fn bind_extension(&mut self, registry: &crate::registry::Registry) -> bool {
        if let Channel::Extension(reference) = &mut self.channel {
            return reference.bind(registry, crate::extensions::program::Kind::Notification);
        }
        true
    }

    #[must_use]
    pub fn valid(&self) -> bool {
        self.channel.valid()
            && self.group_seconds <= 30
            && self.reminder_seconds > 0
            && self
                .quiet_hours
                .as_ref()
                .is_none_or(|[start, end]| start.0 != end.0)
    }

    #[must_use]
    pub fn grouping_window(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.group_seconds.into())
    }

    fn quiet(&self, minute: u16) -> bool {
        let Some([Minute(start), Minute(end)]) = self.quiet_hours.as_ref() else {
            return false;
        };
        if start < end {
            (*start..*end).contains(&minute)
        } else {
            minute >= *start || minute < *end
        }
    }

    pub(crate) fn weekly(&self, store: &Store, counts: [usize; 4]) -> anyhow::Result<bool> {
        let [green, red, skipped, decisions] = counts;
        let minute = store.connection.query_row(
            "SELECT strftime('%H','now','localtime')*60+strftime('%M','now','localtime')",
            [],
            |row| row.get(0),
        )?;
        Ok(!self.quiet(minute) && self.channel.send(&format!(
            "Factory weekly. {green} green, {red} red, {skipped} did not run, {decisions} decisions."
        )))
    }

    #[must_use]
    pub fn test(&self) -> bool {
        self.valid() && self.channel.send("Factory notification test.")
    }
}

#[derive(Serialize)]
pub struct Notice {
    id: i64,
    #[serde(skip)]
    fact: String,
    kind: String,
    run_id: Option<i64>,
    state: String,
    created_at: i64,
    sent_at: Option<i64>,
    reminded_at: Option<i64>,
    attempts: u32,
    retry_at: Option<i64>,
    closed_at: Option<i64>,
}

impl Store {
    /// Read delivery metadata without creating or upgrading a database.
    ///
    /// # Errors
    /// Returns an error if the local outbox cannot be read.
    pub fn notices(&self) -> rusqlite::Result<Vec<Notice>> {
        if schema_version(&self.connection)? < NOTICE_VERSION {
            return Ok(Vec::new());
        }
        self.read_notices(false)
    }

    fn read_notices(&self, active: bool) -> rusqlite::Result<Vec<Notice>> {
        let mut query = self.connection.prepare(
            "SELECT id,fact,kind,nullif(run_id,0),state,created_at,sent_at,reminded_at,attempts,retry_at,closed_at
             FROM notices WHERE NOT ?1 OR closed_at IS NULL
             ORDER BY (?1 AND kind='emergency_stop') DESC,id",
        )?;
        query
            .query_map([active], |row| {
                Ok(Notice {
                    id: row.get(0)?,
                    fact: row.get(1)?,
                    kind: row.get(2)?,
                    run_id: row.get(3)?,
                    state: row.get(4)?,
                    created_at: row.get(5)?,
                    sent_at: row.get(6)?,
                    reminded_at: row.get(7)?,
                    attempts: row.get(8)?,
                    retry_at: row.get(9)?,
                    closed_at: row.get(10)?,
                })
            })?
            .collect()
    }

    /// Deliver one bounded group. Wall time determines quiet hours, while Unix
    /// timestamps determine elapsed time across a daylight saving transition.
    ///
    /// # Errors
    /// Returns an error for invalid settings or unavailable local state.
    pub fn notify(&self, settings: &Settings) -> anyhow::Result<()> {
        anyhow::ensure!(settings.valid(), "invalid notification settings");
        let clock = self.connection.query_row(
            "SELECT unixepoch(), strftime('%H','now','localtime')*60+strftime('%M','now','localtime')",
            [],
            |row| Ok(Clock { now: row.get(0)?, minute: row.get(1)? }),
        )?;
        self.pass(settings, clock)
    }

    fn pass(&self, settings: &Settings, clock: Clock) -> anyhow::Result<()> {
        // Serialize dispatchers only. No SQLite lock is held during delivery.
        let _lease = LocalLease::open(&self.path.canonicalize()?.with_extension("notify.lock"))?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let facts = self.facts(clock.now)?;
        let now = clock.now;
        for (key, fact) in &facts {
            tx.execute(
                "INSERT INTO notices(fact,kind,run_id,created_at) VALUES(?1,?2,?3,?4)
                 ON CONFLICT DO NOTHING",
                params![key, fact.kind.name(), fact.run, now],
            )?;
        }
        let quiet = settings.quiet(clock.minute);
        let mut group = Vec::new();
        let mut text = String::new();
        let mut grouped = false;
        for item in self.read_notices(true)? {
            let Some(fact) = facts.get(&item.fact) else {
                tx.execute(
                    "UPDATE notices SET closed_at=?2,retry_at=NULL,
                        state=CASE WHEN state IN ('waiting','retry') THEN 'dropped' ELSE state END
                     WHERE id=?1",
                    (item.id, now),
                )?;
                continue;
            };
            let urgent = fact.kind.urgent();
            if !urgent && quiet {
                continue;
            }
            let due = match item.state.as_str() {
                "waiting" if urgent => true,
                "waiting" => {
                    grouped |= now >= item.created_at + i64::from(settings.group_seconds);
                    grouped
                }
                "retry" => item.retry_at.is_some_and(|at| at <= now),
                "sent" => item
                    .sent_at
                    .is_some_and(|at| now >= at + i64::from(settings.reminder_seconds)),
                _ => false,
            };
            if !due || text.len() + fact.text.len() + 3 > MAX_BYTES {
                continue;
            }
            if !text.is_empty() {
                text.push_str(" / ");
            }
            text.push_str(&fact.text);
            // A crash after handing off to an external process has an unknowable
            // outcome. Reserve before sending and never replay that handoff.
            tx.execute(
                "UPDATE notices SET state='unknown',retry_at=NULL,
                    attempts=CASE WHEN state='sent' THEN 1 ELSE attempts+1 END WHERE id=?1",
                [item.id],
            )?;
            group.push(item.id);
        }
        tx.commit()?;
        if group.is_empty() {
            return Ok(());
        }
        let sent = settings.channel.send(&text);
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        for id in group {
            if sent {
                tx.execute(
                    "UPDATE notices SET
                    state=CASE WHEN sent_at IS NULL THEN 'sent' ELSE 'reminded' END,
                    reminded_at=CASE WHEN sent_at IS NOT NULL THEN ?2 END,
                    sent_at=coalesce(sent_at,?2) WHERE id=?1",
                    (id, now),
                )?;
            } else {
                tx.execute(
                    "UPDATE notices SET
                    state=CASE WHEN attempts<3 OR kind IN ('incident','incident_closed','watch_blind','watch_stopped','recovery_proposed','recovery_stopped','hotfix_approval','hotfix_owner','hotfix_main')
                        THEN 'retry' ELSE 'failed' END,
                    retry_at=CASE WHEN attempts<3 THEN ?2+60
                        WHEN kind IN ('incident','incident_closed','watch_blind','watch_stopped','recovery_proposed','recovery_stopped','hotfix_approval','hotfix_owner','hotfix_main') THEN ?2+600 END
                    WHERE id=?1",
                    (id, now),
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "notify_tests.rs"]
mod tests;
