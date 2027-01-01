use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{GateError, GateOutcome, Policy, Receipt, Revision, Target, contract, workspace};
use crate::{
    gates::{Gate, GateFailure, GateRecord, PreparedGate, PrivateResult, verify_revision},
    secret_scan::Scanner,
    supervisor::{self, ExecutionError},
    workflow::browser::app_command,
};

pub(crate) struct Run<'a> {
    pub gate: &'a Gate,
    pub root: &'a Path,
    pub base: &'a Revision,
    pub tested: &'a Revision,
    pub environment: &'a str,
    pub timeout: Duration,
    pub cancel: &'a AtomicBool,
    pub port: Option<u16>,
    pub scanner: Scanner<'a>,
}

impl Policy {
    pub(crate) fn run(&self, run: &Run<'_>) -> Result<GateRecord, GateError> {
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let start = millis(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        );
        let clock = Instant::now();
        let deadline = clock + run.timeout;
        verify_revision(run.root, run.tested)?;
        let binding = self.binding()?;
        let target = &binding.target;
        let mut receipt = Receipt {
            environment: self.environment.clone(),
            revision: run.tested.clone(),
            operator_sha256: binding.sha256.clone(),
            specification_sha256: String::new(),
            scenarios: Vec::new(),
            rules: self.rules.clone(),
            changes: contract::Changes::default(),
            findings: Vec::new(),
        };
        receipt.inspect(run.root, run.base, target, &self.scenarios)?;
        run.scanner
            .check("Morse evidence", &serde_json::to_string(&receipt)?)?;
        let result = self.dispatch(run, deadline, &mut receipt);
        let failure = match result {
            Err(GateError::Execution(error @ ExecutionError::Cleanup { .. })) => {
                return Err(error.into());
            }
            Err(GateError::Execution(error)) => Some(GateFailure::from(&error)),
            Err(GateError::StaleRevision) => Some(GateFailure::StaleRevision),
            Err(GateError::Artifact(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                Some(GateFailure::TimedOut)
            }
            Err(error) => return Err(error),
            Ok(reason) => reason,
        };
        if failure != Some(GateFailure::Cancelled) {
            verify_revision(run.root, run.tested)?;
        }
        let message = match failure {
            None => "Morse scenarios passed.",
            Some(GateFailure::Morse) => "Morse scenario failed.",
            Some(GateFailure::RequiredCheckMissing) => {
                "DIT version check failed. The operator pin and installed CLI must both match DIT 0.23.0."
            }
            Some(GateFailure::StaleRevision) => {
                "The test service did not confirm the tested revision."
            }
            Some(_) => "Morse evidence unavailable.",
        };
        let mut record = GateRecord::built_in(
            run.gate.name(),
            run.tested,
            run.environment,
            start,
            millis(clock.elapsed()),
            failure,
            message.into(),
        );
        record.morse = Some(Box::new(receipt));
        Ok(record)
    }

    fn dispatch(
        &self,
        run: &Run<'_>,
        deadline: Instant,
        receipt: &mut Receipt,
    ) -> Result<Option<GateFailure>, GateError> {
        let home = workspace::private_dir()?;
        let binding = self.binding()?;
        let target = &binding.target;
        let socket = target.socket(run.port)?;
        let version = invoke(
            run,
            deadline,
            &binding.dit,
            home.path(),
            home.path(),
            &["--version"],
        )?;
        if let Some(reason) = version.failure {
            return Ok(Some(reason));
        }
        if binding.dit_version != "0.23.0"
            || version.code != Some(0)
            || !version.stderr.complete().is_empty()
            || !matches!(version.stdout.complete(), b"dit 0.23.0" | b"dit 0.23.0\n")
        {
            return Ok(Some(GateFailure::RequiredCheckMissing));
        }
        if let Some(args) = &target.start {
            if !super::operator_file(Path::new(&args[0]))
                || std::net::TcpListener::bind(socket).is_err()
            {
                return Err(GateError::MorsePolicy);
            }
            let command = app_command(args, run.root, socket.port());
            supervisor::service(command, run.cancel, |child| {
                Ok(self.execute(run, deadline, Some(child), receipt))
            })?
        } else {
            self.execute(run, deadline, None, receipt)
        }
    }

    fn execute(
        &self,
        run: &Run<'_>,
        deadline: Instant,
        mut child: Option<&mut Child>,
        receipt: &mut Receipt,
    ) -> Result<Option<GateFailure>, GateError> {
        for row in &mut receipt.scenarios {
            let binding = self.binding()?;
            let socket = binding.target.socket(run.port)?;
            let home = workspace::private_dir()?;
            let root = binding.target.stage(
                run,
                home.path(),
                row,
                &receipt.specification_sha256,
                deadline,
            )?;
            binding.target.settings(&root, &self.environment, socket)?;
            verify_revision(run.root, run.tested)?;
            binding
                .target
                .confirm(run, deadline, child.as_deref_mut(), socket)?;
            if self.binding()?.target.socket(run.port)? != socket {
                return Err(GateError::MorsePolicy);
            }
            let result = invoke(
                run,
                deadline,
                &binding.dit,
                home.path(),
                &root,
                &["morse", "run", &row.name, "--env", &self.environment],
            )?;
            row.exit_code = result.code;
            if let Some(reason) = result.failure {
                return Ok(Some(reason));
            }
            row.outcome = verdict(&result, socket);
            match row.outcome {
                GateOutcome::Passed => {}
                GateOutcome::Failed => return Ok(Some(GateFailure::Morse)),
                GateOutcome::Unavailable | GateOutcome::Skipped => {
                    return Ok(Some(GateFailure::InvalidReport));
                }
            }
        }
        Ok(None)
    }
}

fn invoke(
    run: &Run<'_>,
    deadline: Instant,
    dit: &Path,
    home: &Path,
    root: &Path,
    args: &[&str],
) -> Result<PrivateResult, GateError> {
    let mut command = Command::new(dit);
    workspace::isolate(&mut command, home, root);
    command.args(args);
    let prepared = PreparedGate {
        command,
        container: None,
        environment_variables: Vec::new(),
    };
    Gate::capture_private(prepared, Vec::new(), remaining(deadline)?, run.cancel)
}

// Only column-zero records carry evidence. Captures and response bodies are untrusted.
fn verdict(result: &PrivateResult, socket: SocketAddr) -> GateOutcome {
    let Ok(stdout) = std::str::from_utf8(result.stdout.complete()) else {
        return GateOutcome::Unavailable;
    };
    if !result.stderr.complete().is_empty() {
        return GateOutcome::Unavailable;
    }
    let mut lines = stdout.lines();
    let expected = match result.code {
        Some(0) => {
            let Some(count) = lines
                .next_back()
                .and_then(|line| line.strip_suffix(" step(s), all green"))
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| *n > 0)
            else {
                return GateOutcome::Unavailable;
            };
            Some(count)
        }
        Some(1) => None,
        _ => return GateOutcome::Unavailable,
    };
    let origin = format!("http://{socket}");
    let mut passed = 0;
    let mut failed = false;
    for line in lines {
        if line.is_empty() || line.starts_with("      ") {
            continue;
        }
        let step = if let Some(step) = line.strip_prefix("ok    ") {
            passed += 1;
            step
        } else if let Some(step) = line.strip_prefix("FAIL  ") {
            failed = true;
            step
        } else {
            return GateOutcome::Unavailable;
        };
        if !valid_step(step, &origin) {
            return GateOutcome::Unavailable;
        }
    }
    match expected {
        Some(count) if !failed && passed >= count => GateOutcome::Passed,
        None if failed => GateOutcome::Failed,
        _ => GateOutcome::Unavailable,
    }
}

fn valid_step(line: &str, origin: &str) -> bool {
    let mut fields = line.split_ascii_whitespace();
    let (Some(method), Some(status), Some(elapsed), Some(url), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return false;
    };
    method.bytes().all(|b| b.is_ascii_uppercase())
        && status.len() == 3
        && status.bytes().all(|b| b.is_ascii_digit())
        && elapsed
            .strip_suffix("ms")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && url
            .strip_prefix(origin)
            .is_some_and(|s| s.is_empty() || s.starts_with('/'))
}

pub(super) fn remaining(deadline: Instant) -> Result<Duration, ExecutionError> {
    deadline
        .checked_duration_since(Instant::now())
        .ok_or(ExecutionError::TimedOut)
}

impl Target {
    fn confirm(
        &self,
        run: &Run<'_>,
        deadline: Instant,
        mut child: Option<&mut Child>,
        socket: SocketAddr,
    ) -> Result<(), GateError> {
        loop {
            supervisor::check_cancel(run.cancel)?;
            if let Some(app) = child.as_deref_mut()
                && app.try_wait()?.is_some()
            {
                return Err(GateError::StaleRevision);
            }
            let wait = remaining(deadline)?.min(Duration::from_millis(200));
            match TcpStream::connect_timeout(&socket, wait) {
                Ok(mut stream) => {
                    stream.set_write_timeout(Some(wait))?;
                    let request = format!(
                        "GET {} HTTP/1.0\r\nHost: {socket}\r\nConnection: close\r\n\r\n",
                        self.version_path
                    );
                    stream.write_all(request.as_bytes())?;
                    let mut bytes = Vec::new();
                    let mut chunk = [0; 512];
                    loop {
                        supervisor::check_cancel(run.cancel)?;
                        stream.set_read_timeout(Some(
                            remaining(deadline)?.min(Duration::from_secs(1)),
                        ))?;
                        let count = stream.read(&mut chunk)?;
                        if count == 0 {
                            break;
                        }
                        bytes.extend_from_slice(&chunk[..count]);
                        if bytes.len() > 8192 {
                            return Err(GateError::StaleRevision);
                        }
                    }
                    let reply =
                        std::str::from_utf8(&bytes).map_err(|_| GateError::StaleRevision)?;
                    let (header, body) = reply
                        .split_once("\r\n\r\n")
                        .ok_or(GateError::StaleRevision)?;
                    if (header.starts_with("HTTP/1.0 200 ") || header.starts_with("HTTP/1.1 200 "))
                        && body.trim() == run.tested.as_str()
                    {
                        return Ok(());
                    }
                    return Err(GateError::StaleRevision);
                }
                Err(e) if child.is_some() && e.kind() == io::ErrorKind::ConnectionRefused => {
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(_) => return Err(GateError::StaleRevision),
            }
        }
    }
}
