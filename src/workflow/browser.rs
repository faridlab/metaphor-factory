//! Short, operator-defined checks of a synthetic app on a reserved local port.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{Changes, Round, WorkflowError, write_private, write_record};
use crate::{
    gate_diagnostics::Redactor,
    gate_environment::GateEnvironment,
    gates::{BrowserEvidence, GateError, GateFailure, GateRecord, Screenshot, verify_revision},
    supervisor::{self, ExecutionError},
};

mod pictures;
mod pipe;
#[cfg(test)]
mod tests;

pub(super) const NAME: &str = "browser";
const LIMITS: &str = "Only the selected HTTP origin is routed to loopback. Chrome network settings are not an OS firewall. Browser internals, non-HTTP transports and the app process are outside DevTools coverage. Use isolated synthetic data only.";
type Check<T> = Result<T, ExecutionError>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    executable: PathBuf,
    start: Option<Vec<String>>,
    address: String,
    #[serde(default)]
    test_hosts: Vec<String>,
    ready_path: String,
    ready_timeout_seconds: u64,
    paths: Vec<PathBuf>,
    pages: Vec<Page>,
    #[serde(default = "widths")]
    widths: Vec<u32>,
    #[serde(default)]
    allow: Vec<Allowed>,
    #[serde(default)]
    compare_base: bool,
}

fn widths() -> Vec<u32> {
    vec![390, 1440]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Allowed {
    path: String,
    status: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    Open(String),
    Click(Selector),
    Type {
        role: Option<String>,
        name: Option<String>,
        css: Option<String>,
        value: String,
    },
    WaitText(String),
    ExpectText(String),
    ExpectNoText(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selector {
    role: Option<String>,
    name: Option<String>,
    css: Option<String>,
}

fn short(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 256 && !text.chars().any(char::is_control)
}

fn path_only(path: &str) -> bool {
    short(path)
        && path.starts_with('/')
        && !path.starts_with("//")
        && path
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'?' | b'#'))
}

fn selector(role: Option<&str>, name: Option<&str>, css: Option<&str>) -> bool {
    match (role, name, css) {
        (Some(r), Some(n), None) => short(r) && short(n),
        (None, None, Some(c)) => short(c),
        _ => false,
    }
}

impl Page {
    fn path(&self) -> &str {
        match self.steps.first() {
            Some(Step::Open(path)) => path,
            _ => "",
        }
    }
    fn valid(&self) -> bool {
        path_only(self.path())
            && self.steps.len() <= 10
            && self.steps.iter().skip(1).all(|step| match step {
                Step::Open(_) => false,
                Step::Click(s) => selector(s.role.as_deref(), s.name.as_deref(), s.css.as_deref()),
                Step::Type {
                    role,
                    name,
                    css,
                    value,
                } => short(value) && selector(role.as_deref(), name.as_deref(), css.as_deref()),
                Step::WaitText(s) | Step::ExpectText(s) | Step::ExpectNoText(s) => short(s),
            })
    }
}

fn test_host(host: &str) -> bool {
    host.strip_suffix(".test").is_some()
        && host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

impl Settings {
    fn host(&self) -> Option<&str> {
        let host = self
            .address
            .strip_prefix("http://")?
            .strip_suffix(":{port}")?;
        (matches!(host, "localhost" | "127.0.0.1" | "[::1]")
            || (test_host(host) && self.test_hosts.iter().any(|h| h == host)))
        .then_some(host)
    }

    pub(super) fn valid(&self) -> bool {
        self.executable.is_absolute()
            && !self.executable.as_os_str().as_encoded_bytes().contains(&0)
            && self.host().is_some()
            && self.test_hosts.iter().all(|h| test_host(h))
            && self.start.as_ref().is_none_or(|cmd| {
                cmd.first().is_some_and(|p| Path::new(p).is_absolute())
                    && cmd.iter().all(|arg| !arg.contains('\0'))
            })
            && (!self.compare_base || self.start.is_some())
            && (1..=60).contains(&self.ready_timeout_seconds)
            && path_only(&self.ready_path)
            && !self.paths.is_empty()
            && self.paths.iter().all(|p| {
                !p.as_os_str().is_empty()
                    && !p.as_os_str().as_encoded_bytes().contains(&0)
                    && p.components().all(|c| matches!(c, Component::Normal(_)))
            })
            && (1..=5).contains(&self.pages.len())
            && self.pages.iter().all(Page::valid)
            && (1..=4).contains(&self.widths.len())
            && self.widths.iter().all(|w| (240..=2560).contains(w))
            && self.widths.iter().collect::<BTreeSet<_>>().len() == self.widths.len()
            && self
                .allow
                .iter()
                .all(|a| path_only(&a.path) && a.status.is_none_or(|s| (400..600).contains(&s)))
    }

    pub(super) fn outside(&self, root: &Path) -> io::Result<bool> {
        if let Some(cmd) = &self.start
            && Path::new(&cmd[0]).canonicalize()?.starts_with(root)
        {
            return Ok(false);
        }
        Ok(!self.executable.canonicalize()?.starts_with(root))
    }

    fn needed(&self, files: &[PathBuf]) -> bool {
        files
            .iter()
            .any(|file| self.paths.iter().any(|path| file.starts_with(path)))
    }

    pub(super) fn verify(
        &self,
        round: &Round<'_>,
        changes: &Changes,
        artifact: &Path,
    ) -> Result<Option<GateRecord>, WorkflowError> {
        let input = round.input;
        let step = crate::workflow::steps::Step::new(
            round.store,
            input.run,
            round.checkout.base(),
            &changes.tested,
        );
        if !input.policy.document.selecting() && !self.needed(&changes.files) {
            write_record(
                &artifact.with_file_name("browser-skipped.json"),
                &json!({
                    "name":NAME,"revision":changes.tested,"policy":input.policy.digest,
                    "outcome":"not needed","reason":"no interface paths changed"
                }),
            )?;
            step.skipped(NAME)?;
            return Ok(None);
        }
        if input.policy.origin.is_none() || input.worker.is_some() {
            return Err(WorkflowError::BrowserPolicy);
        }
        let directory = artifact.parent().ok_or(GateError::ArtifactPath)?;
        // A stale checkout or a rejected receipt must not leave untracked pictures.
        let staging = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(directory)?;
        let mut record =
            input
                .policy
                .resource_limits
                .run(round.store, input.run, &[], round.cancel, || {
                    step.check(NAME, || self.execute(round, changes, staging.path()))
                })?;
        record.bind_policy(&input.policy.digest);
        record.persist(artifact)?;
        if let Some(browser) = &record.browser {
            for name in browser
                .screenshots
                .iter()
                .map(|shot| shot.file.as_str())
                .chain(["browser.html"])
            {
                std::fs::hard_link(staging.path().join(name), directory.join(name))?;
            }
        }
        staging.close()?;
        if record.cancelled() {
            return Err(WorkflowError::Cancelled);
        }
        if !record.redacted_log().is_empty() {
            crate::safety::gate_failure(
                NAME,
                None,
                &super::repair::normalize(record.redacted_log()),
            );
        }
        Ok(Some(record))
    }

    fn execute(
        &self,
        round: &Round<'_>,
        changes: &Changes,
        directory: &Path,
    ) -> Result<GateRecord, WorkflowError> {
        let input = round.input;
        let root = round.checkout.path();
        let port = round.slot.ok_or(WorkflowError::BrowserPolicy)?.port();
        verify_revision(root, &changes.tested)?;
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let started_at = millis(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        );
        let started = Instant::now();
        let timeout = Duration::from_secs(input.policy.document.timeout_seconds);
        let mut report = Report {
            stage: "base checkout",
            ..Report::default()
        };
        report.position(self.pages[0].path(), self.widths[0], 0);
        let result = (|| {
            if self.compare_base {
                let base = pictures::checkout(root, &changes.base, round.cancel, timeout)?;
                report.base = true;
                self.walk(
                    base.path(),
                    directory,
                    port,
                    round.cancel,
                    timeout.saturating_sub(started.elapsed()),
                    &mut report,
                )?;
                report.base = false;
            }
            self.walk(
                root,
                directory,
                port,
                round.cancel,
                timeout.saturating_sub(started.elapsed()),
                &mut report,
            )
        })();
        let reason = match result {
            Ok(()) => {
                verify_revision(root, &changes.tested)?;
                (!report.failures.is_empty()).then_some(GateFailure::Browser)
            }
            Err(error @ ExecutionError::Cleanup { .. }) => {
                return Err(GateError::from(error).into());
            }
            Err(error) => {
                report.base = false;
                report.fail(&format!("{}: {error}", report.stage));
                Some(GateFailure::from(&error))
            }
        };
        let redactor = Redactor::for_process();
        let log = redactor.text(&report.failures.join("\n"));
        let scanner = input.scanner();
        scanner.check("browser log", &log)?;
        scanner.check("gate environment", input.environment)?;
        let mut record = GateRecord::built_in(
            NAME,
            &changes.tested,
            input.environment,
            started_at,
            millis(started.elapsed()),
            reason,
            log,
        );
        if let Some(details) = &mut record.diagnostics {
            if report.command.is_empty() {
                details.command = vec![redactor.text(&self.executable.to_string_lossy())];
            } else {
                details.command = std::mem::take(&mut report.command);
            }
        }
        report.gallery(directory)?;
        record.browser = Some(BrowserEvidence {
            limits: LIMITS.into(),
            comparison: report.comparison(),
            screenshots: report.shots,
            start: self.command(root, port).map(|cmd| redactor.command(&cmd)),
        });
        scanner.check("browser receipt", &serde_json::to_string(&record)?)?;
        Ok(record)
    }

    fn command(&self, root: &Path, port: u16) -> Option<Command> {
        self.start
            .as_ref()
            .map(|args| app_command(args, root, port))
    }

    fn walk(
        &self,
        root: &Path,
        dir: &Path,
        port: u16,
        cancel: &AtomicBool,
        timeout: Duration,
        report: &mut Report,
    ) -> Check<()> {
        let host = self
            .host()
            .ok_or_else(|| io::Error::other("invalid test host"))?;
        let ip = if host == "[::1]" {
            IpAddr::from(std::net::Ipv6Addr::LOCALHOST)
        } else {
            IpAddr::from([127, 0, 0, 1])
        };
        let socket = SocketAddr::new(ip, port);
        let origin = self.address.replace("{port}", &port.to_string());
        let limit = Limit {
            cancel,
            end: Instant::now() + timeout,
        };
        report.position(self.pages[0].path(), self.widths[0], 0);
        report.stage = "app readiness";
        let mut run = |child: Option<&mut Child>| {
            self.ready(socket, &origin, child, &limit)?;
            report.stage = "browser startup";
            pipe::run(self, &origin, dir, &limit, report)
        };
        if let Some(cmd) = self.command(root, port) {
            // A process started by another thread can hold the closed port probe
            // of the slot until it runs its program. Give it a moment.
            let busy = || TcpStream::connect_timeout(&socket, Duration::from_millis(100)).is_ok();
            let mut tries = 0;
            while busy() {
                if tries == 10 {
                    return Err(io::Error::other("slot port already in use").into());
                }
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            supervisor::service(cmd, cancel, |child| run(Some(child)))
        } else {
            run(None)
        }
    }

    fn ready(
        &self,
        socket: SocketAddr,
        origin: &str,
        mut child: Option<&mut Child>,
        limit: &Limit<'_>,
    ) -> Check<()> {
        let deadline = Instant::now() + Duration::from_secs(self.ready_timeout_seconds);
        let wait = Duration::from_millis(100);
        let request = format!(
            "GET {} HTTP/1.0\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.ready_path,
            &origin[7..]
        );
        while Instant::now() < deadline {
            limit.check()?;
            if let Some(app) = child.as_deref_mut()
                && app.try_wait()?.is_some()
            {
                return Err(io::Error::other("app exited before readiness").into());
            }
            if let Ok(mut stream) = TcpStream::connect_timeout(&socket, wait) {
                stream.set_read_timeout(Some(wait))?;
                stream.set_write_timeout(Some(wait))?;
                let mut status = [0; 12];
                if stream.write_all(request.as_bytes()).is_ok()
                    && stream.read_exact(&mut status).is_ok()
                    && status.starts_with(b"HTTP/1.")
                    && status[8..].starts_with(b" 2")
                {
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        Err(ExecutionError::TimedOut)
    }
}

pub(crate) fn app_command(args: &[String], root: &Path, port: u16) -> Command {
    let mut cmd = Command::new(&args[0]);
    GateEnvironment::default().apply(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .current_dir(root)
        .env("FACTORY_PORT_START", port.to_string())
        .args(
            args.iter()
                .skip(1)
                .map(|a| a.replace("{port}", &port.to_string())),
        );
    cmd
}

struct Limit<'a> {
    cancel: &'a AtomicBool,
    end: Instant,
}
impl Limit<'_> {
    fn check(&self) -> Check<()> {
        supervisor::check_cancel(self.cancel)?;
        if Instant::now() >= self.end {
            return Err(ExecutionError::TimedOut);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Report {
    base: bool,
    page: String,
    width: u32,
    step: usize,
    stage: &'static str,
    command: Vec<String>,
    failures: Vec<String>,
    shots: Vec<Screenshot>,
    originals: BTreeMap<String, String>,
    baseline_errors: usize,
}

impl Report {
    fn position(&mut self, page: &str, width: u32, step: usize) {
        page.clone_into(&mut self.page);
        self.width = width;
        self.step = step;
    }
    fn fail(&mut self, reason: &str) {
        if self.base {
            self.baseline_errors += 1;
            if !reason.starts_with("blocked request") {
                return;
            }
        }
        if self.failures.len() < 100 {
            self.failures.push(format!(
                "{} step {} width {}: {}",
                self.page,
                self.step,
                self.width,
                &reason[..reason.floor_char_boundary(512)]
            ));
        }
    }
}
