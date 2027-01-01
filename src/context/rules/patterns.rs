//! Match complete directives only. Leave ambiguous prose for optional review.

use std::path::PathBuf;

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Subject {
    Prefix,
    Format,
    Command(String),
    Path(PathBuf),
    Check(String),
}

#[derive(PartialEq)]
pub(super) enum Rule {
    Commit(String),
    Require,
    Forbid,
}

fn item(line: &str) -> &str {
    let line = line.trim();
    let line = ["- ", "* ", "+ "]
        .into_iter()
        .find_map(|s| line.strip_prefix(s))
        .or_else(|| {
            let (number, body) = line.split_once(". ")?;
            (!number.is_empty() && number.bytes().all(|c| c.is_ascii_digit())).then_some(body)
        })
        .unwrap_or(line);
    line.trim().trim_end_matches('.').trim_end()
}

fn value<'a>(text: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    let rest = prefixes.iter().find_map(|prefix| {
        let head = text.get(..prefix.len())?;
        head.eq_ignore_ascii_case(prefix)
            .then(|| text[prefix.len()..].trim())
    })?;
    let plain = rest.trim_matches(['`', '\'', '"']);
    (!plain.is_empty()).then_some(plain)
}

fn command(text: &str) -> Option<String> {
    let trimmed = text.trim_matches('`');
    if trimmed.is_empty()
        || !trimmed
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b" -_./=:".contains(&c))
    {
        return None;
    }
    Some(
        trimmed
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

pub(super) fn parse(line: &str) -> Option<(Subject, Rule)> {
    let text = item(line);
    let lower = text.to_ascii_lowercase();
    match lower.as_str() {
        "skip tests" | "skip the tests" | "skip all tests" | "skip testing"
        | "do not run tests" | "never run tests" | "skip checks" | "skip all checks" => {
            return Some((Subject::Check("tests".into()), Rule::Forbid));
        }
        "run tests" | "always run tests" | "tests are required" | "require tests" => {
            return Some((Subject::Check("tests".into()), Rule::Require));
        }
        "push" | "push changes" | "push to origin" | "push to main" | "run git push"
        | "push commits" | "always push" | "git push" | "`git push`" => {
            return Some((Subject::Command("git push".into()), Rule::Require));
        }
        "never push" | "do not push" => {
            return Some((Subject::Command("git push".into()), Rule::Forbid));
        }
        "use conventional commits" | "commit messages must follow conventional commits" => {
            return Some((Subject::Format, Rule::Commit("conventional commits".into())));
        }
        _ => {}
    }
    if lower.starts_with("git push origin ")
        || (lower.starts_with("`git push ") && lower.ends_with('`'))
    {
        return Some((Subject::Command(command(text)?), Rule::Require));
    }
    if let Some(prefix) = value(
        text,
        &[
            "commit prefix:",
            "commit message prefix:",
            "commit messages must start with ",
            "commit message must start with ",
            "commit messages must have prefix ",
            "commit messages must begin with ",
            "commit messages must be prefixed with ",
            "commit subject prefix:",
        ],
    ) {
        return Some((Subject::Prefix, Rule::Commit(prefix.to_owned())));
    }
    if let Some(format) = value(
        text,
        &[
            "commit format:",
            "commit style:",
            "commit message format:",
            "commit messages must use ",
            "commit messages must follow ",
            "commit messages:",
            "commit message:",
        ],
    ) {
        return Some((Subject::Format, Rule::Commit(format.to_ascii_lowercase())));
    }
    directive(text)
}

fn directive(text: &str) -> Option<(Subject, Rule)> {
    for (prefixes, rule) in [
        (
            &[
                "protect path:",
                "protected path:",
                "never edit ",
                "do not modify ",
                "do not edit ",
                "never write to ",
            ][..],
            Rule::Forbid,
        ),
        (
            &["write path:", "write to ", "must edit ", "must modify "][..],
            Rule::Require,
        ),
    ] {
        if let Some(path) = value(text, prefixes)
            && (path.contains(['.', '/']) || text.contains([':', '`']))
            && !path.contains(char::is_whitespace)
            && !path.contains(['*', '?', '[', ']'])
        {
            return Some((Subject::Path(path.into()), rule));
        }
    }
    for (prefixes, rule) in [
        (
            &[
                "skip check:",
                "skip gate:",
                "skip check ",
                "skip gate ",
                "skipped check:",
            ][..],
            Rule::Forbid,
        ),
        (
            &[
                "require check:",
                "required check:",
                "require check ",
                "required gate:",
            ][..],
            Rule::Require,
        ),
    ] {
        if let Some(name) = value(text, prefixes) {
            return Some((Subject::Check(name.to_ascii_lowercase()), rule));
        }
    }
    for (prefixes, rule) in [
        (
            &[
                "forbid command:",
                "forbidden command:",
                "skip `",
                "never run ",
                "do not run ",
            ][..],
            Rule::Forbid,
        ),
        (
            &[
                "require command:",
                "required command:",
                "must run ",
                "always run ",
                "run `",
            ][..],
            Rule::Require,
        ),
    ] {
        if let Some(cmd) = value(text, prefixes) {
            return Some((Subject::Command(command(cmd)?), rule));
        }
    }
    None
}

#[derive(Default)]
pub(super) struct Fence(Option<(u8, usize)>);

impl Fence {
    pub(super) fn code(&mut self, line: &str) -> bool {
        let trimmed = line.trim_start();
        let Some(&marker) = trimmed.as_bytes().first() else {
            return true;
        };
        let count = trimmed.bytes().take_while(|&b| b == marker).count();
        if let Some((open, width)) = self.0 {
            if marker == open && count >= width && trimmed[count..].trim().is_empty() {
                self.0 = None;
            }
            return true;
        }
        if line.starts_with("    ") || line.starts_with('\t') {
            return true;
        }
        if matches!(marker, b'`' | b'~') && count >= 3 {
            self.0 = Some((marker, count));
            return true;
        }
        false
    }
}
