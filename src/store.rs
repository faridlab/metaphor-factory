use std::fs::DirBuilder;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

use crate::run::{Run, RunError, RunId, RunStatus, TaskRef};

const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Error)]
pub(crate) enum StoreError {
    #[error("database path must have a parent directory")]
    MissingParent,
    #[error("could not create the state directory: {0}")]
    CreateDirectory(#[source] std::io::Error),
    #[error("SQLite run store: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("unsupported database schema version {0}; expected {SCHEMA_VERSION}")]
    Version(u32),
    #[error("run record: {0}")]
    Run(#[from] RunError),
    #[error("run {0} was not found")]
    NotFound(i64),
}

pub(crate) struct Store(Connection);

impl Store {
    pub(crate) fn open_for_write(path: &Path) -> Result<Self, StoreError> {
        let parent = path.parent().ok_or(StoreError::MissingParent)?;
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(parent)
            .map_err(StoreError::CreateDirectory)?;

        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match schema_version(&migration)? {
            0 => {
                migration.execute_batch(
                    "CREATE TABLE runs (
                        id INTEGER PRIMARY KEY,
                        tracker TEXT NOT NULL,
                        issue INTEGER NOT NULL CHECK(issue > 0 AND issue <= 4294967295),
                        status TEXT NOT NULL
                    ) STRICT;",
                )?;
                migration.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            SCHEMA_VERSION => {}
            other => return Err(StoreError::Version(other)),
        }
        migration.commit()?;
        Ok(Self(connection))
    }

    pub(crate) fn open_for_read(path: &Path) -> Result<Self, StoreError> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let version = schema_version(&connection)?;
        if version != SCHEMA_VERSION {
            return Err(StoreError::Version(version));
        }
        Ok(Self(connection))
    }

    pub(crate) fn register(&self, task: TaskRef) -> Result<Run, StoreError> {
        let status = RunStatus::Registered;
        let id = self.0.query_row(
            "INSERT INTO runs (tracker, issue, status) VALUES (?1, ?2, ?3) RETURNING id",
            params![task.tracker(), task.issue().get(), status.as_str()],
            |row| row.get(0),
        )?;
        Ok(Run {
            id: RunId::new(id)?,
            task,
            status,
        })
    }

    pub(crate) fn run(&self, id: RunId) -> Result<Run, StoreError> {
        let (tracker, issue, status): (String, _, String) = self
            .0
            .query_row(
                "SELECT tracker, issue, status FROM runs WHERE id = ?1",
                [id.get()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(StoreError::NotFound(id.get()))?;
        Ok(Run {
            id,
            task: TaskRef::new(tracker, issue)?,
            status: status.parse()?,
        })
    }
}

fn schema_version(connection: &Connection) -> rusqlite::Result<u32> {
    connection.pragma_query_value(None, "user_version", |row| row.get(0))
}
