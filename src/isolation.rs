//! Build isolated commands from an operator-owned, local container runtime configuration.

use std::ffi::OsString;
use std::fs;
use std::io;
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

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerConfig {
    runtime: PathBuf,
    socket: PathBuf,
    image: String,
}

#[derive(Debug, Error)]
pub enum IsolationError {
    #[error(
        "isolated worker requires absolute runtime and Unix socket paths and an immutable image ID"
    )]
    Configuration,
    #[error("isolated worker cannot reach a trusted local Linux container engine")]
    Runtime,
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
pub(crate) enum MountAccess {
    ReadOnly,
    ReadWrite,
}

impl WorkerConfig {
    /// Verify the operator-selected runtime and reserve a unique container label for a run.
    ///
    /// # Errors
    /// Returns an error for invalid settings, an inaccessible engine or an engine without isolation.
    pub fn open(&self) -> Result<Worker, IsolationError> {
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
            &["--format", "{{println .OSType}}{{json .SecurityOptions}}"],
            PROBE_TIMEOUT,
        )?;
        let info = std::str::from_utf8(&output.stdout).map_err(|_| IsolationError::Runtime)?;
        let (os_type, security_options) = info.split_once('\n').ok_or(IsolationError::Runtime)?;
        if !output.status.success()
            || os_type != "linux"
            || !cfg!(any(target_os = "macos", target_os = "linux"))
        {
            return Err(IsolationError::Runtime);
        }
        let security: Option<Vec<String>> =
            serde_json::from_str(security_options).map_err(|_| IsolationError::Runtime)?;
        if cfg!(target_os = "linux")
            && !security
                .is_some_and(|options| options.iter().any(|option| option == "name=rootless"))
        {
            return Err(IsolationError::Rootless);
        }
        self.reject_image_credentials(client_config.path())?;
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce).map_err(io::Error::other)?;
        Ok(Worker {
            config: self.clone(),
            client_config,
            label: format!("{LABEL_PREFIX}{:032x}", u128::from_be_bytes(nonce)),
        })
    }

    fn reject_image_credentials(&self, client_config: &Path) -> Result<(), IsolationError> {
        let output = self.engine(
            client_config,
            "image",
            &[
                "inspect",
                "--format",
                "{{range .Config.Env}}{{println (index (split . \"=\") 0)}}{{end}}",
                &self.image,
            ],
            PROBE_TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(IsolationError::Runtime);
        }
        let names = std::str::from_utf8(&output.stdout).map_err(|_| IsolationError::Runtime)?;
        if let Some(name) = names
            .lines()
            .find(|name| crate::gate_environment::unsafe_key(name))
        {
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
        supervisor::capture(command, timeout, &AtomicBool::new(false)).map_err(|source| {
            IsolationError::Engine {
                operation,
                source: Box::new(source),
            }
        })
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
    fn record_path(state: &Path, run: RunId) -> PathBuf {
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
        self.finish()?;
        fs::remove_file(path)?;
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

    pub(crate) fn command(
        &self,
        child: &Command,
        checkout: Option<&Path>,
        access: MountAccess,
    ) -> Result<Command, IsolationError> {
        let mut command = self.config.runtime(self.client_config.path());
        command.args([
            "run",
            "--rm",
            "--interactive",
            "--pull=never",
            "--network=none",
            "--ipc=private",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges=true",
            "--read-only",
            "--pids-limit=256",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev",
            "--tmpfs",
            "/worker-home:rw,nosuid,nodev",
            "--env",
            "HOME=/worker-home",
            "--env",
            "TMPDIR=/tmp",
            "--label",
            &self.label,
        ]);
        if let Some(checkout) = checkout {
            bind_checkout(&mut command, &checkout.canonicalize()?, access)?;
        }
        command
            .arg("--entrypoint")
            .arg(child.get_program())
            .arg(&self.config.image)
            .args(child.get_args());
        Ok(command)
    }
}

fn bind_checkout(
    command: &mut Command,
    path: &Path,
    access: MountAccess,
) -> Result<(), IsolationError> {
    command
        .arg("--mount")
        .arg(bind(path, "/work", access)?)
        .args(["--workdir", "/work"]);
    let dot_git = path.join(".git");
    match fs::symlink_metadata(&dot_git) {
        Ok(metadata) if metadata.is_file() => {
            command
                .arg("--mount")
                .arg(bind(&dot_git, "/work/.git", MountAccess::ReadOnly)?);
        }
        Ok(_) => return Err(IsolationError::Checkout),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn bind(path: &Path, target: &str, access: MountAccess) -> Result<String, IsolationError> {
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
