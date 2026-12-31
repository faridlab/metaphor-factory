//! Supervise a provider process group and emit only normalized event names.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use thiserror::Error;

use crate::provider::{Adapter, Completion, Event, Invocation, ProviderError, Stream};

const LINE_LIMIT: usize = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Debug, Error)]
pub enum ExecutionError {
    #[error("provider I/O: {0}")]
    Io(#[from] io::Error),
    #[error("provider protocol: {0}")]
    Protocol(#[from] ProviderError),
    #[error("provider event is not UTF-8: {0}")]
    Encoding(#[from] std::str::Utf8Error),
    #[error("process output exceeds the configured limit")]
    OutputLimit,
    #[error("provider ended with an unterminated event")]
    PartialEvent,
    #[error("provider did not receive all request input")]
    IncompleteInput,
    #[error("execution was cancelled")]
    Cancelled,
    #[error("execution exceeded its timeout")]
    TimedOut,
    #[error("could not stop provider process group after {outcome}: {source}")]
    Cleanup {
        outcome: Box<Self>,
        #[source]
        source: Errno,
    },
    #[error("could not record the provider event: {0}")]
    Record(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Deliver request input, stream sanitized event names, and await the process exit.
///
/// # Errors
/// Returns an error when the process or stream fails, or execution times out or is cancelled.
pub fn execute(
    adapter: &mut impl Adapter,
    invocation: Invocation,
    timeout: Duration,
    cancel: &AtomicBool,
    mut observe: impl FnMut(&'static str) -> Result<(), ExecutionError>,
) -> Result<Completion, ExecutionError> {
    manage(invocation, cancel, |child, pipe| {
        supervise(
            child,
            pipe,
            adapter,
            Instant::now(),
            timeout,
            cancel,
            &mut observe,
        )
    })
}

pub(crate) struct Capture {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
}

pub(crate) fn capture(
    command: Command,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Capture, ExecutionError> {
    manage(
        Invocation {
            command,
            stdin: Vec::new(),
        },
        cancel,
        |child, pipe| {
            let started = Instant::now();
            let mut stdout = Vec::new();
            loop {
                check_limit(started, timeout, cancel)?;
                pipe.send()?;
                let mut buffer = [0; 8192];
                match pipe.output.read(&mut buffer) {
                    Ok(0) => {
                        if let Some(status) = child.try_wait()? {
                            return Ok(Capture { status, stdout });
                        }
                    }
                    Ok(size) => {
                        if stdout.len() + size > LINE_LIMIT {
                            return Err(ExecutionError::OutputLimit);
                        }
                        stdout.extend_from_slice(
                            buffer.get(..size).ok_or(ExecutionError::OutputLimit)?,
                        );
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
                thread::sleep(POLL_INTERVAL);
            }
        },
    )
}

fn manage<T>(
    mut invocation: Invocation,
    cancel: &AtomicBool,
    run: impl FnOnce(&mut Child, &mut Pipe) -> Result<T, ExecutionError>,
) -> Result<T, ExecutionError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ExecutionError::Cancelled);
    }
    let (input, child_input) = UnixStream::pair()?;
    let (output, child_output) = UnixStream::pair()?;
    input.set_nonblocking(true)?;
    output.set_nonblocking(true)?;
    let mut child = invocation
        .command
        .stdin(Stdio::from(OwnedFd::from(child_input)))
        .stdout(Stdio::from(OwnedFd::from(child_output)))
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    // Dropping the invocation closes the parent's duplicate child-side descriptors.
    let mut pipe = Pipe::new(input, output, invocation.stdin);
    drop(invocation.command);
    let result = run(&mut child, &mut pipe);
    if let Err(outcome) = result {
        let group = i32::try_from(child.id()).map_err(io::Error::other)?;
        let group = Pid::from_raw(group);
        let mut stopped = killpg(group, Signal::SIGKILL);
        if stopped == Err(Errno::EPERM) && child.try_wait()?.is_some() {
            // macOS can refuse a signal while the process group leader is a zombie.
            // Reap it and check whether a remaining group still needs termination.
            stopped = killpg(group, Signal::SIGKILL);
        }
        match stopped {
            Ok(()) | Err(Errno::ESRCH) => {
                child.wait()?;
            }
            Err(source) => {
                return Err(ExecutionError::Cleanup {
                    outcome: Box::new(outcome),
                    source,
                });
            }
        }
        return Err(outcome);
    }
    result
}

struct Pipe {
    input: Option<UnixStream>,
    output: UnixStream,
    remaining: Vec<u8>,
    sent: usize,
    line: Vec<u8>,
}

impl Pipe {
    fn new(input: UnixStream, output: UnixStream, remaining: Vec<u8>) -> Self {
        Self {
            input: Some(input),
            output,
            remaining,
            sent: 0,
            line: Vec::new(),
        }
    }

    fn send(&mut self) -> Result<(), io::Error> {
        let Some(input) = &mut self.input else {
            return Ok(());
        };
        // Even an empty write fails once the child has closed its end.
        let unsent = self.remaining.get(self.sent..).unwrap_or_default();
        if !unsent.is_empty() {
            match input.write(unsent) {
                Ok(written) => self.sent += written,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
        if self.sent == self.remaining.len() {
            match input.shutdown(Shutdown::Write) {
                Err(error) if error.kind() != io::ErrorKind::NotConnected => return Err(error),
                _ => self.input = None,
            }
        }
        Ok(())
    }

    fn receive(
        &mut self,
        adapter: &mut impl Adapter,
        stream: &mut Stream,
        observe: &mut impl FnMut(&'static str) -> Result<(), ExecutionError>,
    ) -> Result<bool, ExecutionError> {
        let mut buffer = [0; 8192];
        let size = match self.output.read(&mut buffer) {
            Ok(0) if self.line.is_empty() => return Ok(true),
            Ok(0) => return Err(ExecutionError::PartialEvent),
            Ok(size) => size,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        };
        let bytes = buffer.get(..size).ok_or(ExecutionError::OutputLimit)?;
        for chunk in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.line.len() + chunk.len() > LINE_LIMIT {
                return Err(ExecutionError::OutputLimit);
            }
            self.line.extend_from_slice(chunk);
            if chunk.ends_with(b"\n") {
                if let Some(event) = adapter.decode(std::str::from_utf8(&self.line)?)? {
                    let name = match event {
                        Event::Started { .. } => "provider_started",
                        Event::Progress => "provider_progress",
                        Event::Completed { .. } => "provider_completed",
                        Event::Failed => "provider_failed",
                    };
                    stream.apply(event)?;
                    observe(name)?;
                    if matches!(stream, Stream::Failed) {
                        return Err(ProviderError::Failed.into());
                    }
                }
                self.line.clear();
            }
        }
        Ok(false)
    }
}

fn supervise(
    child: &mut Child,
    pipe: &mut Pipe,
    adapter: &mut impl Adapter,
    started: Instant,
    timeout: Duration,
    cancel: &AtomicBool,
    observe: &mut impl FnMut(&'static str) -> Result<(), ExecutionError>,
) -> Result<Completion, ExecutionError> {
    let mut stream = Stream::default();
    loop {
        check_limit(started, timeout, cancel)?;
        pipe.send()?;
        if pipe.receive(adapter, &mut stream, observe)?
            && let Some(exit) = child.try_wait()?
        {
            if pipe.input.is_some() {
                return Err(ExecutionError::IncompleteInput);
            }
            return Ok(stream.finish(exit.success())?);
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn check_limit(
    started: Instant,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(), ExecutionError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ExecutionError::Cancelled);
    }
    if started.elapsed() >= timeout {
        return Err(ExecutionError::TimedOut);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_that_exits_first_needs_no_input() -> Result<(), io::Error> {
        let (input, child_input) = UnixStream::pair()?;
        let (output, _child_output) = UnixStream::pair()?;
        input.set_nonblocking(true)?;
        drop(child_input);
        Pipe::new(input, output, Vec::new()).send()
    }
}
