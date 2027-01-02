//! Keep the provider's local clock separate from outage evidence.
use crate::{model_policy::Provider, provider::Event};
use rusqlite::Connection;
use serde_json::Value;

#[derive(Clone, Copy, Default)]
pub(crate) struct Reset {
    epoch: Option<i64>,
    local: Option<Local>,
}

impl Reset {
    pub(crate) fn observe(
        &mut self,
        provider: Option<Provider>,
        event: &Event,
        line: &[u8],
    ) -> Option<Self> {
        let Event::RateLimited { terminal, .. } = event else {
            return None;
        };
        match provider {
            Some(Provider::Claude) if !terminal => {
                let raw: Value = serde_json::from_slice(line).ok()?;
                let info = &raw["rate_limit_info"];
                if raw["type"] == "rate_limit_event" && info["status"] == "rejected" {
                    self.epoch = info["resetsAt"].as_i64();
                }
            }
            Some(Provider::Codex) => {
                let raw: Value = serde_json::from_slice(line).ok()?;
                if let crate::outage::Outage::RateLimited { resets_at } =
                    crate::outage::codex(&raw).0
                {
                    self.epoch = resets_at;
                    let message = if raw["type"] == "error" {
                        &raw["message"]
                    } else {
                        &raw["error"]["message"]
                    };
                    self.local = message.as_str().and_then(|s| {
                        plan_clock(
                            crate::outage::reconnect(s).unwrap_or(s),
                            std::env::var_os("TZ").is_some(),
                        )
                    });
                }
            }
            _ => {}
        }
        terminal.then_some(*self)
    }

    pub(super) fn resolve(self, db: &Connection, now: i64) -> rusqlite::Result<Option<i64>> {
        if let Some(local) = self.local {
            return local.resolve(db, now);
        }
        Ok(self.epoch.filter(|&at| at > now && at <= now + 35 * 86400))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Local {
    date: Option<(u32, u32, u32)>,
    hour: u32,
    minute: u32,
}

impl Local {
    pub(super) fn resolve(self, db: &Connection, now: i64) -> rusqlite::Result<Option<i64>> {
        let date = self.date.map(|(y, m, d)| format!("{y:04}-{m:02}-{d:02}"));
        let value: Option<i64> = db.query_row(
            "WITH t(local) AS (SELECT coalesce(?1,date(?2,'unixepoch','localtime')) || ?3)
             SELECT CASE WHEN datetime(local,'+0 seconds')=local THEN unixepoch(local,'utc') END FROM t",
            (date, now, format!(" {:02}:{:02}:00", self.hour, self.minute)),
            |r| r.get(0),
        )?;
        Ok(value
            .filter(|&at| (now - 120..=now + 35 * 86400).contains(&at))
            .map(|at| at.max(now)))
    }
}

fn ordinal(text: &str) -> Option<u32> {
    let day: u32 = text.get(..text.len().checked_sub(2)?)?.parse().ok()?;
    let suffix = match day {
        1 | 21 | 31 => "st",
        2 | 22 => "nd",
        3 | 23 => "rd",
        _ => "th",
    };
    ((1..=31).contains(&day) && text == format!("{day}{suffix}")).then_some(day)
}

pub(super) fn plan_clock(text: &str, zone: bool) -> Option<Local> {
    if zone || !crate::outage::plan_limit(text) {
        return None;
    }
    let (_, tail) = text
        .rsplit_once(" try again at ")
        .or_else(|| text.rsplit_once(" Try again at "))?;
    let (head, period) = tail.strip_suffix('.')?.rsplit_once(' ')?;
    let (date, time) = if let Some((date, time)) = head.rsplit_once(' ') {
        let (month, rest) = date.split_once(' ')?;
        let (day, year) = rest.split_once(", ")?;
        let month = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]
        .iter()
        .position(|&m| m == month)?;
        if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (
            Some((
                year.parse().ok()?,
                u32::try_from(month).ok()? + 1,
                ordinal(day)?,
            )),
            time,
        )
    } else {
        (None, head)
    };
    let (left, right) = time.split_once(':')?;
    let hour: u32 = left.parse().ok()?;
    let minute: u32 = right.parse().ok()?;
    if !(1..=12).contains(&hour) || minute >= 60 || time != format!("{hour}:{minute:02}") {
        return None;
    }
    let hour = hour % 12
        + match period {
            "AM" => 0,
            "PM" => 12,
            _ => return None,
        };
    Some(Local { date, hour, minute })
}
