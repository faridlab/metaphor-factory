use metaphor_factory::commands::{console_text, quote};
use rusqlite::Connection;
use std::path::Path;

pub(crate) fn command(path: &Path, args: &str) -> String {
    let quoted = std::path::absolute(path)
        .ok()
        .and_then(|absolute| {
            let file = absolute.file_name()?;
            let resolved = absolute
                .parent()?
                .canonicalize()
                .ok()
                .map(|dir| dir.join(file));
            shown_path(resolved.as_deref().unwrap_or(&absolute)).map(quote)
        })
        .unwrap_or_else(|| "\"$FACTORY_CONFIG\"".into());
    format!("metaphor-factory --config {quoted} {args}")
}

/// An absolute local path, unless some part of it must not be shown.
pub(super) fn shown_path(path: &Path) -> Option<&str> {
    let value = path.to_str()?;
    (super::super::printable(value) == value
        && console_text(value.trim_start_matches('/')).is_some()
        && value.split('/').all(|part| console_text(part).is_some()))
    .then_some(value)
}

pub(in crate::console) fn name(value: &str) -> String {
    let clean: String = value
        .chars()
        .filter(|&c| !c.is_control() && !super::super::unsafe_char(c))
        .collect();
    if console_text(value).is_some() {
        clean
    } else {
        "[withheld]".into()
    }
}

pub(in crate::console) fn project((workspace, project): &(String, String)) -> String {
    name(if project == "." { workspace } else { project })
}

pub(crate) struct Clock {
    db: Connection,
    now: i64,
}

impl Clock {
    pub fn new() -> rusqlite::Result<Self> {
        let db = Connection::open_in_memory()?;
        let now = db.query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        Ok(Self { db, now })
    }

    pub fn read_at(&self) -> anyhow::Result<String> {
        self.unix(self.now)
            .ok_or_else(|| anyhow::anyhow!("clock unavailable"))
    }

    pub fn unix(&self, seconds: i64) -> Option<String> {
        self.db
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%SZ',?1,'unixepoch')",
                [seconds],
                |r| r.get(0),
            )
            .ok()
            .flatten()
    }

    pub fn seconds(&self, value: &str) -> Option<i64> {
        if !value.starts_with('+')
            && let Ok(seconds) = value.parse::<i64>()
        {
            self.unix(seconds)?;
            return Some(seconds);
        }
        if value.len() != 19 {
            return None;
        }
        self.db
            .query_row(
                "SELECT unixepoch(?1) WHERE datetime(unixepoch(?1),'unixepoch')=?1",
                [value],
                |r| r.get(0),
            )
            .ok()
    }

    pub fn time(&self, value: &str) -> Option<String> {
        self.unix(self.seconds(value)?)
    }

    pub fn elapsed(&self, start: &str, end: Option<&str>) -> Option<i64> {
        let until = match end {
            Some(end) => self.seconds(end)?,
            None => self.now,
        };
        until.checked_sub(self.seconds(start)?).filter(|&s| s >= 0)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_are_quoted_or_use_the_environment() {
        let path = Path::new("/example/it's here.json");
        assert_eq!(
            command(path, "console show 1"),
            r"metaphor-factory --config '/example/it'\''s here.json' console show 1"
        );
        assert!(
            command(Path::new("/example/\u{202e}.json"), "console show 1")
                .contains("\"$FACTORY_CONFIG\"")
        );
    }

    #[test]
    fn only_real_dates_and_unix_times_are_shown() -> anyhow::Result<()> {
        let clock = Clock::new()?;
        assert_eq!(clock.time("0").as_deref(), Some("1970-01-01T00:00:00Z"));
        assert_eq!(
            clock.time("2024-02-29 00:00:00").as_deref(),
            Some("2024-02-29T00:00:00Z")
        );
        for invalid in [
            "2025-02-29 00:00:00",
            "now",
            "2024-01-01",
            "1e6",
            "2024-01-01T01:00:00Z",
        ] {
            assert_eq!(clock.time(invalid), None);
        }
        Ok(())
    }
}
