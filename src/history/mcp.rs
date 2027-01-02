//! Count repeated calls without weakening the evidence for a file creation.
use super::{Entry, Refused, append, effect, immediate, latest, reader};
use crate::store::{SCHEMA_VERSION, Store, StoreError, schema_version};
use anyhow::{Result, ensure};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    time::Duration,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum McpAction {
    Runs,
    Run,
    Decisions,
    Gates,
    Budget,
    Draft,
    Unknown,
    #[default]
    Close,
}

impl McpAction {
    fn name(self) -> &'static str {
        match self {
            Self::Runs => "mcp-list-runs",
            Self::Run => "mcp-show-run",
            Self::Decisions => "mcp-list-decisions",
            Self::Gates => "mcp-show-gates",
            Self::Budget => "mcp-show-budget",
            Self::Draft => "mcp-queue-draft",
            Self::Unknown => "mcp-unknown-tool",
            Self::Close => unreachable!(),
        }
    }
}

#[derive(Default)]
pub struct McpCall<'a> {
    pub action: McpAction,
    pub client: Option<&'a Value>,
    pub throttled: bool,
    pub project: Option<String>,
    pub run: Option<crate::run::RunId>,
}

impl McpCall<'_> {
    fn entry(&self) -> Entry {
        let field = |key: &str| {
            let raw = self.client?.get(key)?.as_str()?;
            let text = crate::commands::console_text(raw).unwrap_or_else(|| "[withheld]".into());
            Some(text.chars().take(64).collect::<String>())
        };
        let mut entry = Entry::factory(self.action.name(), "factory");
        entry.reason = "agent-request";
        if let Some(id) = self.run {
            entry.target = format!("run:{}", id.get());
        }
        entry.project.clone_from(&self.project);
        entry.details(json!({"client":{"name":field("name"),"version":field("version")}}))
    }
}

#[derive(Default)]
pub struct McpCounts {
    pending: BTreeMap<&'static str, i64>,
    verified: bool,
}

// Only the directory lock holder can determine whether a call needs a file.
// A committed start accounts for that call even if publication fails.
#[derive(Default)]
pub struct McpDraft<'a> {
    creation: Option<(&'a Connection, Entry)>,
    started: bool,
}

impl McpDraft<'_> {
    /// Record the start before creating a temporary file and the outcome after publication.
    ///
    /// # Errors
    /// Returns a history error or the error from creating the draft.
    pub fn create<T>(&mut self, publish: impl FnOnce() -> Result<T>) -> Result<T> {
        let (db, event) = self
            .creation
            .take()
            .ok_or_else(|| anyhow::anyhow!("no draft requested"))?;
        effect(db, &event, || {
            self.started = true;
            catch_unwind(AssertUnwindSafe(publish))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("draft creation failed")))
        })
    }
}

fn count(db: &Connection, action: &str, amount: i64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO history_refusals VALUES(?,?,unixepoch())
         ON CONFLICT(action) DO UPDATE SET count=count+excluded.count",
        (action, amount),
    )?;
    Ok(())
}

impl McpCounts {
    fn defer(&mut self, action: McpAction) {
        *self.pending.entry(action.name()).or_default() += 1;
    }

    fn save(&mut self, db: &Connection, event: Option<&Entry>) -> rusqlite::Result<()> {
        let tx = immediate(db)?;
        for (&action, &amount) in &self.pending {
            count(&tx, action, amount)?;
        }
        if let Some(event) = event {
            // history_errors covers only failures. Count successful calls too,
            // excluding summary rows, which have no private details.
            let full: bool = tx.query_row(
                "SELECT count(*)>=10 FROM history_entries WHERE action=? AND at>unixepoch()-86400
                 AND reason='agent-request' AND details IS NOT NULL",
                [event.action],
                |row| row.get(0),
            )?;
            if full {
                count(&tx, event.action, 1)?;
            } else {
                append(&tx, event)?;
            }
        }
        tx.commit()?;
        self.pending.clear();
        Ok(())
    }
}

fn locked(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn open(path: &Path, draft: bool, counts: &mut McpCounts) -> Result<Option<Connection>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if let Err(error) = path.symlink_metadata() {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(error.into());
        }
        if !draft {
            return Ok(None);
        }
        // Only initialize a file we created exclusively. A competing server
        // may have installed an older database since the existence check.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.parent().ok_or(StoreError::MissingParent)?)?;
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        let db = Connection::open_with_flags(path, flags)?;
        drop(Store::migrate(db, path, false)?);
    }
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_millis(200))?;
    let snapshot = db.unchecked_transaction()?;
    let version = schema_version(&snapshot)?;
    if version < SCHEMA_VERSION {
        return Err(Refused::Evidence(
            "Run any writing Factory command once to upgrade the records",
        )
        .into());
    }
    ensure!(version == SCHEMA_VERSION, StoreError::Version(version));
    if counts.verified {
        latest(&snapshot)?;
    } else {
        reader::intact(&snapshot)?;
    }
    snapshot.commit()?;
    counts.verified = true;
    if draft {
        // Check for a writer and drain pending counts before contacting the
        // tracker. Release the transaction before any external work.
        counts.save(&db, None)?;
    }
    Ok(Some(db))
}

/// Verify the chain before reading. A draft must have a committed start
/// before it can create a file. Use a default call to drain counts on exit.
///
/// # Errors
/// Returns a history error or the error from the requested work.
pub fn record_mcp<T>(
    path: &Path,
    counts: &mut McpCounts,
    call: &mut McpCall<'_>,
    work: impl FnOnce(&mut McpCall<'_>, &mut McpDraft<'_>) -> Result<T>,
) -> Result<T> {
    let closing = call.action == McpAction::Close;
    let mut draft = McpDraft::default();
    if closing && counts.pending.is_empty() {
        return work(call, &mut draft);
    }
    let creating = call.action == McpAction::Draft && !call.throttled;
    let db = match open(path, creating, counts) {
        Ok(Some(db)) => db,
        Ok(None) => {
            ensure!(!closing, "cannot save pending calls without history");
            let result = work(call, &mut draft);
            ensure!(!path.try_exists()?, "database appeared during read");
            return result;
        }
        Err(error) => {
            if !closing && error.downcast_ref::<rusqlite::Error>().is_some_and(locked) {
                counts.defer(call.action);
            }
            return Err(error);
        }
    };
    if closing {
        counts.save(&db, None)?;
        return work(call, &mut draft);
    }
    if creating {
        draft.creation = Some((&db, call.entry()));
    }
    let result = work(call, &mut draft);
    if draft.started {
        return result;
    }
    if creating
        && result
            .as_ref()
            .is_err_and(|e| e.downcast_ref::<rusqlite::Error>().is_some_and(locked))
    {
        counts.defer(call.action);
        return result;
    }
    let decision = match &result {
        Ok(_) => "recorded",
        Err(error) if error.is::<Refused>() => "refused",
        Err(_) => "failed",
    };
    let entry = call.entry().decision(decision);
    if let Err(error) = counts.save(&db, Some(&entry)) {
        if !locked(&error) {
            return Err(error.into());
        }
        counts.defer(call.action);
        if creating {
            return Err(error.into());
        }
    }
    result
}
