//! Check text at the point where it becomes evidence or leaves the runner.
//! A finding owns only safe metadata. Never attach input text to an error.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::gate_diagnostics::provider_prefix;

#[derive(Debug, Error)]
pub enum ScanError {
    #[error("secret found in {file}:{line} (rule {rule}), fingerprint {fingerprint}")]
    Found {
        file: String,
        line: usize,
        rule: &'static str,
        fingerprint: String,
    },
    #[error("cannot securely fingerprint a secret")]
    Key,
}

impl ScanError {
    // A provider may already have received a credential in a previous review.
    pub(crate) fn incident(&self, artifacts: &Path, revision: &str) -> io::Result<()> {
        let Self::Found {
            file,
            line,
            rule,
            fingerprint,
        } = self
        else {
            return Ok(());
        };
        let report = serde_json::json!({
            "revision": revision, "file": file, "line": line, "rule": rule,
            "fingerprint": fingerprint, "exposure": "Possible disclosure during review",
            "steps": [
                "Revoke the credential at its issuer and check access since the review.",
                "Issue a replacement and update the services that use it.",
                "Remove the old value from all affected commits and evidence. Notify the provider and request deletion.",
                "Verify the old credential no longer works, then start a clean run."
            ]
        });
        let mut temp = tempfile::NamedTempFile::new_in(artifacts)?;
        serde_json::to_writer_pretty(&mut temp, &report).map_err(io::Error::other)?;
        temp.as_file().sync_all()?;
        temp.persist(artifacts.join("secret-incident.json"))
            .map_err(|error| error.error)?;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exception {
    pub(crate) fingerprint: String,
    reason: String,
    expires: String,
}

impl Exception {
    pub(crate) fn valid(&self) -> bool {
        self.fingerprint.len() == 64
            && self
                .fingerprint
                .bytes()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
            && !self.reason.trim().is_empty()
            && end_day(&self.expires).is_some()
    }

    fn active(&self, fingerprint: &str) -> bool {
        self.fingerprint == fingerprint
            && SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|now| {
                    end_day(&self.expires).is_some_and(|day| now.as_secs() / 86_400 <= day)
                })
    }
}

// Days since the Unix epoch, including the whole last UTC day of the exception.
pub(crate) fn end_day(date: &str) -> Option<u64> {
    let number = |part: &str, width| {
        (part.len() == width && part.bytes().all(|ch| ch.is_ascii_digit()))
            .then(|| part.parse::<u64>().ok())
            .flatten()
    };
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let year = number(year, 4)?;
    let month = usize::try_from(number(month, 2)?.checked_sub(1)?).ok()?;
    let day = number(day, 2)?;
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let february = 28 + u64::from(leap);
    let months = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if year < 1970 || day == 0 || day > *months.get(month)? {
        return None;
    }
    let leap_count = |y: u64| y / 4 - y / 100 + y / 400;
    Some(
        365 * (year - 1970) + leap_count(year - 1) - leap_count(1969)
            + months[..month].iter().sum::<u64>()
            + day
            - 1,
    )
}

pub(crate) fn source_path(path: &Path) -> bool {
    const SOURCE: &[&str] = &[
        "rs", "c", "h", "cc", "cpp", "cxx", "hpp", "cs", "go", "java", "kt", "kts", "scala",
        "swift", "m", "mm", "dart", "py", "pyi", "rb", "php", "pl", "lua", "ex", "exs", "erl",
        "hs", "ml", "fs", "clj", "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "vue",
        "svelte", "astro", "html", "css", "scss", "sass", "less", "sql", "sh", "bash", "zsh",
        "fish", "ps1", "r", "zig", "sol", "graphql", "proto",
    ];
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| {
            SOURCE
                .iter()
                .any(|item| extension.eq_ignore_ascii_case(item))
        })
}

/// Source names often describe the credentials their code handles. Always scan
/// file contents, even when the name is safe to include in provider context.
pub(crate) fn sensitive_path(path: &Path) -> bool {
    const WORDS: &[&str] = &[
        "secret",
        "credential",
        "password",
        "private_key",
        "private-key",
        "api_key",
        "api-key",
        "token",
    ];
    const RESERVED: &[&str] = &[
        ".git",
        ".gitignore",
        ".claude",
        "claude.md",
        "claude.local.md",
        "agents.md",
        ".mcp.json",
        ".ssh",
        ".aws",
        ".gnupg",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".docker",
        ".kube",
        ".git-credentials",
        "auth.json",
        ".auth",
        ".config",
        ".codex",
        ".claude.json",
        "id_rsa",
        "id_ed25519",
        "id_dsa",
        "id_ecdsa",
    ];
    let Some(raw) = path.to_str() else {
        return true;
    };
    if raw.chars().any(char::is_control) || Scanner::default().check("file name", raw).is_err() {
        return true;
    }
    let source = source_path(path);
    path.components().any(|part| {
        let std::path::Component::Normal(name) = part else {
            return true;
        };
        let name = name.to_string_lossy().to_ascii_lowercase();
        RESERVED.contains(&name.as_str())
            || name.starts_with(':')
            || name.starts_with(".env")
            || [
                ".pem",
                ".key",
                ".p12",
                ".pfx",
                ".jks",
                ".keystore",
                ".env",
                ".ppk",
                ".pk8",
            ]
            .iter()
            .any(|suffix| name.ends_with(suffix))
            || name.contains(".key.")
            || name.contains(".pem.")
            || (!source && WORDS.iter().any(|word| name.contains(word)))
    })
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Scanner<'a> {
    state: Option<&'a Path>,
    exceptions: &'a [Exception],
}

impl<'a> Scanner<'a> {
    pub(crate) fn new(state: &'a Path, exceptions: &'a [Exception]) -> Self {
        Self {
            state: Some(state),
            exceptions,
        }
    }

    pub(crate) fn check(self, file: &str, text: &str) -> Result<(), ScanError> {
        for (index, line) in text.lines().enumerate() {
            self.line(file, index + 1, line)?;
        }
        Ok(())
    }

    // Check the entire patch, including context, removed lines and hunk headers.
    pub(crate) fn patch(self, patch: &str) -> Result<(), ScanError> {
        let mut file = "patch";
        let mut positions = None;
        for (index, line) in patch.lines().enumerate() {
            if line.starts_with("diff --git ") {
                file = "patch";
                positions = None;
            }
            if line == "\\ No newline at end of file" {
                continue;
            }
            if let Some(ranges) = line.strip_prefix("@@ -") {
                positions = hunk_start(ranges);
            } else if let Some((old, new)) = &mut positions {
                let number = if line.starts_with('-') { *old } else { *new };
                *old = old.saturating_add(usize::from(!line.starts_with('+')));
                *new = new.saturating_add(usize::from(!line.starts_with('-')));
                self.line(
                    file,
                    number,
                    line.strip_prefix(['+', '-', ' ']).unwrap_or(line),
                )?;
                continue;
            }
            // Check a header before using its path in any subsequent message.
            self.line("patch", index + 1, line)?;
            if let Some(path) = line
                .strip_prefix("--- a/")
                .or_else(|| line.strip_prefix("+++ b/"))
                .or_else(|| line.strip_prefix("--- \"a/"))
                .or_else(|| line.strip_prefix("+++ \"b/"))
            {
                file = path.trim_end_matches(['\t', '"']);
            }
        }
        Ok(())
    }

    pub(crate) fn line(self, file: &str, line: usize, text: &str) -> Result<(), ScanError> {
        visit_matches(text, |rule, value| {
            let fingerprint = fingerprint(self.state, value).map_err(|_| ScanError::Key)?;
            // A private key header identifies a format shared by many unrelated keys.
            if rule != "private-key" && self.exceptions.iter().any(|item| item.active(&fingerprint))
            {
                return Ok(());
            }
            Err(ScanError::Found {
                file: if file.contains(value) {
                    "[redacted]".into()
                } else {
                    file.into()
                },
                line,
                rule,
                fingerprint,
            })
        })
    }
}

pub(crate) const KEY_BEGIN: &str = "-----begin ";
pub(crate) const KEY_END: &str = "-----end ";

// Both marker kinds use the same ASCII format name and trailing dashes.
pub(crate) fn last_key_marker(lower: &str, marker: &str) -> Option<usize> {
    lower.rmatch_indices(marker).find_map(|(start, _)| {
        let header = &lower[start + marker.len()..];
        let end = header.find(|ch: char| !ch.is_ascii_alphanumeric() && ch != ' ')?;
        (header[..end].ends_with("private key") && header[end..].starts_with("-----"))
            .then_some(start)
    })
}

// Pass raw values only to local consumers. Scan errors contain safe metadata.
pub(crate) fn visit_matches<'a, E>(
    text: &'a str,
    mut found: impl FnMut(&'static str, &'a str) -> Result<(), E>,
) -> Result<(), E> {
    let lower = text.to_ascii_lowercase();
    if last_key_marker(&lower, KEY_BEGIN).is_some() {
        found("private-key", text)?;
    }
    let authorization = lower.contains("authorization");
    let mut rest = lower.as_str();
    while let Some(start) = rest.find(token_char) {
        let next = &rest[start..];
        let end = next.find(|ch| !token_char(ch)).unwrap_or(next.len());
        let (word, tail) = next.split_at(end);
        rest = tail;
        let word = word.trim_start_matches(['-', '_']);
        let original = &text[text.len() - tail.len() - word.len()..];
        if let Some(prefix) = provider_prefix(word) {
            if word.len() >= prefix.len() + 12 {
                found("provider", &original[..word.len()])?;
            }
        } else if product_token(word) {
            found("product", &original[..word.len()])?;
        } else if word == "bearer" && tail.starts_with(char::is_whitespace) {
            let value = literal(original[word.len()..].trim_start());
            if value.len() >= 8
                && value.starts_with(token_char)
                && (authorization || !value.bytes().all(|ch| ch.is_ascii_alphabetic()))
            {
                found("bearer", value)?;
            }
        } else if let Some(value) = credential(word, &original[word.len()..]) {
            found("credential", value)?;
        }
    }
    Ok(())
}

pub(crate) fn hunk_start(ranges: &str) -> Option<(usize, usize)> {
    let (old, rest) = ranges.split_once(" +")?;
    let number = |part: &str| part.split([',', ' ']).next()?.parse().ok();
    Some((number(old)?, number(rest)?))
}

fn token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')
}

pub(crate) fn product_token(word: &str) -> bool {
    ["metaphor_", "reelay_", "etalase_", "serpa_", "product_"]
        .iter()
        .any(|prefix| {
            word.strip_prefix(prefix).is_some_and(|tail| {
                ["live_", "test_", "pat_", "token_", "key_"]
                    .iter()
                    .any(|kind| {
                        tail.strip_prefix(kind)
                            .is_some_and(|value| value.len() >= 12)
                    })
            })
        })
}

fn literal(text: &str) -> &str {
    text.split(|ch: char| {
        ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | '&' | ')' | '}' | ']')
    })
    .next()
    .unwrap_or_default()
}

fn credential<'a>(name: &str, tail: &'a str) -> Option<&'a str> {
    let tail = tail.strip_prefix(['"', '\'']).unwrap_or(tail).trim_start();
    let raw = tail.strip_prefix(['=', ':'])?.trim_start();
    let specific = name.ends_with("_token")
        || name.ends_with("api_key")
        || name.ends_with("apikey")
        || name.ends_with("_secret")
        || name.ends_with("_password")
        || name.ends_with("access_key");
    if !specific && !matches!(name, "token" | "secret" | "password" | "passwd") {
        return None;
    }
    let value = if let Some(quote @ ('"' | '\'')) = raw.chars().next() {
        raw[1..].split(quote).next()?
    } else if specific && raw.starts_with(token_char) && !tail.starts_with(": ") {
        let bare = literal(raw);
        if bare.contains("::") || bare.contains('(') {
            return None;
        }
        bare
    } else {
        return None;
    };
    // Names such as `password` are common in ordinary code and test data. Short values and
    // values made only of words are placeholders far more often than issued credentials.
    let issued = value.len() >= 8 && value.contains(|ch: char| ch.is_ascii_digit());
    (issued && !value.starts_with(['$', '<', '{', '['])).then_some(value)
}

fn key(state: Option<&Path>) -> io::Result<[u8; 32]> {
    let mut bytes = [0; 32];
    let Some(directory) = state else {
        // Standalone operations without a policy cannot grant exceptions.
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        return Ok(bytes);
    };
    let path = directory.join("secret-scan.key");
    if !path.try_exists()? {
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        match temp.persist_noclobber(&path) {
            Ok(_) => return Ok(bytes),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.error),
        }
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != 32 || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other("invalid fingerprint key"));
    }
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

// HMAC-SHA-256 with a fixed 32-byte key and SHA-256's 64-byte block size.
pub(crate) fn fingerprint(state: Option<&Path>, value: &str) -> io::Result<String> {
    let secret = key(state)?;
    let pad = |byte| {
        let mut block = [byte; 64];
        for (part, key_byte) in block.iter_mut().zip(secret) {
            *part ^= key_byte;
        }
        block
    };
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(value.as_bytes())
        .finalize();
    let digest = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    Ok(std::fmt::from_fn(|formatter| {
        for byte in &digest {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    })
    .to_string())
}

#[cfg(test)]
#[path = "secret_scan_tests.rs"]
mod tests;
