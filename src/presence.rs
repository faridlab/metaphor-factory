//! Operator enrolment and verification of approval proofs.
mod helper;
mod proof;
#[cfg(test)]
pub(crate) mod tests;

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, BufRead, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    extensions::{operator_file, outside_git},
    prompts::digest,
    store::{PRESENCE_VERSION, Store, schema_version},
};
#[cfg(test)]
pub(crate) use helper::Signed;
pub(crate) use helper::{Helper, Signer};
pub use proof::{Audit, Check, Details};
pub(crate) use proof::{Proof, skipped};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Refused(pub(crate) &'static str);

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Method {
    TouchId,
    Terminal,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    presence: Method,
    pub(crate) enrolment: PathBuf,
    key_file: Option<PathBuf>,
    helper: Option<PathBuf>,
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) test_signer: Option<std::sync::Arc<dyn Signer + Send + Sync>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    public_key: String,
    method: Method,
    added: String,
    #[serde(default)]
    note: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrolment {
    format: u32,
    keys: Vec<Entry>,
}

fn decode<const N: usize>(text: &str) -> Result<[u8; N]> {
    ensure!(
        text.len() == 2 * N && text.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid hex data"
    );
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair)?, 16)?;
    }
    Ok(bytes)
}

fn public_key(text: &str) -> Result<[u8; 65]> {
    let bytes = decode::<65>(text)?;
    ensure!(
        bytes[0] == 4 && VerifyingKey::from_sec1_bytes(&bytes).is_ok(),
        "invalid P-256 public key"
    );
    Ok(bytes)
}

fn verify(public: &[u8; 65], message: &[u8], raw: &[u8]) -> Result<()> {
    let valid = VerifyingKey::from_sec1_bytes(public)
        .and_then(|key| key.verify(message, &Signature::from_slice(raw)?));
    ensure!(
        valid.is_ok(),
        "invalid approval signature. Review and approve again with Touch ID"
    );
    Ok(())
}

fn protected<'a>(paths: impl IntoIterator<Item = &'a Path>, owner: u32) -> bool {
    paths.into_iter().all(|path| {
        path.symlink_metadata()
            .is_ok_and(|m| m.uid() == owner && m.mode() & 0o022 == 0 && !m.is_symlink())
    })
}

fn protection(path: &Path) -> &'static str {
    if protected(path.ancestors(), 0) {
        "administrator"
    } else {
        "account"
    }
}

// State may not exist when the operator first checks the configuration.
fn resolve_state(path: &Path) -> Result<PathBuf> {
    if path.try_exists()? {
        return Ok(path.canonicalize()?);
    }
    let parent = path.parent().context("invalid state path")?;
    Ok(resolve_state(parent)?.join(path.file_name().context("invalid state path")?))
}

fn location(path: &Path, state: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .context("missing approval directory")?
        .canonicalize()?;
    let file = parent.join(path.file_name().context("missing approval file name")?);
    ensure!(
        !file.starts_with(state)
            && outside_git(&parent)
            && !parent
                .ancestors()
                .any(|dir| dir.join("HEAD").is_file() && dir.join("objects").is_dir())
            && file.file_name().is_none_or(|name| name != ".git")
            && (file
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                || operator_file(&file)),
        "keep approval files outside Git and Factory state, without file links"
    );
    Ok(file)
}

impl Settings {
    pub(crate) fn touch(&self) -> bool {
        self.presence == Method::TouchId
    }

    /// Resolve operator paths relative to the configuration.
    /// # Errors
    /// Rejects unsafe locations or missing Touch ID settings.
    pub fn bind(&mut self, config: &Path, state: &Path) -> Result<()> {
        ensure!(
            operator_file(config),
            "keep the approval configuration outside Git"
        );
        let root = config.parent().context("missing configuration directory")?;
        ensure!(
            !self.enrolment.as_os_str().is_empty()
                && self
                    .key_file
                    .as_ref()
                    .is_none_or(|k| !k.as_os_str().is_empty()),
            "approval files need nonempty paths"
        );
        let state = resolve_state(state)?;
        self.enrolment = location(&root.join(&self.enrolment), &state)?;
        if let Some(key) = &mut self.key_file {
            *key = location(&root.join(key.as_path()), &state)?;
            ensure!(
                key.as_path() != self.enrolment.as_path(),
                "use separate key and enrolment files"
            );
        }
        ensure!(
            self.presence == Method::Terminal || self.key_file.is_some(),
            "Touch ID requires key_file"
        );
        ensure!(
            self.helper.as_ref().is_none_or(|p| p.is_absolute()),
            "set an absolute helper path"
        );
        Ok(())
    }

    fn files(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.enrolment.as_path()).chain(self.key_file.as_deref())
    }

    pub(crate) fn probe_directories(&self) -> impl Iterator<Item = (&'static str, PathBuf)> {
        self.files()
            .filter_map(Path::parent)
            .filter(|dir| !protected(dir.ancestors(), 0))
            .map(|dir| ("approval directory", dir.to_owned()))
    }

    pub(crate) fn probe_paths(
        &self,
        command: &mut std::process::Command,
    ) -> Result<(), crate::isolation::IsolationError> {
        for path in self.files() {
            match path.try_exists() {
                Ok(true) if operator_file(path) => {
                    command.arg("--private").arg(path);
                }
                Ok(false) => {}
                _ => {
                    return Err(crate::isolation::IsolationError::Sandbox(
                        "cannot check approval files".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn keys(&self) -> Result<Vec<(String, [u8; 65])>> {
        ensure!(
            operator_file(&self.enrolment),
            "restore the enrolment file or enrol a key"
        );
        let data: Enrolment = serde_json::from_slice(&fs::read(&self.enrolment)?)
            .context("invalid enrolment file")?;
        ensure!(data.format == 1, "unsupported enrolment format");
        data.keys
            .iter()
            .map(|entry| {
                ensure!(entry.method == Method::TouchId, "invalid enrolled method");
                let public = public_key(&entry.public_key)?;
                Ok((digest(&public), public))
            })
            .collect()
    }

    /// Create a key and return the public entry for the operator.
    /// # Errors
    /// Refuses automation, existing keys and unavailable hardware.
    pub fn enrol(&self) -> Result<Value> {
        crate::safety::require_operator()?;
        self.create_entry()
    }

    fn create_entry(&self) -> Result<Value> {
        ensure!(
            self.presence == Method::TouchId,
            "configure touch-id to enrol"
        );
        let key = self.key_file.as_ref().context("configure key_file")?;
        ensure!(
            !key.try_exists()?,
            "choose a new key_file. The existing key will not be overwritten"
        );
        let response = Helper::new(self)?.enrol()?;
        let fingerprint = digest(&public_key(&response.public_key)?);
        let added: String =
            rusqlite::Connection::open_in_memory()?
                .query_row("SELECT date('now')", [], |r| r.get(0))?;
        let entry = Entry {
            public_key: response.public_key,
            method: Method::TouchId,
            added,
            note: String::new(),
        };
        let created = if self.enrolment.try_exists()? {
            false
        } else {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&self.enrolment)?;
            serde_json::to_writer_pretty(&mut file, &json!({"format":1,"keys":[entry]}))?;
            file.sync_all()?;
            true
        };
        Ok(
            json!({"created":created,"key":fingerprint,"entry":entry,"enrolment":protection(&self.enrolment),
            "next":if created {"Run approval status"}else{"Append this entry to the enrolment keys by hand"}}),
        )
    }
}

/// Report available hardware and counts, including retired keys.
/// # Errors
/// Returns an error for unreadable history or an invalid enrolment.
pub fn status(settings: Option<&Settings>, database: &Path) -> Result<Value> {
    let path = Helper::locate(settings)?;
    let found = path.is_file();
    let probe = Helper {
        path,
        key: None,
        timeout: std::time::Duration::from_secs(120),
    }
    .status()
    .ok();
    let mut counts = BTreeMap::<String, i64>::new();
    if database.try_exists()? {
        let store = Store::open_for_read(database)?;
        if schema_version(&store.connection)? >= PRESENCE_VERSION {
            counts = store
                .connection
                .prepare(
                    "SELECT key,count(*) FROM approval_proofs WHERE key IS NOT NULL GROUP BY key",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
        }
    }
    let mut keys = Vec::new();
    let mut level = None;
    if let Some(config) = settings
        && config.enrolment.try_exists()?
    {
        level = Some(protection(&config.enrolment));
        for (key, _) in config.keys()? {
            keys.push(json!({"key":key,"method":"touch-id","enrolled":true,"approvals":counts.remove(&key).unwrap_or(0)}));
        }
    }
    for (key, count) in counts {
        keys.push(json!({"key":key,"method":"touch-id","enrolled":false,"approvals":count}));
    }
    Ok(
        json!({"requirement":settings.map(|s|s.presence),"helper_found":found,
        "secure_enclave":probe.as_ref().map(|s|s.secure_enclave),"biometry":probe.map(|s|s.biometry),
        "keys":keys,"enrolment":level}),
    )
}

/// Read a bounded confirmation after flushing the prompt.
/// # Errors
/// Rejects a missing or different answer.
pub fn confirm_text(expected: &str, out: &mut impl Write) -> Result<()> {
    out.flush()?;
    let mut answer = String::new();
    let bytes = io::BufReader::new(io::stdin().lock().take(128)).read_line(&mut answer)?;
    ensure!(bytes > 0, "approval was not confirmed");
    ensure!(
        answer.trim_end() == expected,
        Refused("approval was not confirmed")
    );
    Ok(())
}
