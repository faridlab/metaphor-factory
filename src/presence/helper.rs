use std::{path::PathBuf, process::Command, sync::atomic::AtomicBool, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, de::DeserializeOwned};

use super::Settings;
use crate::{provider::Invocation, supervisor};

pub(crate) trait Signer {
    fn sign(&self, message: &[u8], reason: &str) -> Result<Signed>;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Signed {
    pub format: u32,
    pub public_key: String,
    pub signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Status {
    format: u32,
    pub secure_enclave: bool,
    pub biometry: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Enrolled {
    format: u32,
    pub public_key: String,
    protection: String,
}

pub(crate) struct Helper {
    pub path: PathBuf,
    pub key: Option<PathBuf>,
    pub timeout: Duration,
}

impl Helper {
    pub fn new(settings: &Settings) -> Result<Self> {
        Ok(Self {
            path: Self::locate(Some(settings))?,
            key: settings.key_file.clone(),
            timeout: Duration::from_secs(120),
        })
    }

    pub fn locate(settings: Option<&Settings>) -> Result<PathBuf> {
        if let Some(path) = settings.and_then(|s| s.helper.as_ref()) {
            ensure!(path.is_absolute(), "set an absolute helper path");
            return Ok(path.clone());
        }
        Ok(std::env::current_exe()?.with_file_name("metaphor-factory-presence"))
    }

    fn call<T: DeserializeOwned>(
        &self,
        action: &str,
        reason: Option<&str>,
        message: &[u8],
    ) -> Result<T> {
        ensure!(message.len() <= 65536, "approval statement exceeds 64 KiB");
        let mut command = Command::new(&self.path);
        command.env_clear().current_dir("/").arg(action);
        if action != "status" {
            command
                .arg("--key-file")
                .arg(self.key.as_ref().context("configure key_file")?);
        }
        if let Some(text) = reason {
            command.arg("--reason").arg(text);
        }
        let output = supervisor::exchange(
            Invocation {
                command,
                stdin: message.to_vec(),
            },
            self.timeout,
            &AtomicBool::new(false),
            4096,
        )
        .map_err(|error| anyhow::anyhow!("presence helper failed: {error}"))?;
        match output.status.code() {
            Some(0) => {
                serde_json::from_slice(&output.stdout).context("invalid presence helper response")
            }
            Some(1) => bail!(crate::history::Refused::Confirmation(
                "Touch ID not confirmed. Approve again at the terminal"
            )),
            Some(2) => bail!(
                "presence helper could not run (exit 2). Check approval status and the key file"
            ),
            _ => bail!("presence helper failed. Check the installation"),
        }
    }

    pub fn status(&self) -> Result<Status> {
        let status: Status = self.call("status", None, &[])?;
        ensure!(status.format == 1, "unsupported helper format");
        Ok(status)
    }

    pub fn enrol(&self) -> Result<Enrolled> {
        let entry: Enrolled = self.call("enrol", None, &[])?;
        ensure!(
            entry.format == 1 && entry.protection == "biometry-current-set",
            "invalid enrolment response"
        );
        Ok(entry)
    }
}

impl Signer for Helper {
    fn sign(&self, message: &[u8], reason: &str) -> Result<Signed> {
        self.call("sign", Some(reason), message)
    }
}
