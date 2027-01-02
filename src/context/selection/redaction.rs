use std::borrow::Cow;
use std::collections::BTreeSet;

use crate::secret_scan::{KEY_BEGIN, KEY_END, Scanner, last_key_marker, visit_matches};

const MARKER: &str =
    "[line withheld by Factory as a possible secret; leave the original line as it is]";

pub(super) struct Text<'a> {
    pub(super) body: Cow<'a, str>,
    pub(super) withheld_lines: Vec<usize>,
}

pub(super) fn withhold(text: &str) -> Option<Text<'_>> {
    let mut key_open = false;
    let mut has_key_header = false;
    let mut hits = Vec::new();
    let mut values = BTreeSet::new();
    for line in text.lines() {
        let mut hit = false;
        let mut key_header = false;
        visit_matches(line, |rule, value| {
            hit = true;
            if rule == "private-key" {
                key_header = true;
            } else if may_continue(line) {
                return Err(());
            } else {
                values.insert(value);
            }
            Ok(())
        })
        .ok()?;
        has_key_header |= key_header;
        let in_key = key_open || key_header;
        if in_key {
            let lower = line.to_ascii_lowercase();
            key_open = last_key_marker(&lower, KEY_END).is_none_or(|end| {
                last_key_marker(&lower, KEY_BEGIN).is_some_and(|begin| begin > end)
            });
        }
        hits.push(hit || in_key);
    }
    if key_open {
        return None;
    }

    let mut body = String::with_capacity(text.len());
    let mut withheld_lines = Vec::new();
    for (index, (line, hit)) in text.split_inclusive('\n').zip(hits).enumerate() {
        if hit || values.iter().copied().any(|value| line.contains(value)) {
            withheld_lines.push(index + 1);
            body.push_str(MARKER);
            if line.ends_with("\r\n") {
                body.push_str("\r\n");
            } else if line.ends_with('\n') {
                body.push('\n');
            }
        } else if has_key_header && has_base64_run(line) {
            return None;
        } else {
            body.push_str(line);
        }
    }
    Scanner::default().check("context", &body).ok()?;
    Some(Text {
        body: Cow::Owned(body),
        withheld_lines,
    })
}

fn may_continue(line: &str) -> bool {
    line.trim_end().ends_with(['\\', '+'])
        || ['"', '\'']
            .into_iter()
            .any(|quote| !line.matches(quote).count().is_multiple_of(2))
}

fn has_base64_run(line: &str) -> bool {
    line.split(|ch: char| !ch.is_ascii_alphanumeric() && !matches!(ch, '+' | '/' | '='))
        .any(|run| {
            let bytes = run.as_bytes();
            bytes.len() >= 40
                && bytes.iter().any(u8::is_ascii_uppercase)
                && bytes.iter().any(u8::is_ascii_lowercase)
                && bytes.iter().any(u8::is_ascii_digit)
        })
}
