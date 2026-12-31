use std::fs::DirBuilder;
use std::path::Path;
use std::time::Duration;
#[cfg(unix)]
use std::{
    fs::{File, OpenOptions},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use thiserror::Error;

use crate::run::{Run, RunError, RunId, RunStatus, TaskRef};
#[cfg(unix)]
use crate::{
    provider::{Adapter, Completion, Request},
    supervisor::{self, ExecutionError},
};

const SCHEMA_VERSION: u32 = 7;
const QUEUE_SCHEMA: &str = "CREATE TABLE queue_entries (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    issue_id TEXT NOT NULL,
    request TEXT NOT NULL,
    hold_reason TEXT,
    dispatched INTEGER NOT NULL DEFAULT 0 CHECK(dispatched IN (0, 1))
) STRICT;";

const REVIEW_FINDINGS_SCHEMA: &str = "ALTER TABLE reviews ADD COLUMN blocking_findings INTEGER
                    CHECK(blocking_findings >= 0 AND blocking_findings <= findings);
                 CREATE TABLE review_findings (
                    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
                    id TEXT NOT NULL,
                    severity TEXT NOT NULL CHECK(severity IN ('critical', 'major', 'minor', 'nit')),
                    category TEXT NOT NULL,
                    file TEXT,
                    line INTEGER,
                    anchored INTEGER NOT NULL CHECK(anchored IN (0, 1)),
                    summary TEXT NOT NULL,
                    failure_scenario TEXT NOT NULL,
                    suggested_fix TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'open'
                        CHECK(status IN ('open', 'fixed', 'accepted', 'rejected')),
                    PRIMARY KEY (attempt_id, id)
                 ) STRICT;";

#[derive(Debug, Error)]
pub enum StoreError {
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
    #[cfg(unix)]
    #[error("could not open the execution lock: {0}")]
    OpenLock(#[source] std::io::Error),
    #[cfg(unix)]
    #[error("could not acquire the execution lock: {0}")]
    Lock(#[source] std::fs::TryLockError),
    #[cfg(unix)]
    #[error("an interrupted attempt needs operator recovery before another attempt can start")]
    RecoveryRequired,
    #[error("run {0} has been superseded")]
    Superseded(i64),
    #[error("replacement requires the same task and a completed review with open findings")]
    InvalidReplacement,
    #[error("the run is not bound to this DIT issue identity")]
    IssueBinding,
    #[error("run {0} already has a different queue entry; register a new run")]
    QueueMismatch(i64),
    #[error("run {0} already started and cannot be enqueued")]
    QueueStarted(i64),
    #[error("run {0} is managed by the queue; use queue work")]
    QueueManaged(i64),
    #[error("run {0} is not available for dispatch")]
    QueueUnavailable(i64),
    #[error("run {0} is paused by the operator")]
    QueuePaused(i64),
    #[error("run {0} is not an undispatched queue entry")]
    QueuePauseUnavailable(i64),
    #[cfg(unix)]
    #[error("provider execution: {0}")]
    Execution(#[from] ExecutionError),
}

pub struct Store {
    pub(crate) connection: Connection,
    #[cfg(unix)]
    path: PathBuf,
}

#[cfg(unix)]
pub struct LocalLease(File);

#[cfg(unix)]
impl LocalLease {
    pub(crate) fn open(path: &Path) -> Result<Self, StoreError> {
        let file = Self::file(path)?;
        file.try_lock().map_err(StoreError::Lock)?;
        Ok(Self(file))
    }

    pub(crate) fn wait(path: &Path) -> Result<Self, StoreError> {
        let file = Self::file(path)?;
        file.lock().map_err(StoreError::OpenLock)?;
        Ok(Self(file))
    }

    fn file(path: &Path) -> Result<File, StoreError> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(StoreError::OpenLock)
    }
}

#[cfg(unix)]
impl Drop for LocalLease {
    fn drop(&mut self) {
        // A concurrent fork can keep a copy of the descriptor until exec.
        // Unlock now; closing the file remains the fallback if unlocking fails.
        let _ = self.0.unlock();
    }
}

#[derive(Serialize)]
pub struct Attempt {
    pub id: i64,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub events: Vec<String>,
}

#[cfg(unix)]
pub struct RecordedAttempt {
    pub(crate) id: i64,
    completion: Completion,
}

#[cfg(unix)]
impl RecordedAttempt {
    #[must_use]
    pub fn output(&self) -> &str {
        &self.completion.output
    }
}

impl Store {
    /// Open the database and apply pending schema migrations.
    ///
    /// # Errors
    /// Returns an error for an inaccessible state directory or unsupported schema.
    pub fn open_for_write(path: &Path) -> Result<Self, StoreError> {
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
        connection.pragma_update(None, "foreign_keys", true)?;
        let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = schema_version(&migration)?;
        match version {
            0 => {
                migration.execute_batch(
                    "CREATE TABLE runs (
                        id INTEGER PRIMARY KEY,
                        tracker TEXT NOT NULL,
                        issue INTEGER NOT NULL CHECK(issue > 0 AND issue <= 4294967295),
                        status TEXT NOT NULL
                    ) STRICT;",
                )?;
            }
            1..=SCHEMA_VERSION => {}
            other => return Err(StoreError::Version(other)),
        }
        if version < 2 {
            migration.execute_batch(
                "CREATE TABLE attempts (
                    id INTEGER PRIMARY KEY,
                    run_id INTEGER NOT NULL REFERENCES runs(id),
                    status TEXT NOT NULL,
                    started_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                    finished_at TEXT
                ) STRICT;
                CREATE INDEX attempts_by_run ON attempts (run_id);
                CREATE TABLE attempt_events (
                    id INTEGER PRIMARY KEY,
                    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
                    name TEXT NOT NULL,
                    observed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                ) STRICT;
                CREATE INDEX events_by_attempt ON attempt_events (attempt_id);",
            )?;
        }
        if version < 3 {
            migration.execute_batch(
                "ALTER TABLE attempts ADD COLUMN role TEXT;
                CREATE TABLE reviews (
                    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
                    attempt_id INTEGER NOT NULL UNIQUE REFERENCES attempts(id),
                    revision TEXT NOT NULL,
                    environment TEXT NOT NULL,
                    policy TEXT NOT NULL,
                    worktree TEXT NOT NULL,
                    findings INTEGER NOT NULL CHECK(findings >= 0)
                ) STRICT;
                CREATE TABLE approvals (
                    run_id INTEGER NOT NULL REFERENCES runs(id),
                    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
                    revision TEXT NOT NULL,
                    policy TEXT NOT NULL,
                    operator TEXT NOT NULL,
                    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                    PRIMARY KEY (run_id, attempt_id)
                ) STRICT;",
            )?;
        }
        if version < 4 {
            migration.execute_batch(
                "CREATE TABLE run_coordination (
                    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
                    issue_id TEXT,
                    predecessor INTEGER UNIQUE REFERENCES runs(id),
                    publication_key TEXT UNIQUE,
                    published_at TEXT
                ) STRICT;",
            )?;
        }
        if version < 5 {
            migration.execute_batch(
                "ALTER TABLE run_coordination ADD COLUMN completion_required INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE run_coordination ADD COLUMN completion_revision TEXT;",
            )?;
        }
        if version < 6 {
            migration.execute_batch(QUEUE_SCHEMA)?;
        }
        if version < 7 {
            migration.execute_batch(REVIEW_FINDINGS_SCHEMA)?;
        }
        migration.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        migration.commit()?;
        Ok(Self::new(connection, path))
    }

    /// Open existing run history without migrating or creating the database.
    ///
    /// # Errors
    /// Returns an error if the database cannot be read or its version is unsupported.
    pub fn open_for_read(path: &Path) -> Result<Self, StoreError> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let version = schema_version(&connection)?;
        if !(1..=SCHEMA_VERSION).contains(&version) {
            return Err(StoreError::Version(version));
        }
        Ok(Self::new(connection, path))
    }

    fn new(connection: Connection, path: &Path) -> Self {
        #[cfg(not(unix))]
        let _ = path;
        Self {
            connection,
            #[cfg(unix)]
            path: path.to_path_buf(),
        }
    }

    /// Register a run linked to a DIT task.
    ///
    /// # Errors
    /// Returns a database error if the run cannot be created.
    pub fn register(&self, task: TaskRef) -> Result<Run, StoreError> {
        let status = RunStatus::Registered;
        let id = self.connection.query_row(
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

    /// Load a run and its DIT reference.
    ///
    /// # Errors
    /// Returns an error if the run does not exist or its record cannot be read.
    pub fn run(&self, id: RunId) -> Result<Run, StoreError> {
        let (tracker, issue, status): (String, _, String) = self
            .connection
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

    /// Load attempt outcomes and normalized event names for an existing run.
    ///
    /// # Errors
    /// Returns an error if the run or its attempt history cannot be read.
    pub fn attempts(&self, id: RunId) -> Result<Vec<Attempt>, StoreError> {
        self.run(id)?;
        if schema_version(&self.connection)? == 1 {
            return Ok(Vec::new());
        }
        let mut attempts = self.connection.prepare("SELECT id, status, started_at, finished_at FROM attempts WHERE run_id = ?1 ORDER BY id")?;
        let mut events = self
            .connection
            .prepare("SELECT name FROM attempt_events WHERE attempt_id = ?1 ORDER BY id")?;
        let mut rows = attempts.query([id.get()])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let attempt_id: i64 = row.get(0)?;
            let names = events
                .query_map([attempt_id], |event| event.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            result.push(Attempt {
                id: attempt_id,
                status: row.get(1)?,
                started_at: row.get(2)?,
                finished_at: row.get(3)?,
                events: names,
            });
        }
        Ok(result)
    }

    #[cfg(unix)]
    pub(crate) fn set_status(&self, id: RunId, status: RunStatus) -> Result<(), StoreError> {
        let updated = self.connection.execute(
            "UPDATE runs SET status = ?1 WHERE id = ?2",
            params![status.as_str(), id.get()],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound(id.get()));
        }
        Ok(())
    }

    /// Execute one provider attempt and persist its sanitized event history.
    ///
    /// # Errors
    /// Returns an error for unavailable execution ownership, provider failure, or persistence failure.
    #[cfg(unix)]
    pub fn execute(
        &self,
        id: RunId,
        adapter: &mut impl Adapter,
        request: &Request<'_>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<RecordedAttempt, StoreError> {
        self.run(id)?;
        let _lock = self.lock_and_reconcile(id)?;
        let interrupted: bool = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM attempts WHERE run_id = ?1 AND status = 'interrupted')",
            [id.get()],
            |row| row.get(0),
        )?;
        if interrupted {
            return Err(StoreError::RecoveryRequired);
        }
        let attempt: i64 = self.connection.query_row(
            "INSERT INTO attempts (run_id, status, role) VALUES (?1, 'running', ?2) RETURNING id",
            params![id.get(), request.role.as_str()],
            |row| row.get(0),
        )?;
        let outcome = adapter
            .prepare(request)
            .map_err(ExecutionError::from)
            .and_then(|invocation| {
                supervisor::execute(adapter, invocation, timeout, cancel, |event| {
                    self.connection
                        .execute(
                            "INSERT INTO attempt_events (attempt_id, name) VALUES (?1, ?2)",
                            params![attempt, event],
                        )
                        .map_err(|error| ExecutionError::Record(Box::new(error)))?;
                    Ok(())
                })
            });
        let status = match &outcome {
            Ok(_) => "completed",
            Err(ExecutionError::TimedOut) => "timed_out",
            Err(ExecutionError::Cancelled) => "cancelled",
            Err(ExecutionError::Cleanup { .. }) => "interrupted",
            Err(_) => "failed",
        };
        self.connection.execute(
            "UPDATE attempts SET status = ?1, finished_at = CURRENT_TIMESTAMP WHERE id = ?2",
            params![status, attempt],
        )?;
        Ok(RecordedAttempt {
            id: attempt,
            completion: outcome?,
        })
    }

    /// Clear a run's restart hold after the operator has confirmed its processes stopped.
    ///
    /// # Errors
    /// Returns an error if the run cannot be read, locked, or updated.
    #[cfg(unix)]
    pub fn confirm_stopped(&self, id: RunId) -> Result<usize, StoreError> {
        self.run(id)?;
        let _workflow = self.lock_workflow(id)?;
        let _lock = self.lock_and_reconcile(id)?;
        let attempts = self.connection.execute(
            "UPDATE attempts SET status = 'recovered' WHERE run_id = ?1 AND status = 'interrupted'",
            [id.get()],
        )?;
        let phase = self.connection.execute(
            "UPDATE runs SET status = 'recovered' WHERE id = ?1
             AND (status IN ('implementing', 'checking', 'reviewing') OR
                  (status = 'registered' AND EXISTS (
                     SELECT 1 FROM queue_entries WHERE run_id = ?1 AND dispatched = 1
                  )))",
            [id.get()],
        )?;
        Ok(attempts.max(phase))
    }

    /// Hold the run's local lease across the full workflow or publication.
    ///
    /// # Errors
    /// Returns an error if another operation owns the lease or the lock cannot be opened.
    #[cfg(unix)]
    pub fn lock_workflow(&self, id: RunId) -> Result<LocalLease, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        LocalLease::open(&db.with_extension(format!("run-{}.lock", id.get())))
    }

    /// Hold the local worker lease for one queue pass.
    ///
    /// # Errors
    /// Returns an error if another worker owns the queue or the lease cannot be opened.
    #[cfg(unix)]
    pub fn lock_queue(&self) -> Result<LocalLease, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        LocalLease::open(&db.with_extension("queue.lock"))
    }

    /// Check whether a local queue worker currently owns the state directory.
    ///
    /// # Errors
    /// Returns an error if the existing worker lease cannot be inspected.
    #[cfg(unix)]
    pub fn queue_worker_active(&self) -> Result<bool, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        let lock = match File::open(db.with_extension("queue.lock")) {
            Ok(lock) => lock,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(StoreError::OpenLock(error)),
        };
        match lock.try_lock_shared() {
            Ok(()) => {
                lock.unlock().map_err(StoreError::OpenLock)?;
                Ok(false)
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(error) => Err(StoreError::Lock(error)),
        }
    }

    /// Serialize local DIT identity reads during catalog import and manual enqueue.
    ///
    /// # Errors
    /// Returns an error if the intake lease cannot be opened or acquired.
    #[cfg(unix)]
    pub fn lock_intake(&self) -> Result<LocalLease, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        LocalLease::wait(&db.with_extension("intake.lock"))
    }

    #[cfg(unix)]
    fn lock_and_reconcile(&self, id: RunId) -> Result<LocalLease, StoreError> {
        let path = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        let lock = LocalLease::open(&path.with_extension(format!("attempt-{}.lock", id.get())))?;
        self.connection.execute(
            "UPDATE attempts SET status = 'interrupted', finished_at = CURRENT_TIMESTAMP
             WHERE run_id = ?1 AND status = 'running'",
            [id.get()],
        )?;
        Ok(lock)
    }

    pub(crate) fn lock_orcargo(&self) -> Result<LocalLease, StoreError> {
        let path = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        LocalLease::open(&path.with_extension("orcargo.lock"))
    }
}

pub(crate) fn schema_version(connection: &Connection) -> rusqlite::Result<u32> {
    connection.pragma_query_value(None, "user_version", |row| row.get(0))
}
