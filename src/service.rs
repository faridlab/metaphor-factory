//! Local service discovery and private, instance-specific requests.
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{prompts::digest, store::SCHEMA_VERSION};

mod file;
pub use file::{System, start_file};

const LOCK: &str = "service.lock";
const RECORD: &str = "service.json";
const STOP: &str = "service.stop";
const SIGN_IN: &str = "service.sign-in";
const LIMIT: u64 = 8192;
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

/// Generate an independent 256-bit secret.
///
/// # Errors
/// Returns an error if the system random source is unavailable.
pub fn secret() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(digest(&bytes))
}

fn identifier(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The length is public. Compare all bytes of equal-length secrets.
#[must_use]
pub fn matches_secret(expected: &str, value: &str) -> bool {
    if expected.len() != value.len() {
        return false;
    }
    let mut difference = 0;
    for (left, right) in expected.bytes().zip(value.bytes()) {
        difference |= std::hint::black_box(left ^ right);
    }
    difference == 0
}

fn prepare(state: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state)
}

fn write(state: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut temp = NamedTempFile::new_in(state)?;
    temp.write_all(bytes)?;
    temp.persist(state.join(name))?;
    Ok(())
}

fn open(path: &Path) -> Result<Option<File>> {
    use nix::libc;
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= LIMIT,
        "invalid service file"
    );
    Ok(Some(file))
}

fn read(file: &File) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        u64::try_from(bytes.len())? <= LIMIT,
        "oversized service file"
    );
    Ok(bytes)
}

fn remove(state: &Path, name: &str) -> io::Result<()> {
    match fs::remove_file(state.join(name)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn acquire(file: &File) -> Result<bool> {
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) => {
                if start.elapsed() >= Duration::from_secs(1) {
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Check the kernel lease even when a crash left a record behind.
///
/// # Errors
/// Returns an error if the lock cannot be inspected.
pub fn running(state: &Path) -> Result<bool> {
    let Some(file) = open(&state.join(LOCK))? else {
        return Ok(false);
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(e) => Err(e.into()),
    }
}

#[derive(Serialize, Deserialize)]
pub struct Record {
    format: u8,
    pub instance: String,
    pub port: u16,
    pub prefix: String,
    pub version: String,
    schema_version: u32,
    pub started_at: u64,
    pid: u32,
}

#[derive(Serialize, Deserialize)]
struct SignIn {
    instance: String,
    digest: String,
    expires_at: u64,
}

impl Record {
    /// Return a published record only while a process holds the lease.
    ///
    /// # Errors
    /// Returns an error for an unreadable or invalid record.
    pub fn current(state: &Path) -> Result<Option<Self>> {
        if !running(state)? {
            return Ok(None);
        }
        let Some(file) = open(&state.join(RECORD))? else {
            return Ok(None);
        };
        let record: Self = serde_json::from_slice(&read(&file)?)?;
        ensure!(
            record.format == 1
                && identifier(&record.instance)
                && record
                    .prefix
                    .strip_prefix("/console-")
                    .is_some_and(identifier)
                && record
                    .version
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".+-".contains(&c)),
            "invalid service record"
        );
        Ok(Some(record))
    }

    #[must_use]
    pub fn restart_needed(&self) -> bool {
        self.version != VERSION || self.schema_version != SCHEMA_VERSION
    }

    // A short lock on the published record also serializes replacement by a
    // CLI process with consumption by the server. Never lock the database.
    fn request(&self, state: &Path, name: &str, bytes: &[u8]) -> Result<()> {
        let file = open(&state.join(RECORD))?.ok_or_else(|| anyhow::anyhow!("service ended"))?;
        ensure!(
            acquire(&file)?
                && Self::current(state)?.is_some_and(|record| record.instance == self.instance),
            "service changed, check service status"
        );
        write(state, name, bytes)
    }

    /// Replace the unused sign-in and return its token.
    ///
    /// # Errors
    /// Returns an error if the request cannot be published.
    pub fn token(&self, state: &Path) -> Result<String> {
        let token = secret()?;
        let sign_in = SignIn {
            instance: self.instance.clone(),
            digest: digest(token.as_bytes()),
            expires_at: now()? + 600,
        };
        self.request(state, SIGN_IN, &serde_json::to_vec(&sign_in)?)?;
        Ok(token)
    }

    /// Ask only this instance to stop.
    ///
    /// # Errors
    /// Returns an error if the request cannot be published.
    pub fn stop(&self, state: &Path) -> Result<()> {
        self.request(state, STOP, self.instance.as_bytes())
    }
}

pub struct Lease {
    state: PathBuf,
    instance: String,
    exchange: Mutex<()>,
    _lock: File,
}

impl Lease {
    /// Claim a stable inode and discard requests from a previous lifetime.
    ///
    /// # Errors
    /// Returns an error if the private files cannot be prepared.
    pub fn claim(state: &Path, instance: String) -> Result<Option<Self>> {
        ensure!(identifier(&instance), "invalid service instance");
        prepare(state)?;
        let path = state.join(LOCK);
        if !path.try_exists()? {
            // Never replace the inode that another process might have locked.
            if let Err(e) = NamedTempFile::new_in(state)?.persist_noclobber(&path)
                && e.error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
        }
        let lock = open(&path)?.ok_or_else(|| anyhow::anyhow!("missing service lock"))?;
        if !acquire(&lock)? {
            return Ok(None);
        }
        let lease = Self {
            state: state.to_owned(),
            instance,
            exchange: Mutex::new(()),
            _lock: lock,
        };
        lease.clear()?;
        Ok(Some(lease))
    }

    fn clear(&self) -> io::Result<()> {
        for name in [RECORD, STOP, SIGN_IN] {
            remove(&self.state, name)?;
        }
        Ok(())
    }

    /// Publish readiness after binding the listener.
    ///
    /// # Errors
    /// Returns an error if the record cannot be published.
    pub fn publish(&self, port: u16, prefix: String) -> Result<Record> {
        let record = Record {
            format: 1,
            instance: self.instance.clone(),
            port,
            prefix,
            version: VERSION.into(),
            schema_version: SCHEMA_VERSION,
            started_at: now()?,
            pid: std::process::id(),
        };
        write(&self.state, RECORD, &serde_json::to_vec(&record)?)?;
        Ok(record)
    }

    #[must_use]
    pub fn stopping(&self) -> bool {
        open(&self.state.join(STOP))
            .ok()
            .flatten()
            .and_then(|file| read(&file).ok())
            .is_some_and(|bytes| bytes == self.instance.as_bytes())
    }

    /// Consume a current sign-in once, before allowing a session.
    ///
    /// # Errors
    /// Refuse unreadable, malformed or unremovable sign-ins.
    pub fn exchange(&self, token: &str) -> Result<bool> {
        let _guard = self
            .exchange
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(record) = open(&self.state.join(RECORD))? else {
            return Ok(false);
        };
        if !acquire(&record)? {
            return Ok(false);
        }
        let path = self.state.join(SIGN_IN);
        let Some(file) = open(&path)? else {
            return Ok(false);
        };
        let sign_in: SignIn = serde_json::from_slice(&read(&file)?)?;
        let valid = matches_secret(&sign_in.instance, &self.instance)
            & (now()? < sign_in.expires_at)
            & matches_secret(&sign_in.digest, &digest(token.as_bytes()));
        if valid {
            fs::remove_file(path)?;
        }
        Ok(valid)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // Finish any in-flight link or stop publication before cleanup.
        let record = open(&self.state.join(RECORD)).ok().flatten();
        if let Some(file) = &record {
            let _ = acquire(file);
        }
        let _ = self.clear();
    }
}

/// Create a private log for a detached child.
///
/// # Errors
/// Returns an error if the log cannot be created.
pub fn log(state: &Path) -> Result<NamedTempFile> {
    prepare(state)?;
    Ok(NamedTempFile::new_in(state)?)
}

/// Only return short diagnostics that pass the console text filter.
#[must_use]
pub fn last_lines(file: &File) -> String {
    read(file)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| {
            let mut lines = text
                .lines()
                .rev()
                .take(5)
                .map(|line| {
                    crate::commands::console_text(line).unwrap_or_else(|| "[withheld]".into())
                })
                .collect::<Vec<_>>();
            lines.reverse();
            lines.join("\n")
        })
        .unwrap_or_default()
}
