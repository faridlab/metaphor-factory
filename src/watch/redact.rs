//! Conservative text filtering for read-only log exports.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{Rule, Target};
use crate::gate_diagnostics::Redactor;
use crate::secret_scan::Scanner;
use crate::supervisor;

const SOURCE: usize = 16 * 1024;
const TOTAL: usize = 3 * SOURCE;

fn timestamp(line: &str) -> usize {
    let token = line.split_whitespace().next().unwrap_or_default();
    if !line.starts_with(token) {
        return 0;
    }
    let unix = token.split_once('.').map_or(token, |(start, _)| start);
    if matches!(unix.len(), 10 | 13)
        && token.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && token.matches('.').count() <= 1
    {
        return token.len();
    }
    let shape = b"0000-00-00T00:00:00";
    if line.len() >= shape.len()
        && line
            .bytes()
            .zip(shape)
            .all(|(b, &expected)| match expected {
                b'0' => b.is_ascii_digit(),
                b'T' => matches!(b, b'T' | b' '),
                _ => b == expected,
            })
    {
        return shape.len()
            + line[shape.len()..]
                .bytes()
                .take_while(|b| b.is_ascii_digit() || b".:+-Z".contains(b))
                .count();
    }
    0
}

// Catch numbers split across punctuation and spaces, including in JSON values.
fn numbers(mut text: &str) -> String {
    let mut result = String::new();
    while let Some(index) = text.find(|c: char| c.is_ascii_digit()) {
        result.push_str(&text[..index]);
        text = &text[index..];
        let run = text.trim_start_matches(|c: char| c.is_ascii_digit() || " ().-+".contains(c));
        let size = text.len() - run.len();
        let digits = &text[..size];
        if digits.bytes().filter(u8::is_ascii_digit).count() >= 7 {
            result.push_str("[number]");
            if digits.ends_with(' ') {
                result.push(' ');
            }
        } else {
            result.push_str(digits);
        }
        text = run;
    }
    result.push_str(text);
    result
}

fn address(word: &str) -> bool {
    word.split(|c: char| !c.is_ascii_digit() && c != '.')
        .any(|part| part.trim_matches('.').parse::<std::net::Ipv4Addr>().is_ok())
        || word
            .split(|c: char| !c.is_ascii_alphanumeric() && !"_.:".contains(c))
            .any(|part| {
                let part = part.trim_matches('.');
                part.parse::<std::net::Ipv6Addr>().is_ok()
                    || part.match_indices(':').any(|(index, _)| {
                        let suffix = &part[index + 1..];
                        suffix.parse::<std::net::Ipv6Addr>().is_ok()
                            && suffix.bytes().any(|b| b.is_ascii_digit())
                    })
            })
}

fn filter(line: &str, model: bool) -> String {
    let (prefix, body) = line.split_at(if model { 0 } else { timestamp(line) });
    let mut result = prefix.to_owned();
    let mut clean = String::new();
    for part in body.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        if word.contains('@')
            || address(word)
            || word.contains("~/")
            || ["Users", "home", "root"]
                .iter()
                .any(|s| word.contains(&format!("/{s}/")))
            || model && (word.contains("://") || word.to_ascii_lowercase().contains("www."))
        {
            clean.push_str("[redacted]");
        } else if let Some((base, _)) = word.split_once('?')
            && base.contains('/')
        {
            clean.push_str(base);
            clean.push_str("?[redacted]");
        } else {
            clean.push_str(word);
        }
        clean.push_str(&part[word.len()..]);
    }
    result.push_str(&numbers(&clean));
    result
}

pub(super) fn field(text: &str) -> String {
    filter(&Redactor::for_process().text(text), true).replace(['`', '@'], " ")
}

pub(super) fn excerpt(text: &str) -> String {
    let masked = Redactor::for_process().text(text);
    masked
        .lines()
        .map(|line| {
            let safe = filter(line, false);
            if Scanner::default().check("evidence", &safe).is_err()
                || line.chars().any(|c| c.is_control() && c != '\t')
            {
                "[withheld]".into()
            } else {
                safe
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn read(target: &Target, args: &[String], cancel: &AtomicBool) -> Option<String> {
    const KEY: &[u8] = b"PRIVATE KEY-----";
    let mut tail = Vec::new();
    let mut truncated = false;
    // A key header that falls out of the retained tail can leave unmarked
    // private key material. Refuse that export, including split markers.
    let mut scanned = 0;
    let status = supervisor::stream(
        target.reader(args).ok()?,
        Vec::new(),
        Duration::from_secs(30),
        cancel,
        |chunk| {
            tail.extend_from_slice(chunk);
            if tail[scanned..]
                .windows(KEY.len())
                .any(|w| w.eq_ignore_ascii_case(KEY))
            {
                return Err(supervisor::ExecutionError::OutputLimit);
            }
            if tail.len() > SOURCE {
                truncated = true;
                tail.drain(..tail.len() - SOURCE);
            }
            scanned = tail.len().saturating_sub(KEY.len());
            Ok(())
        },
    )
    .ok()?;
    if !status.success() {
        return None;
    }
    // Never expose a fragment whose field name may have been discarded.
    if truncated {
        let newline = tail.iter().position(|&b| b == b'\n')?;
        tail.drain(..=newline);
    }
    let raw = std::str::from_utf8(&tail).ok()?;
    let safe = excerpt(raw);
    (!safe.trim().is_empty()).then_some(safe)
}

pub(super) fn collect(
    target: &Target,
    saved: &BTreeMap<String, String>,
    rule: &Rule,
    cancel: &AtomicBool,
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut left = TOTAL.saturating_sub(saved.values().map(String::len).sum());
    let mut sources = BTreeMap::new();
    let mut missing = Vec::new();
    for (name, args) in &rule.evidence {
        if left == 0 || cancel.load(Ordering::Relaxed) {
            break;
        }
        if saved.contains_key(name) {
            continue;
        }
        if let Some(text) = read(target, args, cancel) {
            let start = text.ceil_char_boundary(text.len().saturating_sub(left.min(SOURCE)));
            let kept = &text[start..];
            left -= kept.len();
            sources.insert(name.clone(), kept.to_owned());
        } else {
            missing.push(name.clone());
        }
    }
    (sources, missing)
}
