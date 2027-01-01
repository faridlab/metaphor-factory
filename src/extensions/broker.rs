//! A provider can reach one session over stdio. The server command, project,
//! call budget and audit connection stay in the supervising Factory process.
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{Value, json};

use super::{Server, digest, label};
use crate::provider::Invocation;
use crate::supervisor::{self, ExecutionError};

#[path = "protocol.rs"]
mod protocol;
use protocol::{Peer, Session};

const FRAME: usize = 64 * 1024;
const TICK: Duration = Duration::from_millis(5);

/// Relay the provider's standard streams to its private, single-use session.
/// This command cannot load registrations or start programs.
///
/// # Errors
/// Returns an error if the session has ended or either pipe fails.
pub fn bridge(path: &Path) -> io::Result<()> {
    let mut output = UnixStream::connect(path)?;
    let mut input = output.try_clone()?;
    let _reader = thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut input);
        let _ = input.shutdown(Shutdown::Write);
    });
    io::copy(&mut output, &mut io::stdout().lock())?;
    Ok(())
}

pub(crate) struct Audit<'a> {
    pub(crate) database: &'a Path,
    pub(crate) attempt: i64,
    pub(crate) agent: &'a str,
}

impl Audit<'_> {
    fn record(
        &self,
        server: &str,
        tool: &str,
        outcome: &str,
        input: usize,
        output: usize,
    ) -> rusqlite::Result<()> {
        let db = Connection::open_with_flags(
            self.database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        let tx = db.unchecked_transaction()?;
        let summary = json!({
            "agent": self.agent, "server": server, "tool": tool,
            "outcome": outcome, "in": input, "out": output
        })
        .to_string();
        crate::store::append_event(&tx, self.attempt, "mcp_call", Some(&summary))?;
        if tx.changes() != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.commit()
    }
}

pub(crate) fn read_calls(db: &Connection, attempt: i64) -> rusqlite::Result<Vec<Value>> {
    let mut query = db.prepare(
        "SELECT json_set(d.summary,'$.time',e.observed_at)
        FROM attempt_events e JOIN event_details d ON d.event_id=e.id
        WHERE e.attempt_id=?1 AND e.name='mcp_call' ORDER BY e.id",
    )?;
    query
        .query_map([attempt], |row| {
            serde_json::from_str(&row.get::<_, String>(0)?).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        })?
        .collect()
}

fn failure(reason: &str) -> ExecutionError {
    io::Error::other(format!("MCP broker: {reason}")).into()
}

pub(crate) fn run<T>(
    server: Option<&Server>,
    audit: &Audit<'_>,
    cancel: &AtomicBool,
    mut invocation: Invocation,
    execute: impl FnOnce(Invocation) -> Result<T, ExecutionError>,
) -> Result<T, ExecutionError> {
    let Some(server) = server else {
        return execute(invocation);
    };
    with_session(server, audit, cancel, |socket| {
        crate::codex::add_broker(&mut invocation.command, socket, &server.tools)?;
        execute(invocation)
    })
}

fn with_session<T>(
    server: &Server,
    audit: &Audit<'_>,
    cancel: &AtomicBool,
    execute: impl FnOnce(&Path) -> Result<T, ExecutionError>,
) -> Result<T, ExecutionError> {
    let directory = tempfile::tempdir_in("/tmp")?;
    let socket = directory.path().join("stdio");
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let (stream, child) = UnixStream::pair()?;
    let scratch = tempfile::tempdir()?;
    let mut command = Command::new(&server.command);
    command
        .args(&server.args)
        .current_dir(scratch.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::from(OwnedFd::from(child.try_clone()?)))
        .stdout(Stdio::from(OwnedFd::from(child)));
    let finished = AtomicBool::new(false);
    let control = crate::safety::current();
    let (ready, started) = std::sync::mpsc::sync_channel(0);
    thread::scope(|scope| {
        let done = &finished;
        let worker = scope.spawn(move || {
            let _scope = crate::safety::install(control);
            supervisor::service(command, cancel, move |_| {
                let mut session = Session::new(server, Peer::new(stream)?, audit, done, cancel);
                session
                    .start()
                    .map_err(|reason| failure(&format!("{}: {reason}", server.name)))?;
                ready.send(()).map_err(|_| failure("session ended"))?;
                let client = loop {
                    match listener.accept() {
                        Ok((client, _)) => break client,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => return Err(e.into()),
                    }
                    if done.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                        return Err(failure("provider did not connect"));
                    }
                    thread::sleep(TICK);
                };
                drop(listener);
                session.serve(Peer::new(client)?).map_err(failure)
            })
        });
        // Start the provider only after the complete catalogue has matched.
        let result = started.recv().ok().map(|()| execute(&socket));
        finished.store(true, Ordering::Relaxed);
        let session = worker.join().map_err(|_| failure("session interrupted"))?;
        match result {
            Some(Err(error)) if !matches!(session, Err(ExecutionError::Cleanup { .. })) => {
                Err(error)
            }
            result => {
                session?;
                result.ok_or_else(|| failure("initialization failed"))?
            }
        }
    })
}

#[cfg(test)]
#[path = "broker_tests.rs"]
mod tests;
