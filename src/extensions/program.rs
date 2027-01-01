//! Operator-installed programs. Only a name crosses the policy boundary.
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::registry::Registry;
use crate::secret_scan::Scanner;

mod protocol;
pub(crate) use protocol::{Finding, Problem, Status, Task};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Gate,
    Notification,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Program {
    pub(crate) name: String,
    command: PathBuf,
    kind: Kind,
    pub(crate) interface: u32,
    pub(crate) sha256: String,
    permissions: Vec<String>,
    timeout_ms: u64,
    output_bytes: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    name: String,
    #[serde(skip)]
    pub(crate) bound: Option<Box<Program>>,
}

impl Reference {
    pub(crate) fn valid(&self) -> bool {
        super::label(&self.name)
    }

    pub(crate) fn bind(&mut self, registry: &Registry, kind: Kind) -> bool {
        self.bound = registry
            .extensions
            .programs
            .iter()
            .find(|p| p.name == self.name && p.kind == kind)
            .cloned()
            .map(Box::new);
        self.bound.is_some()
    }

    pub(crate) fn deliver(&self, text: &str) -> bool {
        self.bound.as_ref().is_some_and(|program| {
            program
                .run(
                    Task::Notification(text),
                    Duration::from_secs(3),
                    &AtomicBool::new(false),
                )
                .is_ok_and(|reply| reply.status == Status::Passed)
        })
    }
}

fn permission(item: &str, kind: Kind) -> bool {
    match item {
        "checkout" => kind == Kind::Gate,
        "append_log" => kind == Kind::Notification,
        "output" | "loopback" | "network" => true,
        _ => item.strip_prefix("env:").is_some_and(|key| {
            key != "PATH"
                && key.len() <= 64
                && !crate::gate_environment::unsafe_key(key)
                && key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        }),
    }
}

impl Program {
    pub(super) fn valid(&self) -> bool {
        let mut seen = BTreeSet::new();
        super::label(&self.name)
            && super::pin(&self.sha256)
            && self.command.is_absolute()
            && self.command.to_str().is_some_and(|s| {
                !s.chars().any(char::is_control)
                    && Scanner::default().check("extension command", s).is_ok()
            })
            && (100..=300_000).contains(&self.timeout_ms)
            && (256..=65_536).contains(&self.output_bytes)
            && self.permissions.len() <= 16
            && self
                .permissions
                .iter()
                .all(|p| permission(p, self.kind) && seen.insert(p))
    }

    fn installed_digest(&self) -> Option<String> {
        use std::fmt::Write;
        if !super::operator_file(&self.command) {
            return None;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&self.command)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.mode() & 0o111 == 0 {
            return None;
        }
        let mut hash = Sha256::new();
        let mut buffer = [0; 8192];
        let mut remaining = 128 * 1024 * 1024_usize;
        loop {
            let count = file.read(&mut buffer).ok()?;
            if count == 0 {
                break;
            }
            remaining = remaining.checked_sub(count)?;
            hash.update(&buffer[..count]);
        }
        let mut result = String::with_capacity(64);
        for byte in hash.finalize() {
            write!(result, "{byte:02x}").ok()?;
        }
        Some(result)
    }

    pub(crate) fn reusable(&self) -> bool {
        self.permissions
            .iter()
            .all(|p| matches!(p.as_str(), "checkout" | "output"))
    }

    pub(crate) fn pinned(&self) -> bool {
        self.installed_digest().as_ref() == Some(&self.sha256)
    }

    pub(crate) fn plan(&self) -> Value {
        json!({"name":self.name,"kind":self.kind,"interface":self.interface,"sha256":self.sha256,
            "permissions":self.permissions,"timeout_ms":self.timeout_ms,"output_bytes":self.output_bytes})
    }
}

impl Registry {
    /// Report registration pins without starting any program.
    #[must_use]
    pub fn extension_list(&self) -> Vec<Value> {
        self.extensions
            .programs
            .iter()
            .map(|program| {
                let mut item = program.plan();
                item["digest"] = match program.installed_digest() {
                    Some(actual) if actual == program.sha256 => "verified",
                    Some(_) => "changed",
                    None => "unavailable",
                }
                .into();
                item
            })
            .collect()
    }

    /// Exercise a registered program without sharing project data.
    ///
    /// # Errors
    /// Rejects missing programs and any failed protocol case.
    pub fn check_extension(&self, name: &str) -> anyhow::Result<()> {
        let program = self
            .extensions
            .programs
            .iter()
            .find(|p| p.name == name)
            .ok_or_else(|| anyhow::anyhow!("unknown extension"))?;
        program.check()?;
        Ok(())
    }
}
