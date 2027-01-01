//! Read a small subset of DDL. Never interpret the body of a string as SQL.
use std::collections::BTreeSet;
use std::path::Path;

use super::{ReportedFinding, Severity, finding};

struct Token {
    word: String,
    line: u32,
}

fn quoted(text: &str, quote: u8, escape: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            if bytes.get(i + 1) != Some(&quote) {
                return Some(i + 1);
            }
            i += 1;
        } else if bytes[i] == b'\\' && escape {
            i += 1;
        }
        i += 1;
    }
    None
}

fn comment(text: &str) -> Option<usize> {
    let mut depth = 1;
    let mut i = 2;
    while i < text.len() {
        let tail = &text.as_bytes()[i..];
        if tail.starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if tail.starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return Some(i);
            }
        } else {
            i += 1;
        }
    }
    None
}

// Return the number of bytes consumed, and None for trivia.
fn next(text: &str) -> Option<(usize, Option<String>)> {
    if text.starts_with("--") {
        return Some((text.find(['\r', '\n']).unwrap_or(text.len()), None));
    }
    if text.starts_with("/*") {
        return Some((comment(text)?, None));
    }
    if text.starts_with("e'") || text.starts_with("E'") {
        return Some((1 + quoted(&text[1..], b'\'', true)?, Some("?".into())));
    }
    let first = text.as_bytes()[0];
    if first == b'$' {
        let tag = text[1..]
            .find(|c: char| !c.is_alphanumeric() && c != '_')
            .map(|n| n + 1);
        if let Some(end) = tag
            && text.as_bytes()[end] == b'$'
        {
            let delimiter = &text[..=end];
            let size = delimiter.len();
            return Some((
                size * 2 + text[size..].find(delimiter)?,
                Some("$body".into()),
            ));
        }
    }
    let len = match first {
        b'\'' => return Some((quoted(text, first, false)?, Some("?".into()))),
        b'"' | b'`' => {
            let size = quoted(text, first, false)?;
            return Some((size, Some(text[..size].to_owned())));
        }
        b'[' => {
            let size = text.find(']')? + 1;
            return Some((size, Some(text[..size].to_owned())));
        }
        b if b.is_ascii_whitespace() => return Some((1, None)),
        b if b.is_ascii_alphanumeric() || b == b'_' => text
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
            .count(),
        _ => text.chars().next()?.len_utf8(),
    };
    Some((len, Some(text[..len].to_ascii_lowercase())))
}

struct Reader<'a> {
    path: &'a Path,
    findings: &'a mut Vec<ReportedFinding>,
    created: Vec<(String, u32)>,
    secured: BTreeSet<String>,
}

impl Reader<'_> {
    fn report(&mut self, line: u32, message: &str) {
        let severity = if self.path.to_string_lossy().ends_with(".down.sql") {
            Severity::Nit
        } else {
            Severity::Major
        };
        self.findings
            .push(finding(self.path, line, message, severity));
    }

    fn unknown(&mut self, line: u32) {
        self.report(line, "SQL effects unknown. Review this statement manually");
    }

    fn statement(&mut self, tokens: &[Token]) {
        let Some(first) = tokens.first() else { return };
        let line = first.line;
        let words: Vec<_> = tokens.iter().map(|t| t.word.as_str()).collect();
        match words.as_slice() {
            ["drop", "table", ..] => self.report(line, "Migration may drop a table"),
            ["truncate", ..] => self.report(line, "Migration may truncate a table"),
            ["cluster", ..] => self.report(line, "Possible table rewrite"),
            ["vacuum", rest @ ..] if rest.contains(&"full") => {
                self.report(line, "Possible table rewrite");
            }
            ["create", "table", rest @ ..]
            | [
                "create",
                "unlogged" | "temp" | "temporary",
                "table",
                rest @ ..,
            ] => {
                let rest = rest.strip_prefix(&["if", "not", "exists"]).unwrap_or(rest);
                let Some((name, body)) = table(rest) else {
                    self.unknown(line);
                    return;
                };
                self.secured.remove(&name);
                self.created.push((name, line));
                if body.first() != Some(&"(") || body.last() != Some(&")") {
                    self.unknown(line);
                } else {
                    self.columns(tokens, &body[1..body.len() - 1], true);
                }
            }
            ["alter", "table", rest @ ..] => {
                let rest = rest.strip_prefix(&["if", "exists"]).unwrap_or(rest);
                let Some((name, actions)) = table(rest.strip_prefix(&["only"]).unwrap_or(rest))
                else {
                    self.unknown(line);
                    return;
                };
                if actions == ["enable", "row", "level", "security"] {
                    self.secured.insert(name);
                } else {
                    if actions == ["disable", "row", "level", "security"] {
                        self.secured.remove(&name);
                    }
                    self.columns(tokens, actions, false);
                }
            }
            ["begin" | "commit" | "rollback"] => {}
            _ => self.unknown(line),
        }
    }

    fn columns(&mut self, tokens: &[Token], actions: &[&str], creating: bool) {
        let mut depth = 0_i32;
        let mut start = 0;
        for (end, word) in actions.iter().copied().chain([","]).enumerate() {
            match word {
                "(" => depth += 1,
                ")" => depth -= 1,
                "," if depth == 0 => {
                    let offset = tokens.len() - actions.len() - usize::from(creating) + start;
                    let line = tokens.get(offset).unwrap_or(&tokens[0]).line;
                    let action = &actions[start..end];
                    if let Some(index) = action.windows(2).position(|w| w == ["not", "null"])
                        && !action.contains(&"default")
                    {
                        self.report(tokens[offset + index].line, "NOT NULL without a default");
                    }
                    if creating {
                        if action.len() < 2 {
                            self.unknown(line);
                        }
                        start = end + 1;
                        continue;
                    }
                    match action {
                        ["drop", "constraint", ..] => self.unknown(line),
                        ["drop", ..] => self.report(line, "Migration may drop a column"),
                        ["alter", ..] if action.contains(&"type") => {
                            self.report(line, "Column type change may require a table rewrite");
                        }
                        ["set", "tablespace" | "logged" | "unlogged" | "access", ..] => {
                            self.report(line, "Possible table rewrite");
                        }
                        ["alter" | "add", ..]
                            if action.ends_with(&["not", "null"])
                                && !action.contains(&"default") => {}
                        ["add", ..] if action.contains(&"default") => {
                            self.report(line, "Default may cause a table rewrite");
                        }
                        ["add", "column", _, _] | ["add", _, _] => {}
                        _ => self.unknown(line),
                    }
                    start = end + 1;
                }
                _ => {}
            }
        }
        if depth != 0 {
            self.unknown(tokens[0].line);
        }
    }
}

fn table<'a>(tokens: &'a [&'a str]) -> Option<(String, &'a [&'a str])> {
    match tokens {
        [schema, ".", name, rest @ ..] => Some((format!("{schema}.{name}"), rest)),
        [name, rest @ ..] => Some(((*name).to_owned(), rest)),
        [] => None,
    }
}

pub(super) fn inspect(
    path: &Path,
    mut text: &str,
    require_rls: bool,
    findings: &mut Vec<ReportedFinding>,
) {
    let mut reader = Reader {
        path,
        findings,
        created: Vec::new(),
        secured: BTreeSet::new(),
    };
    let mut line = 1;
    let mut statement = Vec::new();
    while !text.is_empty() {
        let Some((len, word)) = next(text) else {
            reader.unknown(line);
            break;
        };
        if let Some(word) = word {
            if word == ";" {
                reader.statement(&statement);
                statement.clear();
            } else {
                statement.push(Token { word, line });
            }
        }
        line +=
            u32::try_from(text[..len].bytes().filter(|b| *b == b'\n').count()).unwrap_or_default();
        text = &text[len..];
    }
    reader.statement(&statement);
    if require_rls {
        for (name, line) in std::mem::take(&mut reader.created) {
            if !reader.secured.contains(&name) {
                reader.report(line, "New table without confirmed row level security");
            }
        }
    }
}

// Check the base too. Some SQL clients process directives before submitting SQL.
pub(super) fn redirection(mut text: &str) -> Option<u32> {
    let mut start = true;
    let mut line = 1;
    while !text.is_empty() {
        let (len, word) = next(text)?;
        if let Some(word) = word {
            if word == "\\" || (start && matches!(word.as_str(), "attach" | ".")) {
                return Some(line);
            }
            start = word == ";";
        }
        line += u32::try_from(text[..len].bytes().filter(|b| *b == b'\n').count()).ok()?;
        text = &text[len..];
    }
    None
}
