//! Persist ownership before publishing a private database name. Recovery uses
//! the original policy for server configuration and never executes stored argv.
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{GateRun, Policy, RunId, Store, WorkflowError, slots};
use crate::{clean, gates::GateError, store::StoreError, supervisor};

#[derive(Serialize, Deserialize)]
struct Reservation {
    name: String,
    owner: Owner,
}

#[derive(Serialize, Deserialize)]
enum Owner {
    Sqlite {
        folder: String,
        file: String,
    },
    Postgres {
        path: PathBuf,
        digest: String,
        marker: String,
        oid: Option<u32>,
    },
}

pub(super) struct Database {
    target: String,
}

#[derive(Default, Deserialize)]
pub(super) struct Snapshot {
    pub schema: Vec<String>,
    pub rows: BTreeMap<String, u64>,
}

fn random() -> Result<String, WorkflowError> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(format!("{:016x}", u64::from_be_bytes(bytes)))
}

pub(super) fn failure(reason: &str) -> WorkflowError {
    WorkflowError::GateHeld(format!("migrations: {reason}"))
}

pub(super) fn capture(
    command: Command,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, WorkflowError> {
    let output = supervisor::capture(command, timeout, cancel).map_err(GateError::from)?;
    if !output.status.success() {
        return Err(failure("command failed"));
    }
    Ok(output.stdout)
}

impl Reservation {
    fn save(&self, gate: &GateRun<'_>) -> Result<(), WorkflowError> {
        gate.store
            .connection
            .execute(
                "INSERT INTO migration_databases VALUES (?1,?2)",
                (gate.run.get(), serde_json::to_string(self)?),
            )
            .map_err(StoreError::from)?;
        Ok(())
    }

    fn remove(
        &self,
        store: &Store,
        run: RunId,
        policy: Option<&Policy>,
    ) -> Result<(), WorkflowError> {
        let prefix = format!("{}_", slots::mark(store, run)?);
        if !self.name.strip_prefix(&prefix).is_some_and(valid_token) {
            return Err(failure("reservation does not belong to this run"));
        }
        match &self.owner {
            Owner::Sqlite { folder, file } => {
                let dir = slots::state(store)?.join(&self.name);
                if matches_file(&dir, folder, true)? {
                    matches_file(&dir.join("database.sqlite3"), file, false)?;
                    fs::remove_dir_all(dir)?;
                }
            }
            Owner::Postgres {
                path,
                digest,
                marker,
                oid,
            } => {
                let restored;
                let policy = if let Some(policy) = policy {
                    policy
                } else {
                    restored = slots::recovery_policy(path, store, run)?;
                    &restored
                };
                if policy.digest != *digest || !valid_token(marker) {
                    return Err(failure("restore the original migration policy"));
                }
                let server = policy
                    .document
                    .migrations
                    .as_ref()
                    .and_then(|m| m.postgres.as_ref())
                    .ok_or(WorkflowError::MigrationPolicy)?;
                server.remove(&self.name, marker, *oid)?;
            }
        }
        Ok(())
    }
}

fn valid_token(value: &str) -> bool {
    value.len() == 16 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn matches_file(path: &Path, expected: &str, directory: bool) -> Result<bool, WorkflowError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            let kind_matches = if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            };
            if !kind_matches || clean::identity(&meta) != expected {
                return Err(failure("database identity changed, refusing removal"));
            }
            Ok(true)
        }
    }
}

pub(in crate::workflow) fn cleanup(
    store: &Store,
    run: RunId,
    policy: Option<&Policy>,
) -> Result<bool, StoreError> {
    let Some(json) = store
        .connection
        .query_row(
            "SELECT record FROM migration_databases WHERE run_id=?1",
            [run.get()],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(false);
    };
    let reservation: Reservation = serde_json::from_str(&json)
        .map_err(|_| StoreError::Resources(run.get(), "invalid database reservation".into()))?;
    reservation
        .remove(store, run, policy)
        .map_err(|e| StoreError::Resources(run.get(), e.to_string()))?;
    store.connection.execute(
        "DELETE FROM migration_databases WHERE run_id=?1",
        [run.get()],
    )?;
    Ok(true)
}

impl Database {
    pub(super) fn create(gate: &GateRun<'_>) -> Result<Self, WorkflowError> {
        let path = gate
            .policy
            .origin
            .as_ref()
            .ok_or(WorkflowError::MigrationPolicy)?;
        let name = format!("{}_{}", slots::mark(gate.store, gate.run)?, random()?);
        if let Some(server) = &gate.settings()?.postgres {
            let marker = random()?;
            if server.identity(&name)?.is_some() {
                return Err(failure("database already exists"));
            }
            let mut reservation = Reservation {
                name: name.clone(),
                owner: Owner::Postgres {
                    path: path.clone(),
                    digest: gate.policy.digest.clone(),
                    marker: marker.clone(),
                    oid: None,
                },
            };
            reservation.save(gate)?;
            let created = server.create(&name, &marker)?;
            if let Owner::Postgres { oid, .. } = &mut reservation.owner {
                *oid = Some(created);
            }
            gate.store
                .connection
                .execute(
                    "UPDATE migration_databases SET record=?2 WHERE run_id=?1",
                    (gate.run.get(), serde_json::to_string(&reservation)?),
                )
                .map_err(StoreError::from)?;
            Ok(Self { target: name })
        } else {
            // Reserve the inode before linking it at its final path. The
            // private directory also contains any SQLite WAL and journal files.
            let root = slots::state(gate.store)?;
            let dir = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .prefix(&name)
                .rand_bytes(0)
                .tempdir_in(root)?;
            let file = tempfile::NamedTempFile::new_in(dir.path())?;
            let target = dir.path().join("database.sqlite3");
            let reservation = Reservation {
                name,
                owner: Owner::Sqlite {
                    folder: clean::identity(&fs::symlink_metadata(dir.path())?),
                    file: clean::identity(&file.as_file().metadata()?),
                },
            };
            reservation.save(gate)?;
            let _path = dir.keep();
            file.persist_noclobber(&target)
                .map_err(|error| error.error)?;
            Ok(Self {
                target: target
                    .into_os_string()
                    .into_string()
                    .map_err(|_| WorkflowError::MigrationPolicy)?,
            })
        }
    }

    pub(super) fn name(&self) -> &str {
        &self.target
    }

    pub(super) fn snapshot(&self, gate: &GateRun<'_>) -> Result<Snapshot, WorkflowError> {
        if let Some(server) = &gate.settings()?.postgres {
            return server.snapshot(&self.target, gate.timeout(), gate.cancel);
        }
        let mut db = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        sqlite_snapshot(&mut db).map_err(|_| failure("could not read SQLite schema or row counts"))
    }

    fn open(&self, mode: OpenFlags) -> Result<Connection, WorkflowError> {
        Connection::open_with_flags(&self.target, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)
            .map_err(|_| failure("cannot open private SQLite database"))
    }

    pub(super) fn seed(&self, gate: &GateRun<'_>, base: &Snapshot) -> Result<(), WorkflowError> {
        if let Some(server) = &gate.settings()?.postgres {
            return server.seed(&self.target, gate.timeout(), gate.cancel);
        }
        let mut db = self.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let mut seed = || -> rusqlite::Result<()> {
            let tx = db.transaction()?;
            for (table, rows) in &base.rows {
                if *rows == 0 {
                    let mut insert =
                        tx.prepare(&format!("INSERT INTO {} DEFAULT VALUES", quote(table)))?;
                    for _ in 0..1024 {
                        insert.execute([])?;
                    }
                }
            }
            tx.commit()
        };
        seed()
            .map_err(|_| failure("default values cannot populate this schema. Configure load_data"))
    }
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn sqlite_snapshot(db: &mut Connection) -> rusqlite::Result<Snapshot> {
    let tx = db.transaction()?;
    let schema = tx
        .prepare(
            "SELECT json_array(type,name,tbl_name,sql) FROM sqlite_schema
        WHERE name NOT GLOB 'sqlite_*' ORDER BY type,name",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut rows = BTreeMap::new();
    let mut tables = tx.prepare(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*'",
    )?;
    for table in tables.query_map([], |row| row.get::<_, String>(0))? {
        let name = table?;
        let count: i64 = tx.query_row(
            &format!("SELECT count(*) FROM {}", quote(&name)),
            [],
            |row| row.get(0),
        )?;
        rows.insert(name, count.unsigned_abs());
    }
    Ok(Snapshot { schema, rows })
}
