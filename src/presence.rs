//! Operator enrolment and verification of approval proofs.
mod helper;
mod proof;
mod requirement;
pub(crate) use requirement::check_requirement;
pub use requirement::configure;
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
    #[serde(skip)]
    administrator: Option<Box<requirement::Administrator>>,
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

fn decode_keys(bytes: &[u8]) -> Result<Vec<(String, [u8; 65])>> {
    let data: Enrolment = serde_json::from_slice(bytes).context("invalid enrolment file")?;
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

impl Settings {
    pub(crate) fn touch(&self) -> bool {
        self.presence == Method::TouchId
    }

    /// Resolve operator paths relative to the configuration.
    /// # Errors
    /// Rejects unsafe locations or missing Touch ID settings.
    fn bind(&mut self, config: &Path, state: &Path) -> Result<()> {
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
        self.enrolment_path()
            .into_iter()
            .chain(self.key_file.as_deref())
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
        // A failed binding must not let a provider run with unchecked files.
        if self.enrolment_path().is_none()
            && self.administrator.as_ref().is_some_and(|a| a.configured)
        {
            return Err(crate::isolation::IsolationError::Sandbox(
                "cannot check approval files".into(),
            ));
        }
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

    pub(crate) fn enrolment_bytes(&self) -> Result<Vec<u8>> {
        check_requirement(Some(self))?;
        // At load only root could change the pin or its parent folders, so only
        // root could have added an ACL entry since. Repeat the descriptor checks
        // without starting /bin/ls for every stored proof.
        if let Some(admin) = &self.administrator
            && let Some(bytes) = admin.read_pin::<false>().map_err(|error| {
                crate::history::Refused::Policy(format!("Check pinned enrolment: {error:#}"))
            })?
        {
            return Ok(bytes);
        }
        let path = self
            .enrolment_path()
            .context("configure approval enrolment")?;
        ensure!(
            operator_file(path),
            "restore the enrolment file or enrol a key"
        );
        Ok(fs::read(path)?)
    }

    fn keys(&self) -> Result<Vec<(String, [u8; 65])>> {
        let bytes = self.enrolment_bytes()?;
        let result = decode_keys(&bytes);
        if !self.pinned() {
            return result;
        }
        result.map_err(|error| {
            crate::history::Refused::Policy(format!(
                "Check pinned enrolment {}: {error:#}",
                self.enrolment.display()
            ))
            .into()
        })
    }

    /// Create a key and return the public entry for the operator.
    /// # Errors
    /// Refuses automation, existing keys and unavailable hardware.
    pub fn enrol(&self) -> Result<Value> {
        self.require_operator()?;
        self.create_entry()
    }

    fn create_entry(&self) -> Result<Value> {
        check_requirement(Some(self))?;
        if self.pinned() {
            self.keys()?;
        }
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
        let created = if self.pinned() || self.enrolment.try_exists()? {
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
        let next = if created {
            "Run approval status"
        } else if self.pinned() {
            "Give this entry to the administrator to append to the enrolment keys"
        } else {
            "Append this entry to the enrolment keys by hand"
        };
        Ok(json!({"created":created,"key":fingerprint,"entry":entry,
            "enrolment":protection(&self.enrolment),"next":next}))
    }
}

/// Report available hardware and counts, including retired keys.
/// # Errors
/// Returns an error for unreadable history or an invalid enrolment.
pub fn status(settings: Option<&Settings>, database: &Path) -> Result<Value> {
    let path = Helper::locate(settings)?;
    let found = path.is_file();
    let admin = settings.and_then(|s| s.administrator.as_deref());
    let mut problem = admin.and_then(|a| a.problem.clone());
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
    if problem.is_none()
        && let Some(config) = settings
        && let Some(file) = config.enrolment_path()
        && (config.pinned() || file.try_exists()?)
    {
        let entries = match config.keys() {
            Ok(entries) => {
                level = Some(protection(file));
                entries
            }
            Err(error) if config.pinned() => {
                problem = Some(error.to_string());
                Vec::new()
            }
            Err(error) => return Err(error),
        };
        for (key, _) in entries {
            keys.push(json!({"key":key,"method":"touch-id","enrolled":true,"approvals":counts.remove(&key).unwrap_or(0)}));
        }
    }
    let enrolled = problem.is_none().then_some(false);
    for (key, count) in counts {
        keys.push(json!({"key":key,"method":"touch-id","enrolled":enrolled,"approvals":count}));
    }
    let probe = if problem.is_none() {
        Helper {
            path,
            key: None,
            timeout: std::time::Duration::from_secs(120),
        }
        .status()
        .ok()
    } else {
        None
    };
    let configured = settings.filter(|_| admin.is_none_or(|a| a.configured));
    let mut report = json!({"requirement":configured.map(|s|s.presence),"helper_found":found,
        "secure_enclave":probe.as_ref().map(|s|s.secure_enclave),"biometry":probe.map(|s|s.biometry),
        "keys":keys,"enrolment":level});
    if let Some(requirement) = admin {
        report["administrator_requirement"] = requirement.report(problem.as_deref());
    }
    Ok(report)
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
