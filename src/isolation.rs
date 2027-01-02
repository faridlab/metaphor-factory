//! Build isolated commands from an operator-owned, local container runtime configuration.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{run::RunId, supervisor};

const LABEL_PREFIX: &str = "metaphor.factory.worker=";
// Leave room for both listing and removal in the continuation supervisor's ten seconds.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(4);
// A busy host can answer slowly before a run, when nothing has to stop yet.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

// Keep each position even if the kernel did not expose one of the controls.
const READ_LIMITS: &str = r#"
for file in memory.max memory.swap.max cpu.max pids.max; do
    if IFS= read -r value < "/sys/fs/cgroup/$file"; then
        printf '%s\n' "$value"
    else
        printf 'missing\n'
    fi
done
"#;

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GateIsolation {
    #[default]
    TrustedLocal,
    Container,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct GateLimits {
    pub(crate) memory_mib: u32,
    pub(crate) cpus: u32,
    pub(crate) processes: u32,
}

impl Default for GateLimits {
    fn default() -> Self {
        Self {
            memory_mib: 4096,
            cpus: 4,
            processes: 1024,
        }
    }
}

impl GateLimits {
    fn memory_bytes(self) -> u64 {
        u64::from(self.memory_mib) * 1024 * 1024
    }

    fn unavailable(self, reason: &str) -> IsolationError {
        IsolationError::Limit {
            limit: "probe",
            requested: format!(
                "memory.max={}, memory.swap.max=0, cpu.max={} CPUs, pids.max={}",
                self.memory_bytes(),
                self.cpus,
                self.processes
            ),
            measured: format!("unavailable ({reason})"),
        }
    }

    fn check_measurement(self, output: &[u8]) -> Result<(), IsolationError> {
        if output.len() > 128 {
            return Err(self.unavailable("output too long"));
        }
        let text = std::str::from_utf8(output).map_err(|_| self.unavailable("invalid output"))?;
        let mut lines = text.lines();
        for (limit, expected) in [
            ("memory.max", self.memory_bytes()),
            ("memory.swap.max", 0),
            ("cpu.max", u64::from(self.cpus)),
            ("pids.max", u64::from(self.processes)),
        ] {
            let value = lines
                .next()
                .filter(|line| !line.is_empty())
                .unwrap_or("missing");
            let matches = match limit {
                // Allow less than one 4 KiB page of rounding on the memory cap only.
                "memory.max" => number(value).is_some_and(|bytes| bytes.abs_diff(expected) < 4096),
                "cpu.max" => value.split_once(' ').is_some_and(|(quota, period)| {
                    let Some((quota, period)) = number(quota).zip(number(period)) else {
                        return false;
                    };
                    period > 0 && period.checked_mul(expected) == Some(quota)
                }),
                _ => number(value) == Some(expected),
            };
            if !matches {
                let requested = if limit == "cpu.max" {
                    format!("{expected} CPUs")
                } else {
                    expected.to_string()
                };
                // Never copy arbitrary image output into an operator-facing error.
                let measured = if value == "missing"
                    || value
                        .split(' ')
                        .all(|part| part == "max" || number(part).is_some())
                {
                    value.to_owned()
                } else {
                    "invalid value".to_owned()
                };
                return Err(IsolationError::Limit {
                    limit,
                    requested,
                    measured,
                });
            }
        }
        if lines.next().is_some() {
            return Err(self.unavailable("extra output"));
        }
        Ok(())
    }
}

fn number(value: &str) -> Option<u64> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn validated_limits<'de, D: serde::Deserializer<'de>>(input: D) -> Result<GateLimits, D::Error> {
    let limits = GateLimits::deserialize(input)?;
    for (name, value, min, max) in [
        ("memory_mib", limits.memory_mib, 64, 262_144),
        ("cpus", limits.cpus, 1, 256),
        ("processes", limits.processes, 16, 65_536),
    ] {
        if !(min..=max).contains(&value) {
            return Err(serde::de::Error::custom(format!(
                "worker limits.{name} must be between {min} and {max}"
            )));
        }
    }
    Ok(limits)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerConfig {
    runtime: PathBuf,
    socket: PathBuf,
    image: String,
    #[serde(default, deserialize_with = "validated_limits")]
    limits: GateLimits,
}

#[derive(Debug, Error)]
pub enum IsolationError {
    #[error("run held: {0}")]
    Space(String),
    #[error(
        "isolated worker requires absolute runtime and Unix socket paths and an immutable image ID"
    )]
    Configuration,
    #[error("isolated worker cannot reach a trusted local Linux container engine")]
    Runtime,
    #[error(
        "a slot cannot be used with container gates because they have no network access and cannot see the slot's cache or temporary directory"
    )]
    ContainerSlot,
    #[error("container gate policy requires a configured worker")]
    Required,
    #[error("run held: cgroup {limit} requested {requested}, measured {measured}")]
    Limit {
        limit: &'static str,
        requested: String,
        measured: String,
    },
    #[error("run held: the container engine did not report a valid MemTotal")]
    MissingMemory,
    #[error(
        "run held: gate memory limit {requested} MiB exceeds the container engine's total memory of {total} MiB"
    )]
    InsufficientMemory { requested: u32, total: u64 },
    #[error("the configured worker image is missing or does not match its digest")]
    Image,
    #[error("container engine {operation}: {source}")]
    Engine {
        operation: &'static str,
        #[source]
        source: Box<supervisor::ExecutionError>,
    },
    #[error("invalid worker cleanup record for this run")]
    Record,
    #[error("worker cleanup requires unattended_worker with the original engine socket")]
    MissingEngine,
    #[error("isolated worker image declares credential-like environment variable {0}")]
    ImageCredential(String),
    #[error("unattended work on Linux requires a rootless container engine")]
    Rootless,
    #[error("isolated worker mount needs a dedicated checkout with a regular Git pointer")]
    Checkout,
    #[error("unattended work cannot access host resource {0}")]
    HostCheck(String),
    #[error("run held: Codex sandbox {0}")]
    Sandbox(String),
    #[error("isolated worker containers could not be checked or removed")]
    Cleanup,
    #[error("isolated worker I/O: {0}")]
    Io(#[from] io::Error),
}

#[derive(Clone)]
pub struct Worker {
    config: WorkerConfig,
    client_config: Arc<tempfile::TempDir>,
    label: String,
}

#[derive(Serialize, Deserialize)]
struct WorkerRecord {
    run: i64,
    socket: PathBuf,
    label: String,
}

#[derive(Clone, Copy)]
pub(crate) enum MountAccess<'a> {
    ReadOnly,
    ReadWrite,
    Gate(&'a str),
}

fn nonce() -> io::Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

impl WorkerConfig {
    pub(crate) fn image_digest(&self) -> &str {
        &self.image
    }

    #[must_use]
    pub fn limits(&self) -> GateLimits {
        self.limits
    }

    /// Verify the operator-selected runtime and reserve a unique container label for a run.
    ///
    /// # Errors
    /// Returns an error for invalid settings, an inaccessible engine or an engine without isolation.
    pub fn open(&self) -> Result<Worker, IsolationError> {
        self.open_with_cancel(&AtomicBool::new(false))
    }

    /// Verify the worker and measure its gate limits before dispatch.
    ///
    /// # Errors
    /// Returns an error if verification, measurement or cleanup fails or is cancelled.
    pub fn open_with_cancel(&self, cancel: &AtomicBool) -> Result<Worker, IsolationError> {
        let image = self
            .image
            .strip_prefix("sha256:")
            .ok_or(IsolationError::Configuration)?;
        if !self.runtime.is_absolute()
            || !self.socket.is_absolute()
            || image.len() != 64
            || !image.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(IsolationError::Configuration);
        }
        let client_config = Arc::new(tempfile::tempdir()?);
        let output = self.engine(
            client_config.path(),
            "info",
            &["--format", "{{json .}}"],
            PROBE_TIMEOUT,
        )?;
        let info: serde_json::Value =
            serde_json::from_slice(&output.stdout).map_err(|_| IsolationError::Runtime)?;
        if !output.status.success()
            || info["OSType"] != "linux"
            || !cfg!(any(target_os = "macos", target_os = "linux"))
        {
            return Err(IsolationError::Runtime);
        }
        if cfg!(target_os = "linux")
            && !info["SecurityOptions"]
                .as_array()
                .is_some_and(|options| options.iter().any(|option| option == "name=rootless"))
        {
            return Err(IsolationError::Rootless);
        }
        let total = info["MemTotal"]
            .as_u64()
            .filter(|bytes| *bytes > 0)
            .ok_or(IsolationError::MissingMemory)?
            / (1024 * 1024);
        let requested = self.limits.memory_mib;
        if u64::from(requested) > total {
            return Err(IsolationError::InsufficientMemory { requested, total });
        }
        self.verify_image(client_config.path())?;
        let worker = Worker {
            config: self.clone(),
            client_config,
            label: format!("{LABEL_PREFIX}{}", nonce()?),
        };
        worker.measure_limits(cancel)?;
        Ok(worker)
    }

    fn verify_image(&self, client_config: &Path) -> Result<(), IsolationError> {
        let output = self.engine(
            client_config,
            "image",
            &[
                "inspect",
                "--format",
                "{{println .Id}}{{range .Config.Env}}{{println (index (split . \"=\") 0)}}{{end}}",
                &self.image,
            ],
            PROBE_TIMEOUT,
        )?;
        let mut names = std::str::from_utf8(&output.stdout)
            .map_err(|_| IsolationError::Image)?
            .lines();
        if !output.status.success() || names.next() != Some(self.image.as_str()) {
            return Err(IsolationError::Image);
        }
        if let Some(name) = names.find(|name| crate::gate_environment::unsafe_key(name)) {
            return Err(IsolationError::ImageCredential(name.to_owned()));
        }
        Ok(())
    }

    fn engine(
        &self,
        client_config: &Path,
        operation: &'static str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<supervisor::Capture, IsolationError> {
        let mut command = self.runtime(client_config);
        command.arg(operation).args(args);
        // Listing and removing our labelled containers must remain possible during a stop.
        let _cleanup = matches!(operation, "ps" | "rm").then(|| crate::safety::install(None));
        supervisor::capture(command, timeout, &AtomicBool::new(false)).map_err(|source| {
            IsolationError::Engine {
                operation,
                source: Box::new(source),
            }
        })
    }

    pub(crate) fn image_inventory(
        &self,
        client_config: &Path,
    ) -> Result<(Command, &str, &Path), IsolationError> {
        if !self.runtime.is_absolute() || !self.socket.is_absolute() {
            return Err(IsolationError::Configuration);
        }
        Ok((self.runtime(client_config), &self.image, &self.socket))
    }

    fn runtime(&self, client_config: &Path) -> Command {
        let mut command = Command::new(&self.runtime);
        let mut endpoint = OsString::from("unix://");
        endpoint.push(&self.socket);
        command
            .env_clear()
            .arg("--config")
            .arg(client_config)
            .arg("--host")
            .arg(endpoint);
        command
    }
}

impl Worker {
    pub(crate) fn record_path(state: &Path, run: RunId) -> PathBuf {
        state.join(format!("artifacts/run-{}.worker.json", run.get()))
    }

    pub(crate) fn record(&self, state: &Path, run: RunId) -> Result<PathBuf, IsolationError> {
        let path = Self::record_path(state, run);
        let directory = state.join("artifacts");
        fs::create_dir_all(&directory)?;
        let file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(
            &file,
            &WorkerRecord {
                run: run.get(),
                socket: self.config.socket.clone(),
                label: self.label.clone(),
            },
        )
        .map_err(io::Error::other)?;
        file.persist_noclobber(&path).map_err(|error| error.error)?;
        Ok(path)
    }

    pub(crate) fn recover(
        state: &Path,
        run: RunId,
        config: Option<&WorkerConfig>,
    ) -> Result<bool, IsolationError> {
        let path = Self::record_path(state, run);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let record: WorkerRecord =
            serde_json::from_slice(&bytes).map_err(|_| IsolationError::Record)?;
        if record.run != run.get()
            || !record
                .label
                .strip_prefix(LABEL_PREFIX)
                .is_some_and(|nonce| {
                    nonce.len() == 32 && nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        {
            return Err(IsolationError::Record);
        }
        // Never launch an executable from the record. Cleanup also works if the image is gone.
        let config = config
            .filter(|config| {
                config.runtime.is_absolute()
                    && config.socket.is_absolute()
                    && config.socket == record.socket
            })
            .ok_or(IsolationError::MissingEngine)?;
        Self {
            config: config.clone(),
            client_config: Arc::new(tempfile::tempdir()?),
            label: record.label,
        }
        .finish_recorded(&path)?;
        Ok(true)
    }

    pub(crate) fn finish_recorded(&self, path: &Path) -> Result<(), IsolationError> {
        // An emergency stop can race the live supervisor. Only one client
        // should remove the labelled containers, even if both saw the record.
        let record = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        record.lock()?;
        if path.try_exists()? {
            self.finish()?;
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn containers(&self) -> Result<Vec<String>, IsolationError> {
        let select = format!("label={}", self.label);
        let output = self.config.engine(
            self.client_config.path(),
            "ps",
            &["-aq", "--no-trunc", "--filter", &select],
            CLEANUP_TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(IsolationError::Cleanup);
        }
        let ids = std::str::from_utf8(&output.stdout).map_err(|_| IsolationError::Cleanup)?;
        ids.split_whitespace()
            .map(|id| {
                if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(IsolationError::Cleanup);
                }
                Ok(id.to_owned())
            })
            .collect()
    }

    /// Stop and remove any containers still alive after the pass.
    ///
    /// # Errors
    /// Returns an error if the selected engine cannot verify cleanup.
    pub fn finish(&self) -> Result<(), IsolationError> {
        let ids = self.containers()?;
        if !ids.is_empty() {
            let mut args = vec!["-f"];
            args.extend(ids.iter().map(String::as_str));
            if !self
                .config
                .engine(self.client_config.path(), "rm", &args, CLEANUP_TIMEOUT)?
                .status
                .success()
            {
                return Err(IsolationError::Cleanup);
            }
        }
        Ok(())
    }

    fn measure_limits(&self, cancel: &AtomicBool) -> Result<(), IsolationError> {
        let mut probe = Command::new("/bin/sh");
        probe.args(["-c", READ_LIMITS]);
        let command = self.command(&probe, None, MountAccess::Gate(&Self::gate_name()?))?;
        let result = supervisor::capture(command, PROBE_TIMEOUT, cancel);
        // A cancelled client can leave a container running. The worker has no other
        // containers yet, and cleanup must run independently of the cancel flag.
        self.finish()?;
        let limits = self.limits();
        let output = result.map_err(|error| limits.unavailable(&error.to_string()))?;
        if !output.status.success() {
            return Err(limits.unavailable(&output.status.to_string()));
        }
        limits.check_measurement(&output.stdout)
    }

    pub(crate) fn image_digest(&self) -> &str {
        &self.config.image
    }

    pub(crate) fn limits(&self) -> GateLimits {
        self.config.limits()
    }

    pub(crate) fn gate_name() -> Result<String, IsolationError> {
        Ok(format!("factory-gate-{}", nonce()?))
    }

    pub(crate) fn oom_killed(&self, name: &str) -> Result<bool, IsolationError> {
        let output = self.config.engine(
            self.client_config.path(),
            "inspect",
            &[
                "--type",
                "container",
                "--format",
                "{{if not .State.Running}}{{.State.OOMKilled}}{{end}}",
                name,
            ],
            CLEANUP_TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(IsolationError::Runtime);
        }
        match output.stdout.trim_ascii() {
            b"true" => Ok(true),
            b"false" => Ok(false),
            _ => Err(IsolationError::Runtime),
        }
    }

    pub(crate) fn command(
        &self,
        child: &Command,
        checkout: Option<&Path>,
        access: MountAccess<'_>,
    ) -> Result<Command, IsolationError> {
        let mut command = self.config.runtime(self.client_config.path());
        command.arg("run");
        let probe = matches!(access, MountAccess::Gate(_)) && checkout.is_none();
        if let MountAccess::Gate(name) = access {
            // Before checkout allocation use the operator-owned temporary directory
            // only to select the numeric user. It is never mounted.
            let path = checkout.unwrap_or_else(|| self.client_config.path());
            let owner = path.symlink_metadata()?;
            if !owner.is_dir() {
                return Err(IsolationError::Checkout);
            }
            let user = format!("{}:{}", owner.uid().max(1), owner.gid().max(1));
            let limits = self.limits();
            let memory = format!("{}m", limits.memory_mib);
            command
                .args(["--name", name, "--user", &user])
                .arg(format!("--memory={memory}"))
                .arg(format!("--memory-swap={memory}"))
                .arg(format!("--cpus={}", limits.cpus))
                .arg(format!("--pids-limit={}", limits.processes));
        } else {
            command.args(["--rm", "--pids-limit=256"]);
        }
        command.args([
            "--interactive",
            "--pull=never",
            "--network=none",
            "--ipc=private",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges=true",
            "--read-only",
            "--env",
            "HOME=/worker-home",
            "--env",
            "TMPDIR=/tmp",
            "--label",
            &self.label,
        ]);
        if probe {
            // Only real gates need a stopped container for OOM inspection.
            command.arg("--rm");
        } else {
            command.args([
                "--tmpfs",
                "/tmp:rw,nosuid,nodev,exec,mode=1777",
                "--tmpfs",
                "/worker-home:rw,nosuid,nodev,mode=1777",
            ]);
        }
        if let Some(checkout) = checkout {
            let canonical = checkout.canonicalize()?;
            if matches!(access, MountAccess::Gate(_))
                && (canonical != checkout || self.config.socket.starts_with(&canonical))
            {
                return Err(IsolationError::Checkout);
            }
            bind_checkout(&mut command, &canonical, access)?;
        }
        command
            .arg("--entrypoint")
            .arg(child.get_program())
            .arg(&self.config.image)
            .args(child.get_args());
        Ok(command)
    }
}

// Worktrees live under state. Only the allocated child may cross the boundary.
// Check again after each provider turn, including repairs.
pub(crate) fn verify_gate_mount(
    state: &Path,
    database: &Path,
    run: RunId,
    checkout: &Path,
) -> Result<(), IsolationError> {
    let expected = state
        .canonicalize()?
        .join(format!("worktrees/run-{}", run.get()));
    if checkout.canonicalize()? != expected
        || database.canonicalize()?.starts_with(&expected)
        || database.metadata()?.nlink() != 1
    {
        return Err(IsolationError::Checkout);
    }
    Ok(())
}

fn bind_checkout(
    command: &mut Command,
    path: &Path,
    access: MountAccess<'_>,
) -> Result<(), IsolationError> {
    command
        .arg("--mount")
        .arg(bind(path, "/work", access)?)
        .args(["--workdir", "/work"]);
    let dot_git = path.join(".git");
    match fs::symlink_metadata(&dot_git) {
        Ok(metadata) if metadata.is_file() && metadata.nlink() == 1 => {
            command
                .arg("--mount")
                .arg(bind(&dot_git, "/work/.git", MountAccess::ReadOnly)?);
        }
        Ok(_) => return Err(IsolationError::Checkout),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && !matches!(access, MountAccess::Gate(_)) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn bind(path: &Path, target: &str, access: MountAccess<'_>) -> Result<String, IsolationError> {
    let path = path
        .to_str()
        .filter(|path| !path.contains([',', '"', '\r', '\n']))
        .ok_or(IsolationError::Checkout)?;
    let mode = if matches!(access, MountAccess::ReadOnly) {
        ",readonly"
    } else {
        ""
    };
    Ok(format!(
        "type=bind,bind-recursive=disabled,src={path},dst={target}{mode}"
    ))
}

#[cfg(test)]
#[path = "isolation_tests.rs"]
mod tests;
