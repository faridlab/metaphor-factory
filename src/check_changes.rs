//! Compare test and check signals in the two committed revisions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use thiserror::Error;

use crate::{
    git::{self, GitError},
    handoff::Revision,
    review::{ReportedFinding, Severity},
};

mod added_tests;
pub(crate) use added_tests::{assess_repair_tests, in_revision};
mod definitions;
pub(crate) mod reuse;
pub(crate) use definitions::{changed_signatures, imports};

pub(crate) use reuse::IntendedCopy;

#[derive(Default, Serialize)]
pub(crate) struct Assessment {
    changed_existing_tests: BTreeSet<PathBuf>,
    // Keep both sides of renames for the repair guard without changing review receipts.
    #[serde(skip)]
    pub(crate) touched: BTreeSet<PathBuf>,
    #[serde(skip)]
    protected: BTreeSet<PathBuf>,
    #[serde(skip)]
    pub(crate) renamed: BTreeMap<PathBuf, PathBuf>,
    not_checked: BTreeSet<PathBuf>,
    pub(crate) findings: Vec<ReportedFinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) reuse: Vec<ReportedFinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) interface: Vec<ReportedFinding>,
}

#[derive(Debug, Error)]
pub enum CheckChangesError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error("Git returned an invalid check-change entry")]
    Change,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Kind {
    Rust,
    TypeScript,
    Php,
    Snapshot,
    Configuration,
}

fn kind(path: &Path) -> Option<Kind> {
    if path.starts_with(".github/workflows")
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                matches!(
                    name,
                    "Cargo.toml"
                        | "deny.toml"
                        | "package.json"
                        | "phpunit.xml"
                        | "phpunit.xml.dist"
                        | "phpstan.neon"
                        | "biome.json"
                        | "biome.jsonc"
                        | "clippy.toml"
                ) || name.starts_with("eslint.config.")
            })
    {
        return Some(Kind::Configuration);
    }
    match path.extension().and_then(|value| value.to_str()) {
        Some("rs") => Some(Kind::Rust),
        Some("ts" | "tsx" | "mts" | "cts") => Some(Kind::TypeScript),
        Some("php") => Some(Kind::Php),
        Some("snap") => Some(Kind::Snapshot),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Signal {
    Test,
    TestName,
    Assertion,
    Skipped,
    Timeout,
    Suppressed,
    HiddenError,
    CheckCommand,
}

impl Signal {
    fn summary(self) -> &'static str {
        match self {
            Self::Test | Self::TestName => "An existing test declaration disappeared",
            Self::Assertion => "An assertion disappeared or was replaced with a weaker check",
            Self::Skipped => "A test was newly skipped, ignored or focused",
            Self::Timeout => "A check timeout increased",
            Self::Suppressed => "A lint or CI enforcement rule was relaxed",
            Self::HiddenError => "An error may now be discarded",
            Self::CheckCommand => "A check command disappeared from its configuration",
        }
    }

    /// Error-hiding patterns also match ordinary code, such as a default for a missing value.
    /// They are a hint for the reviewer, who can report a real problem at a higher severity.
    fn severity(self) -> Severity {
        if self == Self::HiddenError {
            Severity::Nit
        } else {
            Severity::Critical
        }
    }
}

fn function_keyword(kind: Kind) -> &'static str {
    if kind == Kind::Rust { "fn" } else { "function" }
}

pub(crate) fn source_kind(path: &str) -> Option<Kind> {
    let path = Path::new(path);
    kind(path).filter(|k| !matches!(k, Kind::Configuration | Kind::Snapshot) && !test_path(path))
}

pub(crate) fn names(path: &str, text: &str, mut visit: impl FnMut(&str, u32)) {
    if let Some(kind) = source_kind(path) {
        for def in definitions::definitions(kind, text, false) {
            visit(def.name, def.line);
        }
    }
}

const RUST_TEST_MARKER: &str = "#[cfg(test)]";

pub(crate) fn assess(
    root: &Path,
    base: &Revision,
    tested: &Revision,
) -> Result<Assessment, CheckChangesError> {
    assess_changes(root, base, tested, |_, _, _, _| {})
}

pub(crate) fn assess_reuse(
    root: &Path,
    base: &Revision,
    tested: &Revision,
    intended: &[IntendedCopy],
    peers: &[(i64, String)],
) -> Result<Assessment, CheckChangesError> {
    let mut comparison = reuse::Comparison::default();
    let mut checks = assess_changes(root, base, tested, |old, new, before, after| {
        comparison.changed(old, new, before, after, intended);
    })?;
    checks.reuse = comparison.findings(root, base, &checks.touched, peers);
    Ok(checks)
}

pub(crate) fn assess_changes(
    root: &Path,
    base: &Revision,
    tested: &Revision,
    mut inspect: impl FnMut(&str, &str, &str, &str),
) -> Result<Assessment, CheckChangesError> {
    inspect_changes(root, base, tested, |_, old, new, before, after| {
        inspect(old, new, before, after);
    })
}

fn inspect_changes(
    root: &Path,
    base: &Revision,
    tested: &Revision,
    mut inspect: impl FnMut(&str, &str, &str, &str, &str),
) -> Result<Assessment, CheckChangesError> {
    let source = |revision: &Revision, path: &str| {
        git::text(
            root,
            &[
                "--no-replace-objects",
                "show",
                &format!("{}:{path}", revision.as_str()),
            ],
        )
    };
    let changes = git::text(
        root,
        &[
            "--no-replace-objects",
            "diff",
            "--name-status",
            "-z",
            "--find-renames",
            base.as_str(),
            tested.as_str(),
            "--",
        ],
    )?;
    let mut fields = changes.split_terminator('\0');
    let mut result = Assessment::default();
    while let Some(status) = fields.next() {
        let old = fields.next().ok_or(CheckChangesError::Change)?;
        let new = if status.starts_with('R') {
            fields.next().ok_or(CheckChangesError::Change)?
        } else {
            old
        };
        let path = Path::new(new);
        let original = Path::new(old);
        result.touched.insert(original.to_owned());
        result.touched.insert(path.to_owned());
        if status != "A" && check_path(original) {
            result.protect(original, path);
        }
        if old != new && test_path(original) && (!test_path(path) || kind(original) != kind(path)) {
            result.changed_existing_tests.insert(path.to_owned());
            result.add(
                path,
                1,
                "A renamed test file no longer matches its test discovery pattern",
                Severity::Critical,
            );
        }
        let Some(file_kind) = kind(path).or_else(|| kind(original)) else {
            result.not_checked.insert(path.to_owned());
            continue;
        };
        if status == "A" {
            let after = source(tested, new)?;
            inspect(status, old, new, "", &after);
            // A new file has no earlier error handling to weaken.
            let mut added = signals(file_kind, &after);
            added.remove(&Signal::HiddenError);
            result.compare_signals(path, false, &Signals::new(), &added);
            continue;
        }
        let before = source(base, old)?;
        if old != new
            && let Some(previous) = kind(original)
            && before.lines().any(|line| test(previous, line.trim()))
        {
            result.protect(original, path);
        }
        let after = if status == "D" {
            String::new()
        } else {
            source(tested, new)?
        };
        inspect(status, old, new, &before, &after);
        let findings = result.findings.len();
        result.compare(path, file_kind, &before, &after, status == "D");
        // Review still reports every changed test file. Only the repair guard
        // distinguishes edits confined to production code in a Rust source file.
        if result.changed_existing_tests.contains(path)
            || (kind(original) == Some(Kind::Rust)
                && before.lines().any(|line| line.trim() == RUST_TEST_MARKER))
        {
            let production_only = file_kind == Kind::Rust
                && status == "M"
                && !test_path(path)
                && result.findings.len() == findings
                && unchanged_rust_tests(&before, &after);
            if !production_only {
                result.protected.insert(path.to_owned());
            }
        }
    }
    Ok(result)
}

pub(crate) fn check_path(path: &Path) -> bool {
    test_path(path)
        || matches!(kind(path), Some(Kind::Configuration | Kind::Snapshot))
        || matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some("Makefile" | "metaphor.done.json" | "phpcs.xml" | "tsconfig.json")
        )
}

fn known_test_path(path: &Path) -> bool {
    path.components()
        .any(|part| matches!(part.as_os_str().to_str(), Some("tests" | "__tests__")))
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                [".test.", ".spec.", "Test.php"]
                    .iter()
                    .any(|pattern| name.contains(pattern))
            })
}

fn test_path(path: &Path) -> bool {
    known_test_path(path)
        || path.components().any(|part| part.as_os_str() == "test")
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                matches!(name, "test.rs" | "tests.rs")
                    || name.starts_with("test_")
                    || name.contains("_test.")
                    || name.contains("_tests.")
            })
}

fn unchanged_rust_tests(before: &str, after: &str) -> bool {
    let (Some((old, tests)), Some((new, updated))) =
        (rust_test_split(before), rust_test_split(after))
    else {
        return false;
    };
    // A blank line does not detach an attribute from the following module.
    let previous = old.trim_end().lines().next_back();
    let current = new.trim_end().lines().next_back();
    if previous != current
        && [previous, current]
            .into_iter()
            .flatten()
            .any(|line| !line.ends_with(['}', ';']))
    {
        return false;
    }

    tests == updated
        && old
            .lines()
            .filter(|line| sensitive_rust_line(line))
            .eq(new.lines().filter(|line| sensitive_rust_line(line)))
}

fn sensitive_rust_line(line: &str) -> bool {
    if has(line, &["/*", "*/", "macro_rules", "#![", "cfg"]) {
        return true;
    }

    // Track quote parity on this line only. Skipping escape pairs handles
    // both escaped quotes and even runs of backslashes before a closing quote.
    let mut quoted = false;
    let mut bytes = line.as_bytes();
    while let Some((&byte, rest)) = bytes.split_first() {
        bytes = rest;
        match byte {
            b'r' if !quoted && matches!(rest.first(), Some(b'"' | b'#')) => return true,
            b'\'' if !quoted && rest.starts_with(b"\"'") => bytes = &rest[2..],
            b'\\' if !rest.is_empty() => bytes = &rest[1..],
            b'"' => quoted = !quoted,
            _ => {}
        }
    }
    quoted
}

fn rust_test_split(source: &str) -> Option<(&str, &str)> {
    let offset = source.find(RUST_TEST_MARKER)?;
    let (prefix, tail) = source.split_at(offset);
    if (!prefix.is_empty() && !prefix.ends_with('\n'))
        || tail.lines().next() != Some(RUST_TEST_MARKER)
        || tail[RUST_TEST_MARKER.len()..].contains(RUST_TEST_MARKER)
        || prefix
            .lines()
            .any(|line| line.contains('#') && line.contains("test"))
    {
        return None;
    }

    // Compare original bytes, including the line endings on attached guidance.
    let mut start = offset;
    for line in prefix.split_inclusive('\n').rev() {
        let text = line.trim();
        if text.starts_with("//")
            || (text.starts_with("#[") && text.ends_with(']'))
            || (text.starts_with("/*") && text.ends_with("*/"))
        {
            start -= line.len();
        } else if text.ends_with(']') || text.ends_with("*/") {
            // The beginning of a multiline attribute or comment is ambiguous.
            return None;
        } else {
            break;
        }
    }
    Some(source.split_at(start))
}

impl Assessment {
    fn protect(&mut self, original: &Path, current: &Path) {
        self.protected.insert(original.to_owned());
        if original != current {
            self.renamed.insert(current.to_owned(), original.to_owned());
        }
    }

    pub(crate) fn protected_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.protected.iter().chain(
            self.findings
                .iter()
                .filter(|finding| finding.severity != Severity::Nit)
                .filter_map(|finding| finding.file.as_ref()),
        )
    }

    fn compare(&mut self, path: &Path, kind: Kind, before: &str, after: &str, deleted: bool) {
        let old = signals(kind, before);
        let new = signals(kind, after);
        let test_file =
            old.contains_key(&Signal::Test) || known_test_path(path) || kind == Kind::Snapshot;
        if test_file {
            self.changed_existing_tests.insert(path.to_owned());
        }
        if before == after {
            return;
        }
        if deleted && test_file {
            self.add(
                path,
                first(&old, Signal::Test),
                "An existing test file was deleted",
                Severity::Critical,
            );
            return;
        }
        if kind == Kind::Snapshot {
            self.add(path, 1, "An existing snapshot changed", Severity::Critical);
            return;
        }
        self.compare_signals(path, test_file, &old, &new);
    }

    fn compare_signals(&mut self, path: &Path, test_file: bool, old: &Signals, new: &Signals) {
        for signal in [Signal::Test, Signal::Assertion, Signal::CheckCommand] {
            if signal == Signal::Test && self.report_missing_tests(path, old, new) {
                continue;
            }
            // Keep the count check for declarations whose names we cannot read.
            let before = entries(old, signal);
            let after = entries(new, signal);
            if (test_file || signal == Signal::CheckCommand) && before.len() > after.len() {
                self.add(
                    path,
                    unmatched(before, after),
                    signal.summary(),
                    signal.severity(),
                );
            }
        }
        for signal in [Signal::Skipped, Signal::HiddenError, Signal::Suppressed] {
            let before = entries(old, signal);
            let after = entries(new, signal);
            if after.len() > before.len() {
                self.add(
                    path,
                    unmatched(after, before),
                    signal.summary(),
                    signal.severity(),
                );
            }
        }
        let before = entries(old, Signal::Timeout);
        let after = entries(new, Signal::Timeout);
        let baseline = before.iter().filter_map(|entry| timeout(entry.1)).max();
        if let Some(baseline) = baseline
            && let Some((line, _)) = after
                .iter()
                .find(|entry| timeout(entry.1).is_some_and(|value| value > baseline))
        {
            self.add(
                path,
                *line,
                Signal::Timeout.summary(),
                Signal::Timeout.severity(),
            );
        }
    }

    fn report_missing_tests(&mut self, path: &Path, old: &Signals, new: &Signals) -> bool {
        let before = entries(old, Signal::TestName);
        let after = entries(new, Signal::TestName);
        let missing = unmatched_entries(before, after);
        if missing.is_empty() {
            return false;
        }
        let added = unmatched_entries(after, before);
        for &(line, name) in &missing {
            let mut summary = format!("Test {name:?} disappeared");
            if missing.len() == 1
                && let [(_, replacement)] = added.as_slice()
            {
                summary = format!("{summary} (possible rename to {replacement:?})");
            }
            self.add(path, line, &summary, Severity::Critical);
        }
        true
    }

    fn add(&mut self, path: &Path, line: u32, summary: &str, severity: Severity) {
        self.findings.push(ReportedFinding {
            severity, category: "weakened-check".to_owned(),
            file: Some(path.to_owned()), line: Some(line), summary: summary.to_owned(),
            failure_scenario: "The changed revision may pass with less verification than its base.".to_owned(),
            suggested_fix: "Preserve the previous verification or explain the intentional change for independent review.".to_owned(),
        });
    }
}

type Signals<'a> = BTreeMap<Signal, Vec<(u32, &'a str)>>;

fn entries<'a>(signals: &'a Signals<'a>, signal: Signal) -> &'a [(u32, &'a str)] {
    signals.get(&signal).map_or(&[], Vec::as_slice)
}

fn first(signals: &Signals<'_>, signal: Signal) -> u32 {
    entries(signals, signal).first().map_or(1, |entry| entry.0)
}

fn unmatched(primary: &[(u32, &str)], secondary: &[(u32, &str)]) -> u32 {
    unmatched_entries(primary, secondary)
        .first()
        .map_or(1, |entry| entry.0)
}

fn unmatched_entries<'a>(
    primary: &[(u32, &'a str)],
    secondary: &[(u32, &str)],
) -> Vec<(u32, &'a str)> {
    let mut missing = Vec::new();
    let mut peers = BTreeMap::new();
    for (_, text) in secondary {
        *peers.entry(*text).or_insert(0_usize) += 1;
    }
    for (line, text) in primary {
        let count = peers.entry(*text).or_default();
        if *count == 0 {
            missing.push((*line, *text));
        } else {
            *count -= 1;
        }
    }
    missing
}

fn signals(kind: Kind, contents: &str) -> Signals<'_> {
    let mut result = BTreeMap::<_, Vec<_>>::new();
    let mut lines = contents.lines().enumerate();
    while let Some((index, line)) = lines.next() {
        let Ok(number) = u32::try_from(index.saturating_add(1)) else {
            break;
        };
        let line = line.trim();
        if test(kind, line) {
            result.entry(Signal::Test).or_default().push((number, line));
            if let Some(declaration) = test_name(kind, index, line, lines.clone()) {
                let names = result.entry(Signal::TestName).or_default();
                // A PHP attribute and a test-prefixed method can identify the same test.
                if names.last() != Some(&declaration) {
                    names.push(declaration);
                }
            }
        }
        for (matched, signal) in [
            (assertion(kind, line), Signal::Assertion),
            (skipped(kind, line), Signal::Skipped),
            (timeout(line).is_some(), Signal::Timeout),
            (suppressed(kind, line), Signal::Suppressed),
            (hidden_error(kind, line), Signal::HiddenError),
            (
                kind == Kind::Configuration
                    && has(
                        line,
                        &[
                            "cargo test",
                            "cargo clippy",
                            "vitest",
                            "phpunit",
                            "pnpm test",
                            "npm test",
                        ],
                    ),
                Signal::CheckCommand,
            ),
        ] {
            if matched {
                result.entry(signal).or_default().push((number, line));
            }
        }
    }
    result
}

fn has(line: &str, terms: &[&str]) -> bool {
    terms.iter().any(|term| line.contains(term))
}

fn test(kind: Kind, line: &str) -> bool {
    match kind {
        Kind::Rust => has(line, &["#[test]", "#[tokio::test"]),
        Kind::TypeScript => [
            "it(",
            "test(",
            "it.skip(",
            "test.skip(",
            "it.only(",
            "test.only(",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix)),
        Kind::Php => has(line, &["function test", "#[Test]", "@test"]),
        _ => false,
    }
}

pub(crate) fn declaration_name<'a>(mut words: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    words.next()?.split('(').next()
}

fn test_name<'a>(
    kind: Kind,
    index: usize,
    line: &'a str,
    mut following: impl Iterator<Item = (usize, &'a str)>,
) -> Option<(u32, &'a str)> {
    if kind == Kind::TypeScript {
        let number = u32::try_from(index + 1).ok()?;
        let mut argument = line.split_once('(')?.1.trim_start();
        if argument.is_empty() {
            argument = following.next()?.1.trim_start();
        }
        let quote = argument.chars().next()?;
        if !matches!(quote, '\'' | '"' | '`') {
            return None;
        }
        let name = &argument[1..];
        let mut chars = name.char_indices();
        while let Some((index, ch)) = chars.next() {
            if ch == quote {
                return Some((number, &name[..index]));
            }
            if ch == '\\' {
                chars.next();
            }
        }
        return None;
    }

    for (index, text) in std::iter::once((index, line)).chain(following) {
        let text = text.trim();
        if text.is_empty()
            || text.starts_with("//")
            || text.starts_with("/*")
            || text.starts_with('*')
        {
            continue;
        }
        let mut declaration = text;
        while declaration.starts_with("#[") {
            declaration = declaration.split_once(']')?.1.trim_start();
        }
        if let Some(name) = definitions::function_name(kind, declaration) {
            return Some((u32::try_from(index + 1).ok()?, name));
        }
        if !text.starts_with("#[") {
            break;
        }
    }
    None
}

fn assertion(kind: Kind, line: &str) -> bool {
    match kind {
        Kind::Rust => has(line, &["assert!(", "assert_eq!(", "assert_ne!("]),
        Kind::TypeScript => {
            line.contains("expect(") && !has(line, &[".toBeTruthy(", ".toBeDefined("])
        }
        Kind::Php => has(line, &["::assert", "->assert", "expect("]),
        _ => false,
    }
}

fn skipped(kind: Kind, line: &str) -> bool {
    match kind {
        Kind::Rust => line.starts_with("#[ignore"),
        Kind::TypeScript => has(
            line,
            &[
                "it.skip(",
                "test.skip(",
                "describe.skip(",
                "it.only(",
                "test.only(",
                "describe.only(",
                "test.todo(",
            ],
        ),
        Kind::Php => line.contains("markTestSkipped("),
        _ => false,
    }
}

fn suppressed(kind: Kind, line: &str) -> bool {
    match kind {
        Kind::Rust => has(line, &["#[allow(", "#![allow(", "#[expect(clippy::"]),
        Kind::TypeScript => has(
            line,
            &[
                "eslint-disable",
                "@ts-ignore",
                "@ts-nocheck",
                "@ts-expect-error",
                "biome-ignore",
            ],
        ),
        Kind::Php => has(line, &["@phpstan-ignore", "@psalm-suppress"]),
        Kind::Configuration => has(
            line,
            &[
                "continue-on-error: true",
                "failOnWarning=\"false\"",
                "failOnRisky=\"false\"",
                ": \"off\"",
                "= \"allow\"",
                "-A warnings",
            ],
        ),
        Kind::Snapshot => false,
    }
}

fn hidden_error(kind: Kind, line: &str) -> bool {
    match kind {
        Kind::Rust => has(line, &["let _ =", ".ok()", ".unwrap_or_default()"]),
        Kind::TypeScript | Kind::Php => {
            has(line, &["catch {}", "catch { }", ".catch(() => {})"])
                || (line.contains("catch") && line.ends_with(") {}"))
        }
        _ => false,
    }
}

fn timeout(line: &str) -> Option<u64> {
    let lower = line.to_ascii_lowercase();
    let (_, value) = lower.split_once("timeout")?;
    value
        .split(|c: char| !c.is_ascii_digit())
        .find(|part| !part.is_empty())?
        .parse()
        .ok()
}

#[cfg(test)]
#[path = "check_changes_tests.rs"]
mod tests;
