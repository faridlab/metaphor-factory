use std::collections::BTreeMap;

use rusqlite::{Connection, Result};
use serde::Deserialize;

use super::{Entry, append, digest, immediate};

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    details_days: Option<u32>,
    #[serde(default)]
    projects: BTreeMap<String, u32>,
}

pub(crate) fn retain(db: &Connection, settings: &Retention, apply: bool) -> Result<usize> {
    if crate::store::schema_version(db)? < crate::store::HISTORY_VERSION {
        return Ok(0);
    }
    let tx = apply.then(|| immediate(db)).transpose()?;
    let mut query = db.prepare(
        "SELECT seq,project,unixepoch()-at,document,details FROM history_details
        JOIN history_entries USING(seq) WHERE document IS NOT NULL ORDER BY seq",
    )?;
    let mut rows = query.query([])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        let key: Option<String> = row.get(1)?;
        let age: i64 = row.get(2)?;
        let days = key
            .as_ref()
            .and_then(|p| settings.projects.get(p))
            .copied()
            .or(settings.details_days);
        if days.is_some_and(|days| age >= i64::from(days) * 86400) {
            let text: String = row.get(3)?;
            let fields: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            let expected: Option<String> = row.get(4)?;
            if expected.is_none_or(|hash| hash != digest(&text))
                || fields["project"] != serde_json::json!(key)
            {
                return Err(super::history_error(
                    "a history document does not match its entry. Run audit verify before cleaning",
                ));
            }
            ids.push(row.get::<_, i64>(0)?);
        }
    }
    drop(rows);
    drop(query);
    if let Some(tx) = tx
        && !ids.is_empty()
    {
        let mut entry = Entry::factory("details-removed", "factory");
        entry.reason = "retention";
        entry.removal = Some(digest(&serde_json::json!(ids).to_string()));
        append(&tx, &entry)?;
        let removal = tx.last_insert_rowid();
        {
            let mut update =
                tx.prepare("UPDATE history_details SET document=NULL,removed_by=? WHERE seq=?")?;
            for seq in &ids {
                if update.execute((removal, seq))? != 1 {
                    return Err(super::history_error(
                        "a history document is missing. Run audit verify before cleaning",
                    ));
                }
            }
        }
        tx.commit()?;
    }
    Ok(ids.len())
}

#[cfg(unix)]
#[derive(Default)]
pub(crate) struct Cleanup {
    writer: Option<crate::store::Store>,
    failure: Option<anyhow::Error>,
    removed: usize,
    incomplete: bool,
}

#[cfg(unix)]
impl Cleanup {
    fn open(path: &std::path::Path) -> anyhow::Result<crate::store::Store> {
        use rusqlite::OpenFlags;
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        Ok(crate::store::Store::migrate(connection, path, true)?)
    }

    pub(crate) fn remove<T>(
        &mut self,
        path: &std::path::Path,
        work: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        if self.failure.is_some() {
            anyhow::bail!("history unavailable");
        }
        if self.writer.is_none() {
            let start = || -> anyhow::Result<_> {
                let store = Self::open(path)?;
                super::begin(&store.connection, &Entry::factory("clean", "factory"))?;
                Ok(store)
            };
            match start() {
                Ok(store) => self.writer = Some(store),
                Err(error) => {
                    self.failure = Some(error);
                    anyhow::bail!("history unavailable");
                }
            }
        }
        let result = work();
        if result.is_ok() {
            self.removed += 1;
        } else {
            self.incomplete = true;
        }
        result
    }

    pub(crate) fn complete(
        self,
        reader: &crate::store::Store,
        settings: Option<&Retention>,
        apply: bool,
    ) -> anyhow::Result<Option<usize>> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if let Some(store) = &self.writer {
            super::finish(
                &store.connection,
                &Entry::factory("clean", "factory"),
                !self.incomplete,
                Some(serde_json::json!({"paths":self.removed})),
            )?;
        }
        let Some(settings) = settings else {
            return Ok(None);
        };
        let count = retain(&reader.connection, settings, false)?;
        if !apply || count == 0 {
            return Ok(Some(count));
        }
        let store = match self.writer {
            Some(store) => store,
            None => Self::open(&reader.path)?,
        };
        Ok(Some(retain(&store.connection, settings, true)?))
    }
}
