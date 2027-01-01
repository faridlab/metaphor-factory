//! Reject suspect text. Diagnostics contain field names and positions only.
use std::net::{IpAddr, SocketAddr};

use crate::secret_scan::{ScanError, Scanner};
use anyhow::{Result, bail};

pub(super) fn secrets(field: &str, text: &str) -> Result<()> {
    if let Err(error) = Scanner::default().check(field, text) {
        match error {
            ScanError::Found { line, .. } => bail!("secret in {field} at line {line}"),
            ScanError::Key => bail!("secret check unavailable"),
        }
    }
    Ok(())
}

fn address(line: &str) -> bool {
    line.split(|c: char| !c.is_ascii_hexdigit() && !".:[]".contains(c))
        .any(|part| {
            let token = part.trim_matches('.');
            token.parse::<SocketAddr>().is_ok()
                || token.trim_matches(['[', ']']).parse::<IpAddr>().is_ok()
                || token
                    .split(':')
                    .any(|v| v.parse::<std::net::Ipv4Addr>().is_ok())
        })
}

fn phone(line: &str) -> bool {
    let mut digits = 0;
    for ch in line.chars() {
        if ch.is_numeric() {
            digits += 1;
            if digits >= 7 {
                return true;
            }
        } else if !ch.is_whitespace() && !"+()-./‐‑–".contains(ch) {
            digits = 0;
        }
    }
    false
}

fn kind(line: &str, words: &[String]) -> Option<&'static str> {
    let lower = line.to_lowercase();
    if words
        .iter()
        .any(|word| lower.contains(&word.to_lowercase()))
    {
        return Some("forbidden word");
    }
    if line.contains('@') {
        return Some("email");
    }
    if line.contains("//") || lower.contains("www.") {
        return Some("URL");
    }
    if address(line) {
        return Some("IP");
    }
    if line.contains('\\')
        || line.char_indices().any(|(i, c)| {
            c == '/'
                && line[..i]
                    .chars()
                    .next_back()
                    .is_none_or(|p| !p.is_alphanumeric() && !"-_.".contains(p))
        })
    {
        return Some("absolute path");
    }
    if phone(line) {
        return Some("phone");
    }
    None
}

pub(super) fn screen(field: &str, text: &str, words: &[String]) -> Result<()> {
    secrets(field, text)?;
    for (index, line) in text.lines().enumerate() {
        if let Some(reason) = kind(line, words) {
            bail!("{reason} in {field} at line {}", index + 1);
        }
    }
    Ok(())
}
