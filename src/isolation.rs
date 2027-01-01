//! Build isolated commands from an operator-owned, local container runtime configuration.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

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
        let output = self
            .runtime(client_config.path())
            .args([
                "info",
                "--format",
                "{{println .OSType}}{{json .SecurityOptions}}",
            ])
            .output()?;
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
            label: format!(
                "metaphor.factory.worker={:032x}",
                u128::from_be_bytes(nonce)
            ),
        })
    }

    fn reject_image_credentials(&self, client_config: &Path) -> Result<(), IsolationError> {
        let output = self
            .runtime(client_config)
            .args([
                "image",
                "inspect",
                "--format",
                "{{range .Config.Env}}{{println (index (split . \"=\") 0)}}{{end}}",
                &self.image,
            ])
            .output()?;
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
    /// Stop and remove any containers still alive after the pass.
    ///
    /// # Errors
    /// Returns an error if the selected engine cannot verify cleanup.
    pub fn finish(&self) -> Result<(), IsolationError> {
        let select = format!("label={}", self.label);
        let output = self
            .config
            .runtime(self.client_config.path())
            .args(["ps", "-aq", "--filter", &select])
            .output()?;
        if !output.status.success() {
            return Err(IsolationError::Cleanup);
        }
        let ids = std::str::from_utf8(&output.stdout).map_err(|_| IsolationError::Cleanup)?;
        let ids: Vec<_> = ids.split_whitespace().collect();
        if ids
            .iter()
            .any(|id| !id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err(IsolationError::Cleanup);
        }
        if !ids.is_empty()
            && !self
                .config
                .runtime(self.client_config.path())
                .args(["rm", "-f"])
                .args(ids)
                .output()?
                .status
                .success()
        {
            return Err(IsolationError::Cleanup);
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
