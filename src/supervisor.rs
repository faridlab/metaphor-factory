//! Supervise a provider process group and emit allowlisted activity.

use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use thiserror::Error;

use crate::gate_diagnostics::ReadState;
use crate::provider::{Adapter, Completion, Event, Invocation, ProviderError, Stream, Usage};
use crate::run::RunId;
use crate::store::{Store, StoreError};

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

// Only the workflow thread reads this connection. Matching the signal flag
// keeps tracker publication and worker cleanup independent of cancellation.
struct RunPoll {
    store: Store,
    id: Option<RunId>,
    signal: *const AtomicBool,
    next: Instant,
}

thread_local! {
    static BATCH_CHILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RUN_POLL: RefCell<Option<RunPoll>> = const { RefCell::new(None) };
}

// A scoped worker has no database connection. Its owner polls the run and
// signals the whole batch. Still wait for descendants after the leader exits.
pub(crate) fn batch_child() {
    BATCH_CHILD.set(true);
}

pub(crate) struct Watch(Option<RunPoll>);

impl Drop for Watch {
    fn drop(&mut self) {
        RUN_POLL.set(self.0.take());
    }
}

pub(crate) fn watch_run(
    store: &Store,
    id: RunId,
    signal: &AtomicBool,
) -> Result<Watch, StoreError> {
    watch(store, Some(id), signal)
}

pub(crate) fn watch(
    store: &Store,
    id: Option<RunId>,
    signal: &AtomicBool,
) -> Result<Watch, StoreError> {
    let reader = Store::open_for_read(&store.path)?;
    reader.connection.busy_timeout(Duration::from_millis(100))?;
    let previous = RUN_POLL.replace(Some(RunPoll {
        store: reader,
        id,
        signal: std::ptr::from_ref(signal),
        next: Instant::now(),
    }));
    Ok(Watch(previous))
}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<(), ExecutionError> {
    if cancel.load(Ordering::Relaxed) || crate::safety::poll().is_err() {
        return Err(ExecutionError::Cancelled);
    }
    RUN_POLL.with_borrow_mut(|slot| {
        let Some(run) = slot else { return Ok(()) };
        if !std::ptr::eq(run.signal, std::ptr::from_ref(cancel)) || Instant::now() < run.next {
            return Ok(());
        }
        run.next = Instant::now() + Duration::from_millis(100);
        let stopped = match run.id {
            Some(id) => run.store.cancel_requested(id),
            None => run.store.queue_stopped(),
        };
        match stopped {
            Ok(true) => Err(ExecutionError::Cancelled),
            Ok(false) => Ok(()),
            Err(StoreError::Database(error))
                if matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(ExecutionError::Record(Box::new(error))),
        }
    })
}

/// Deliver request input, stream sanitized event names, and await the process exit.
///
/// # Errors
/// Returns an error when the process or stream fails, or execution times out or is cancelled.
pub fn execute(
    adapter: &mut (impl Adapter + ?Sized),
    invocation: Invocation,
    timeout: Duration,
    cancel: &AtomicBool,
    mut observe: impl FnMut(&'static str, Option<&str>) -> Result<(), ExecutionError>,
) -> Result<Completion, ExecutionError> {
    execute_observed(
        adapter,
        invocation,
        timeout,
        cancel,
        None,
        &mut false,
        |event| observe(event.name, event.model),
    )
}

#[derive(Clone, Copy)]
pub(crate) struct Observation<'a> {
    pub name: &'static str,
    pub model: Option<&'a str>,
    pub path: Option<&'a str>,
    pub usage: Option<&'a Usage>,
    pub at_least: u32,
    pub reset: Option<crate::limits::wait::Reset>,
}

impl<'a> Observation<'a> {
    fn from_event(event: &'a Event) -> Self {
        let mut usage = None;
        let mut at_least = 0;
        let mut model = None;
        let mut path = None;
        let name = match event {
            Event::Started { .. } => "provider_started",
            Event::StartedWithModel { model: value, .. } => {
                model = crate::model_policy::safe_identifier(value);
                "provider_started"
            }
            Event::Progress => "provider_progress",
            Event::Reconnecting => crate::provider::Activity::Waiting.name(),
            Event::Activity { kind, path: file } => {
                path = file.as_deref();
                kind.name()
            }
            Event::Completed { usage: report, .. } => {
                usage = report.as_ref();
                "provider_completed"
            }
            Event::RateLimited {
                usage: report,
                at_least: minimum,
                ..
            } => {
                at_least = *minimum;
                usage = report.as_ref();
                "rate_limited"
            }
            Event::Failed { usage: report } | Event::Disconnected { usage: report } => {
                usage = report.as_ref();
                "provider_failed"
            }
        };
        Self {
            name,
            model,
            path,
            usage,
            at_least,
            reset: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Diagnostic<'a> {
    Compatibility(&'a crate::model_policy::ModelSelection),
    AccountCheck(&'a crate::model_policy::ModelSelection),
}

pub(crate) fn execute_observed(
    adapter: &mut (impl Adapter + ?Sized),
    invocation: Invocation,
    timeout: Duration,
    cancel: &AtomicBool,
    diagnostic: Option<Diagnostic<'_>>,
    started: &mut bool,
    mut observe: impl FnMut(Observation<'_>) -> Result<(), ExecutionError>,
) -> Result<Completion, ExecutionError> {
    let _files = adapter.begin_call()?;
    // Only synthetic checks capture stderr for compatibility diagnostics.
    manage(
        invocation,
        cancel,
        diagnostic.is_some(),
        |child, pipe, errors| {
            *started = true;
            let mut stderr = Vec::new();
            let result = supervise(
                child,
                pipe,
                adapter,
                errors.map(|source| (source, &mut stderr)),
                timeout,
                cancel,
                &mut observe,
            );
            result.map_err(|error| match diagnostic {
                Some(Diagnostic::AccountCheck(_))
                    if matches!(
                        error,
                        ExecutionError::Protocol(ProviderError::ReviewOperation)
                    ) =>
                {
                    error
                }
                Some(
                    Diagnostic::Compatibility(selection) | Diagnostic::AccountCheck(selection),
                ) => selection.compatibility_error(error, &pipe.line, &stderr),
                None => error,
            })
        },
    )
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
    let mut stdout = Vec::new();
    let status = stream(command, Vec::new(), timeout, cancel, |chunk| {
        if stdout.len() + chunk.len() > LINE_LIMIT {
            return Err(ExecutionError::OutputLimit);
        }
        stdout.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(Capture { status, stdout })
}

// Feed input while draining output. The consumer owns the retention limit.
pub(crate) fn stream(
    command: Command,
    stdin: Vec<u8>,
    timeout: Duration,
    cancel: &AtomicBool,
    mut consume: impl FnMut(&[u8]) -> Result<(), ExecutionError>,
) -> Result<ExitStatus, ExecutionError> {
    manage(
        Invocation { command, stdin },
        cancel,
        false,
        |child, pipe, _| {
            let started = Instant::now();
            let mut buffer = [0; 8192];
            loop {
                check_limit(started, timeout, cancel)?;
                pipe.send()?;
                match pipe.output.read(&mut buffer) {
                    Ok(0) => {
                        if let Some(status) = group_exit(child, cancel, false)? {
                            return Ok(status);
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    Ok(size) => consume(&buffer[..size])?,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        wait_for_gate_output(Some(&pipe.output), None)?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error.into()),
                }
            }
        },
    )
}

pub(crate) fn capture_gate(
    invocation: Invocation,
    timeout: Duration,
    cancel: &AtomicBool,
    redactor: &crate::gate_diagnostics::Redactor,
    stdout: &mut crate::gate_diagnostics::Output,
    stderr: &mut crate::gate_diagnostics::Output,
) -> Result<ExitStatus, ExecutionError> {
    capture_pair(
        invocation,
        timeout,
        cancel,
        redactor,
        (stdout, stderr),
        None,
    )
}

// Protocol exchanges must also wait for descendants outside an active run
// (notably during installation checks and notification delivery).
pub(crate) fn exchange(
    invocation: Invocation,
    timeout: Duration,
    cancel: &AtomicBool,
    limit: usize,
) -> Result<Capture, ExecutionError> {
    use crate::gate_diagnostics::{Output, Redactor};
    let mut stdout = Output::private();
    let mut stderr = Output::private();
    let status = capture_pair(
        invocation,
        timeout,
        cancel,
        &Redactor::for_process(),
        (&mut stdout, &mut stderr),
        Some(limit),
    )?;
    Ok(Capture {
        status,
        stdout: stdout.complete().to_vec(),
    })
}

fn capture_pair(
    invocation: Invocation,
    timeout: Duration,
    cancel: &AtomicBool,
    redactor: &crate::gate_diagnostics::Redactor,
    (stdout, stderr): (
        &mut crate::gate_diagnostics::Output<'_>,
        &mut crate::gate_diagnostics::Output<'_>,
    ),
    limit: Option<usize>,
) -> Result<ExitStatus, ExecutionError> {
    manage(invocation, cancel, true, |child, pipe, errors| {
        let errors = errors.ok_or_else(|| io::Error::other("missing gate stderr pipe"))?;
        let started = Instant::now();
        let mut stdout_closed = false;
        let mut stderr_closed = false;
        loop {
            check_limit(started, timeout, cancel)?;
            pipe.send()?;
            let stdout_state = stdout.read(&mut pipe.output, redactor)?;
            if stdout.exceeds_limit() {
                return Err(ExecutionError::OutputLimit);
            }
            let stderr_state = stderr.read(errors, redactor)?;
            if stderr.exceeds_limit()
                || limit.is_some_and(|max| stdout.complete().len() + stderr.complete().len() > max)
            {
                return Err(ExecutionError::OutputLimit);
            }
            stdout_closed |= matches!(stdout_state, ReadState::End);
            stderr_closed |= matches!(stderr_state, ReadState::End);
            if stdout_closed
                && stderr_closed
                && let Some(status) = group_exit(child, cancel, limit.is_some())?
            {
                if limit.is_some() && pipe.input.is_some() {
                    return Err(ExecutionError::IncompleteInput);
                }
                return Ok(status);
            }
            if !matches!(stdout_state, ReadState::Progress)
                && !matches!(stderr_state, ReadState::Progress)
            {
                wait_for_gate_output(
                    (!stdout_closed).then_some(&pipe.output),
                    (!stderr_closed).then_some(errors),
                )?;
            }
        }
    })
}

fn wait_for_gate_output(
    stdout: Option<&UnixStream>,
    stderr: Option<&UnixStream>,
) -> io::Result<()> {
    let mut readers: Vec<_> = stdout
        .into_iter()
        .chain(stderr)
        .map(|stream| PollFd::new(stream.as_fd(), PollFlags::POLLIN))
        .collect();
    if readers.is_empty() {
        thread::sleep(POLL_INTERVAL);
        return Ok(());
    }
    match poll(&mut readers, 10_u8) {
        Ok(_) | Err(Errno::EINTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn manage<T>(
    mut invocation: Invocation,
    cancel: &AtomicBool,
    capture_errors: bool,
    run: impl FnOnce(&mut Child, &mut Pipe, Option<&mut UnixStream>) -> Result<T, ExecutionError>,
) -> Result<T, ExecutionError> {
    crate::safety::event();
    check_cancel(cancel)?;
    let (input, child_input) = UnixStream::pair()?;
    let (output, child_output) = UnixStream::pair()?;
    input.set_nonblocking(true)?;
    output.set_nonblocking(true)?;
    let (mut errors, child_errors) = if capture_errors {
        let (errors, child_errors) = UnixStream::pair()?;
        errors.set_nonblocking(true)?;
        (Some(errors), Stdio::from(OwnedFd::from(child_errors)))
    } else {
        (None, Stdio::null())
    };
    crate::safety::check().map_err(|_| ExecutionError::Cancelled)?;
    let mut marker = crate::safety::processes::reserve()?;
    let mut child = invocation
        .command
        .stdin(Stdio::from(OwnedFd::from(child_input)))
        .stdout(Stdio::from(OwnedFd::from(child_output)))
        .stderr(child_errors)
        .process_group(0)
        .spawn()?;
    // Dropping the invocation closes the parent's duplicate child-side descriptors.
    let mut pipe = Pipe::new(input, output, invocation.stdin);
    drop(invocation.command);
    let record = crate::safety::processes::identify(&mut marker, child.id());
    let result = match &record {
        Ok(()) => run(&mut child, &mut pipe, errors.as_mut()),
        Err(error) => Err(ExecutionError::Io(io::Error::other(error.to_string()))),
    };
    if let Err(outcome) = result {
        let outcome = if crate::safety::check().is_err() {
            ExecutionError::Cancelled
        } else {
            outcome
        };
        let group = i32::try_from(child.id()).map_err(io::Error::other)?;
        let group = Pid::from_raw(group);
        if let Err(source) = stop_group(&mut child, group, || killpg(group, Signal::SIGKILL)) {
            if let Some(file) = &mut marker {
                file.disable_cleanup(true);
            }
            return Err(ExecutionError::Cleanup {
                outcome: Box::new(outcome),
                source,
            });
        }
        return Err(outcome);
    }
    crate::safety::check().map_err(|_| ExecutionError::Cancelled)?;
    result
}

// A provider can close its pipes and leave a child running. Keep polling
// the run until that group exits, even after the leader has been reaped.
fn group_exit(
    child: &mut Child,
    cancel: &AtomicBool,
    wait: bool,
) -> io::Result<Option<ExitStatus>> {
    let status = child.try_wait()?;
    if status.is_some()
        && (wait
            || BATCH_CHILD.get()
            || RUN_POLL.with_borrow(|slot| {
                slot.as_ref()
                    .is_some_and(|run| std::ptr::eq(run.signal, std::ptr::from_ref(cancel)))
            }))
    {
        let group = Pid::from_raw(i32::try_from(child.id()).map_err(io::Error::other)?);
        if killpg(group, None) != Err(Errno::ESRCH) {
            return Ok(None);
        }
    }
    Ok(status)
}

pub(crate) fn stop_group(
    child: &mut Child,
    group: Pid,
    mut stop: impl FnMut() -> nix::Result<()>,
) -> nix::Result<()> {
    let started = Instant::now();
    let mut sent = false;
    loop {
        if !sent {
            match stop() {
                Ok(()) | Err(Errno::ESRCH) => sent = true,
                Err(Errno::EPERM) => {}
                Err(error) => return Err(error),
            }
        }
        // macOS can refuse a signal during exit, even just after reaping.
        // A dead leader alone says nothing about the rest of its group.
        let exit = child
            .try_wait()
            .map_err(|error| Errno::try_from(error).unwrap_or(Errno::EIO))?;
        if exit.is_some() && killpg(group, None) == Err(Errno::ESRCH) {
            return Ok(());
        }
        if !sent && started.elapsed() >= Duration::from_secs(1) {
            return Err(Errno::EPERM);
        }
        if started.elapsed() >= Duration::from_secs(3) {
            return Err(Errno::ETIMEDOUT);
        }
        thread::sleep(POLL_INTERVAL);
    }
}

struct Pipe {
    input: Option<UnixStream>,
    output: UnixStream,
    remaining: Vec<u8>,
    sent: usize,
    line: Vec<u8>,
    steps: crate::safety::Steps,
    reset: crate::limits::wait::Reset,
}

impl Pipe {
    fn new(input: UnixStream, output: UnixStream, remaining: Vec<u8>) -> Self {
        Self {
            input: Some(input),
            output,
            remaining,
            sent: 0,
            line: Vec::new(),
            steps: crate::safety::Steps::default(),
            reset: crate::limits::wait::Reset::default(),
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
        adapter: &mut (impl Adapter + ?Sized),
        stream: &mut Stream,
        observe: &mut impl FnMut(Observation<'_>) -> Result<(), ExecutionError>,
    ) -> Result<bool, ExecutionError> {
        let mut buffer = [0; 8192];
        let size = match self.output.read(&mut buffer) {
            Ok(0) if self.line.is_empty() || adapter.final_output() => return Ok(true),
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
            if !adapter.final_output() && chunk.ends_with(b"\n") {
                let decoded = match adapter.decode(std::str::from_utf8(&self.line)?) {
                    Err(ProviderError::InvalidCompletion { usage, error }) => {
                        observe(Observation::from_event(&Event::Failed {
                            usage: Some(*usage),
                        }))?;
                        return Err((*error).into());
                    }
                    other => other?,
                };
                if let Some(event) = decoded {
                    self.steps
                        .observe(&self.line)
                        .map_err(|_| ExecutionError::Cancelled)?;
                    let mut observation = Observation::from_event(&event);
                    observation.reset = self.reset.observe(adapter.provider(), &event, &self.line);
                    observe(observation)?;
                    stream.apply(event)?;
                    if matches!(stream, Stream::Failed { .. }) {
                        return Err(stream.failure().into());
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
    adapter: &mut (impl Adapter + ?Sized),
    mut errors: Option<(&mut UnixStream, &mut Vec<u8>)>,
    timeout: Duration,
    cancel: &AtomicBool,
    observe: &mut impl FnMut(Observation<'_>) -> Result<(), ExecutionError>,
) -> Result<Completion, ExecutionError> {
    let started = Instant::now();
    let mut stream = Stream::default();
    if adapter.final_output() {
        let event = Event::Started {
            session: "unknown".to_owned(),
        };
        observe(Observation::from_event(&event))?;
        stream.apply(event)?;
    }
    loop {
        check_limit(started, timeout, cancel)?;
        pipe.send()?;
        let received = pipe.receive(adapter, &mut stream, observe);
        if let Some((source, diagnostic)) = &mut errors {
            let mut bytes = [0; 8192];
            match source.read(&mut bytes) {
                Ok(size) => {
                    let keep = size.min(16_384_usize.saturating_sub(diagnostic.len()));
                    diagnostic.extend_from_slice(&bytes[..keep]);
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let ended = received?;
        if ended && let Some(exit) = group_exit(child, cancel, false)? {
            if pipe.input.is_some() {
                return Err(ExecutionError::IncompleteInput);
            }
            if adapter.final_output() && exit.success() {
                let event = adapter
                    .decode(std::str::from_utf8(&pipe.line)?)?
                    .ok_or(ProviderError::Incomplete)?;
                observe(Observation::from_event(&event))?;
                stream.apply(event)?;
            }
            return Ok(stream.finish(exit.success())?);
        }
        if ended {
            thread::sleep(POLL_INTERVAL);
        } else {
            // Read on at once while output is waiting. A pause after every
            // block would let large output run into the time limit.
            wait_for_gate_output(Some(&pipe.output), None)?;
        }
    }
}

fn check_limit(
    started: Instant,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(), ExecutionError> {
    check_cancel(cancel)?;
    if started.elapsed() >= timeout {
        return Err(ExecutionError::TimedOut);
    }
    Ok(())
}

/// Keep a local service under the run's stop controls for the duration of a check.
pub(crate) fn service<T>(
    mut command: Command,
    cancel: &AtomicBool,
    run: impl FnOnce(&mut Child) -> Result<T, ExecutionError>,
) -> Result<T, ExecutionError> {
    crate::safety::event();
    check_cancel(cancel)?;
    let mut marker = crate::safety::processes::reserve()?;
    let mut child = command.stderr(Stdio::null()).process_group(0).spawn()?;
    drop(command);
    let record = crate::safety::processes::identify(&mut marker, child.id());
    let result = match &record {
        Ok(()) => run(&mut child),
        Err(error) => Err(ExecutionError::Io(io::Error::other(error.to_string()))),
    };
    let group = Pid::from_raw(i32::try_from(child.id()).map_err(io::Error::other)?);
    if let Err(source) = stop_group(&mut child, group, || killpg(group, Signal::SIGKILL)) {
        if let Some(file) = &mut marker {
            file.disable_cleanup(true);
        }
        return Err(ExecutionError::Cleanup {
            outcome: Box::new(
                result
                    .err()
                    .unwrap_or_else(|| io::Error::other("service finished").into()),
            ),
            source,
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leader_exits_during_a_refused_stop() -> anyhow::Result<()> {
        let mut child = Command::new("sh")
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let group = Pid::from_raw(child.id().try_into()?);
        let mut input = child.stdin.take();
        // Let the leader exit at the first signal. Even a retry can return EPERM.
        let result = stop_group(&mut child, group, || {
            drop(input.take());
            Err(Errno::EPERM)
        });
        child.wait()?;
        assert_eq!(result, Ok(()));
        Ok(())
    }

    #[test]
    fn a_leader_that_never_exits_cannot_block_cleanup() -> anyhow::Result<()> {
        let mut child = Command::new("sleep").arg("10").process_group(0).spawn()?;
        let group = Pid::from_raw(child.id().try_into()?);
        let result = stop_group(&mut child, group, || Ok(()));
        child.kill()?;
        child.wait()?;
        assert_eq!(result, Err(Errno::ETIMEDOUT));
        Ok(())
    }

    #[test]
    fn a_successful_signal_is_not_proof_that_the_group_stopped() -> anyhow::Result<()> {
        let mut leader = Command::new("sh")
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let group = Pid::from_raw(leader.id().try_into()?);
        let mut member = Command::new("sleep")
            .arg("10")
            .process_group(group.as_raw())
            .spawn()?;
        leader.wait()?;
        let result = stop_group(&mut leader, group, || Ok(()));
        member.kill()?;
        member.wait()?;
        assert_eq!(result, Err(Errno::ETIMEDOUT));
        Ok(())
    }

    #[test]
    fn a_refused_stop_still_reports_a_live_group_member() -> anyhow::Result<()> {
        let mut leader = Command::new("sh")
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let group = Pid::from_raw(leader.id().try_into()?);
        let mut member = Command::new("sleep")
            .arg("10")
            .process_group(group.as_raw())
            .spawn()?;
        leader.wait()?;
        let result = stop_group(&mut leader, group, || Err(Errno::EPERM));
        member.kill()?;
        member.wait()?;
        assert_eq!(result, Err(Errno::EPERM));
        Ok(())
    }

    #[test]
    fn a_child_that_exits_first_needs_no_input() -> Result<(), io::Error> {
        let (input, child_input) = UnixStream::pair()?;
        let (output, _child_output) = UnixStream::pair()?;
        input.set_nonblocking(true)?;
        drop(child_input);
        Pipe::new(input, output, Vec::new()).send()
    }
}
