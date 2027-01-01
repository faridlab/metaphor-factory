use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, ensure};
use serde::Deserialize;

use super::{Event, Frame, Source, digest};
use crate::extensions::{operator_file, outside_git};
use crate::secret_scan::{Scanner, sensitive_path};

const LIMIT: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Raw {
    source: String,
    service: String,
    version: String,
    time: i64,
    error_type: String,
    message: String,
    #[serde(default)]
    frames: Vec<Frame>,
    count: Option<u32>,
}

fn identifier(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && Scanner::default().check("identifier", value).is_ok()
}

fn version(value: &str) -> bool {
    let mut parts = value.strip_prefix('v').unwrap_or(value).split('.');
    (matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()))
        || (parts.clone().count() == 3
            && parts.all(|s| (1..=6).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())))
}

// No words from the message may reach the output outside this small vocabulary.
fn shape(message: &str) -> String {
    let scanner = Scanner::default();
    if scanner.check("message", message).is_err() {
        return "[withheld]".into();
    }
    let mut parts = Vec::new();
    let mut quote = None;
    for token in message.split_whitespace() {
        let quoted = quote.is_some() || token.contains(['\'', '"', '`']);
        for c in token.chars().filter(|&c| matches!(c, '\'' | '"' | '`')) {
            if quote == Some(c) {
                quote = None;
            } else if quote.is_none() {
                quote = Some(c);
            }
        }
        let word = token.to_ascii_lowercase();
        let part = match word.as_str() {
            "failed" | "invalid" | "missing" | "timeout" | "connection" | "refused" | "denied"
            | "not" | "found" | "read" | "write" | "null" | "unexpected" | "unavailable"
            | "expired" | "closed" | "overflow" | "duplicate" | "request" | "response"
                if !quoted =>
            {
                word
            }
            _ => "<value>".into(),
        };
        if part != "<value>" || parts.last() != Some(&part) {
            parts.push(part);
        }
        if parts.len() == 32 {
            break;
        }
    }
    let result = parts.join(" ");
    if scanner.check("shape", &result).is_err() {
        "[withheld]".into()
    } else {
        result
    }
}

fn location(frame: &Frame) -> bool {
    let name = &frame.file;
    frame.line > 0
        && name.len() <= 240
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
        && !name
            .split('/')
            .any(|p| matches!(p, "" | "." | ".." | "home" | "Users"))
        && !sensitive_path(Path::new(name))
}

impl Source {
    /// Only the operator file can authorize a source and its fixed arguments.
    #[must_use]
    pub fn valid(&self, config: &Path, name: &str) -> bool {
        operator_file(config)
            && identifier(name)
            && identifier(&self.service)
            && identifier(&self.tracker)
            && !self.error_types.is_empty()
            && self.error_types.iter().all(|kind| identifier(kind))
            && self.repository.is_absolute()
            && self.repository.join(".git").exists()
            && self.last_good.as_deref().is_none_or(version)
            && match (&self.folder, &self.command) {
                (Some(dir), None) => dir.is_absolute() && dir.is_dir() && outside_git(dir),
                (None, Some(argv)) => {
                    argv.first().is_some_and(|exe| {
                        Path::new(exe).is_absolute() && operator_file(Path::new(exe))
                    }) && argv.iter().all(|arg| {
                        !arg.chars().any(char::is_control)
                            && Scanner::default().check("argument", arg).is_ok()
                    })
                }
                _ => false,
            }
    }

    fn clean(&self, name: &str, mut raw: Raw) -> Option<Event> {
        let count = raw.count.unwrap_or(1);
        if raw.source != name
            || raw.service != self.service
            || !self.error_types.contains(&raw.error_type)
            || !version(&raw.version)
            || !(1..=253_402_300_799).contains(&raw.time)
            || count == 0
            || raw.message.trim().is_empty()
            || raw.message.len() > 16_384
        {
            return None;
        }
        raw.frames.retain(location);
        Some(Event {
            service: raw.service,
            error_type: raw.error_type,
            shape: shape(&raw.message),
            frames: raw.frames,
            version: raw.version,
            time: raw.time,
            count,
        })
    }

    pub(super) fn read(&self, name: &str) -> Result<Batch> {
        let tree = crate::git::text(
            &self.repository,
            &[
                "--no-replace-objects",
                "ls-tree",
                "-rz",
                "--name-only",
                "HEAD",
            ],
        )?;
        let files = tree.split_terminator('\0').collect::<BTreeSet<_>>();
        let mut batch = Batch::default();
        let mut seen = BTreeMap::<String, u32>::new();
        let mut accept = |input: Option<Raw>, origin: &[u8]| -> Result<()> {
            if let Some(mut event) = input.and_then(|raw| self.clean(name, raw)) {
                // Replaying the same export after a checkout change must still
                // match its receipt, even when a frame file has been removed.
                let key = digest(&(name, origin, &event))?;
                event
                    .frames
                    .retain(|frame| files.contains(frame.file.as_str()));
                event.frames.truncate(3);
                let ordinal = seen.entry(key.clone()).or_default();
                *ordinal += 1;
                batch.events.push((format!("{key}-{ordinal}"), event));
            } else {
                batch.rejected += 1;
            }
            Ok(())
        };
        if let Some(dir) = &self.folder {
            let mut left = LIMIT;
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.extension().is_none_or(|s| s != "jsonl") {
                    continue;
                }
                ensure!(operator_file(&path), "unapproved fault file");
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                    .open(&path)?;
                let meta = file.metadata()?;
                ensure!(meta.is_file() && meta.nlink() == 1, "unapproved fault file");
                let bytes = bounded(file, left)?;
                left -= bytes.len();
                for line in bytes.split_inclusive(|b| *b == b'\n') {
                    accept(
                        serde_json::from_slice(line).ok(),
                        path.as_os_str().as_encoded_bytes(),
                    )?;
                }
            }
        } else if let Some([exe, args @ ..]) = self.command.as_deref() {
            let mut command = Command::new(exe);
            command.args(args).env_clear().current_dir("/");
            let output = crate::supervisor::capture(
                command,
                Duration::from_secs(30),
                &AtomicBool::new(false),
            )
            .map_err(|_| anyhow::anyhow!("cannot read fault command output"))?;
            ensure!(output.status.success(), "fault command failed");
            let records: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)
                .map_err(|_| anyhow::anyhow!("invalid fault command output"))?;
            for value in records {
                accept(serde_json::from_value(value).ok(), b"command")?;
            }
        }
        Ok(batch)
    }
}

fn bounded(input: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take(u64::try_from(limit)? + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "fault batch too large");
    Ok(bytes)
}

#[derive(Default)]
pub(super) struct Batch {
    pub(super) events: Vec<(String, Event)>,
    pub(super) rejected: usize,
}
