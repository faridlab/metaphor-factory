//! Read the mapping and inline collection syntax emitted by pnpm.
//! Reject the whole file if any line or value cannot be consumed in full.

use std::iter::Peekable;

use serde_json::{Map, Value};

const MAX_DEPTH: usize = 32;
const MAX_ENTRIES: usize = 100_000;

pub(super) fn parse(text: &str) -> Option<Value> {
    if text.lines().any(|line| {
        line.chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{feff}' | '\u{2028}' | '\u{2029}'))
    }) {
        return None;
    }
    let mut lines = text
        .lines()
        .filter_map(|line| {
            let body = line.trim_start_matches(' ');
            (!body.is_empty() && !body.starts_with('#')).then_some((line.len() - body.len(), body))
        })
        .peekable();
    let mut remaining = MAX_ENTRIES;
    block(&mut lines, 0, &mut remaining)
}

fn block<'a>(
    lines: &mut Peekable<impl Iterator<Item = (usize, &'a str)>>,
    depth: usize,
    remaining: &mut usize,
) -> Option<Value> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let mut map = Map::new();
    while let Some(&(indent, body)) = lines.peek() {
        if indent < depth * 2 {
            break;
        }
        if indent != depth * 2 {
            return None;
        }
        lines.next()?;
        *remaining = remaining.checked_sub(1)?;
        let mut line = Line { rest: body };
        let key = line.key()?;
        let value = if line.rest.is_empty() || line.rest.starts_with('#') {
            block(lines, depth + 1, remaining)?
        } else {
            let value = line.value(depth + 1, remaining, false)?;
            let tail = line.rest.trim_start_matches(' ');
            let comment = line.rest.starts_with(' ') && tail.starts_with('#');
            if !(tail.is_empty() || comment) {
                return None;
            }
            value
        };
        if map.insert(key, value).is_some() {
            return None;
        }
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

// A cursor never crosses a line, even inside quotes or flow collections.
struct Line<'a> {
    rest: &'a str,
}

impl<'a> Line<'a> {
    fn key(&mut self) -> Option<String> {
        let key = if self.rest.starts_with('\'') {
            self.quoted()?
        } else {
            self.plain(true)?.to_owned()
        };
        self.rest = self.rest.trim_start_matches(' ').strip_prefix(':')?;
        if key.is_empty() || key == "<<" || !(self.rest.is_empty() || self.rest.starts_with(' ')) {
            return None;
        }
        self.rest = self.rest.trim_start_matches(' ');
        Some(key)
    }

    fn quoted(&mut self) -> Option<String> {
        self.rest = self.rest.strip_prefix('\'')?;
        let mut result = String::new();
        loop {
            let (part, rest) = self.rest.split_once('\'')?;
            result.push_str(part);
            self.rest = rest;
            let Some(more) = rest.strip_prefix('\'') else {
                return Some(result);
            };
            result.push('\'');
            self.rest = more;
        }
    }

    fn plain(&mut self, flow: bool) -> Option<&'a str> {
        let text = self.rest;
        if ",[]{}#&*!|>'\"%@`".contains(text.chars().next()?)
            || matches!(text, "-" | "?" | "---" | "...")
            || ["- ", "? ", "--- ", "... "]
                .iter()
                .any(|prefix| text.starts_with(*prefix))
        {
            return None;
        }
        // A colon inside a URL or link: path belongs to the scalar. A hash
        // starts a comment only after whitespace.
        let mut end = text.len();
        for (i, ch) in text.char_indices() {
            if (ch == ':' && (i + 1 == text.len() || text[i..].starts_with(": ")))
                || (ch == '#' && text[..i].ends_with(' '))
                || (flow && ",[]{}".contains(ch))
            {
                end = i;
                break;
            }
        }
        let plain = text[..end].trim_end_matches(' ');
        self.rest = &text[plain.len()..];
        (!plain.is_empty()).then_some(plain)
    }

    fn value(&mut self, depth: usize, remaining: &mut usize, flow: bool) -> Option<Value> {
        match self.rest.chars().next()? {
            '{' | '[' => self.collection(depth, remaining),
            '\'' => self.quoted().map(Value::String),
            _ => {
                let word = self.plain(flow)?;
                Some(match word {
                    "true" | "True" | "TRUE" => Value::Bool(true),
                    "false" | "False" | "FALSE" => Value::Bool(false),
                    "null" | "Null" | "NULL" | "~" => Value::Null,
                    _ if word.starts_with(|ch: char| ch.is_ascii_digit() || ch == '-') => word
                        .parse()
                        .map_or_else(|_| Value::String(word.to_owned()), Value::Number),
                    _ => Value::String(word.to_owned()),
                })
            }
        }
    }

    fn collection(&mut self, depth: usize, remaining: &mut usize) -> Option<Value> {
        if depth >= MAX_DEPTH {
            return None;
        }
        let mapping = self.rest.starts_with('{');
        let close = if mapping { '}' } else { ']' };
        let mut map = Map::new();
        let mut list = Vec::new();
        self.rest = self.rest[1..].trim_start_matches(' ');
        if !self.rest.starts_with(close) {
            loop {
                *remaining = remaining.checked_sub(1)?;
                let key = if mapping { Some(self.key()?) } else { None };
                let value = self.value(depth + 1, remaining, true)?;
                if let Some(key) = key {
                    if map.insert(key, value).is_some() {
                        return None;
                    }
                } else {
                    list.push(value);
                }
                self.rest = self.rest.trim_start_matches(' ');
                if self.rest.starts_with(close) {
                    break;
                }
                self.rest = self.rest.strip_prefix(',')?.trim_start_matches(' ');
            }
        }
        self.rest = self.rest.strip_prefix(close)?;
        Some(if mapping {
            Value::Object(map)
        } else {
            Value::Array(list)
        })
    }
}
