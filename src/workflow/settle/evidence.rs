//! Check repository evidence against immutable blobs, never the worktree.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::approval::ReviewInput;
use crate::git;
use crate::outcomes::{Ledger, identity};
use crate::review::{Citation, Dismissal, Finding, Findings, RecordedFinding};
use crate::secret_scan::sensitive_path;

const STEMS: &[&str] = &[
    "sign in",
    "signin",
    "log in",
    "login",
    "auth",
    "session",
    "permission",
    "tenant",
    "cookie",
    "privilege",
    "access control",
    "money",
    "payment",
    "price",
    "amount",
    "invoice",
    "refund",
    "balance",
    "billing",
    "currency",
    "discount",
    "payout",
    "debit",
    "credit",
    "ledger",
    "wallet",
    "delet",
    "eras",
    "migrat",
    "data loss",
    "personal",
    "privacy",
    "backup",
    "restore",
    "truncat",
    "overwrit",
    "corrupt",
    "wipe",
    "purge",
    "unlink",
    "remove file",
    "remove dir",
    "rmtree",
    "drop table",
    "drop column",
    "lose data",
    "lost data",
    "email",
    "phone",
    "security",
    "secret",
    "token",
    "password",
    "passwd",
    "credential",
    "redact",
    "mask",
    "crypt",
    "inject",
    "signature",
    "api key",
    "apikey",
    "private key",
    "csrf",
    "xss",
    "sanitiz",
    "certificate",
    "vulnerab",
    "exploit",
    "leak",
    "bearer",
    "jwt",
];

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.match_indices("tax").any(|(i, _)| {
        text[i..].starts_with('T')
            || text[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphabetic())
    }) {
        return true;
    }
    // Preserve contiguous stems too, even with unusual capitalization.
    let mut words = String::with_capacity(text.len());
    let mut previous_lower = false;
    for c in text.chars() {
        if previous_lower && c.is_ascii_uppercase() {
            words.push(' ');
        }
        words.push(if matches!(c, '-' | '_') {
            ' '
        } else {
            c.to_ascii_lowercase()
        });
        previous_lower = c.is_ascii_lowercase();
    }
    STEMS
        .iter()
        .any(|word| lower.contains(word) || words.contains(word))
}

// Skip delimiter lines too. Conflicting markers end the scan because the
// remaining lines could still be inside a comment or a string.
fn code_lines(text: &str) -> impl Iterator<Item = Option<&str>> {
    const MARKERS: [&str; 6] = ["/*", "*/", "<!--", "-->", "\"\"\"", "'''"];
    text.lines().scan(None, |closing, line| {
        let mut outside = closing.is_none();
        let mut skip = 0;
        for (index, _) in line.match_indices(['/', '*', '<', '-', '"', '\'']) {
            if index < skip {
                continue;
            }
            let Some(marker) = MARKERS.into_iter().find(|&m| line[index..].starts_with(m)) else {
                continue;
            };
            outside = false;
            skip = index + marker.len();
            *closing = match (*closing, marker) {
                (Some(end), found) if end == found => None,
                (None, "/*") => Some("*/"),
                (None, "<!--") => Some("-->"),
                (None, "\"\"\"" | "'''") => Some(marker),
                _ => return None,
            };
        }
        Some(outside.then_some(line))
    })
}

fn clean(file: &str) -> bool {
    !file.is_empty()
        && !file.contains(['\\', ':'])
        && !file.chars().any(char::is_control)
        && file.split('/').all(|part| !matches!(part, "" | "." | ".."))
        && Path::new(file)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn blob_id(root: &Path, revision: &str, path: &Path) -> Result<Option<String>, ()> {
    let file = path.to_str().filter(|file| clean(file)).ok_or(())?;
    let tree = git::text(
        root,
        &[
            "--no-replace-objects",
            "ls-tree",
            "-z",
            revision,
            "--",
            file,
        ],
    )
    .map_err(|_| ())?;
    if tree.is_empty() {
        return Ok(None);
    }
    let (meta, name) = tree
        .strip_suffix('\0')
        .and_then(|s| s.split_once('\t'))
        .ok_or(())?;
    let mut fields = meta.split_whitespace();
    if name != file
        || !matches!(fields.next(), Some("100644" | "100755"))
        || fields.next() != Some("blob")
    {
        return Err(());
    }
    Ok(Some(fields.next().ok_or(())?.to_owned()))
}

pub(super) struct Code<'a> {
    root: &'a Path,
    revision: &'a str,
    changed: &'a [PathBuf],
    prefixes: &'a [PathBuf],
    blobs: BTreeMap<PathBuf, Option<String>>,
}

impl<'a> Code<'a> {
    pub(super) fn new(input: &'a ReviewInput<'_>, prefixes: &'a [PathBuf]) -> Self {
        let draft = input.handoff.details();
        Self {
            root: input.checkout,
            revision: draft.tested.as_str(),
            changed: &draft.changed_files,
            prefixes,
            blobs: BTreeMap::new(),
        }
    }

    fn source(&mut self, path: &Path) -> Option<&str> {
        self.blobs
            .entry(path.to_owned())
            .or_insert_with(|| {
                let oid = blob_id(self.root, self.revision, path).ok()??;
                git::text(
                    self.root,
                    &["--no-replace-objects", "cat-file", "blob", &oid],
                )
                .ok()
            })
            .as_deref()
    }

    pub(super) fn changed_since(&self, previous: Option<&str>, file: &Path) -> bool {
        let Some(revision) = previous else {
            return false;
        };
        let before = blob_id(self.root, revision, file);
        let after = blob_id(self.root, self.revision, file);
        matches!((before, after), (Ok(old), Ok(new)) if old != new)
    }

    fn protected(&self, file: &Path) -> bool {
        let name = file.to_string_lossy();
        sensitive_path(file)
            || sensitive(&name)
            || self.prefixes.iter().any(|path| {
                Path::new(&name.to_ascii_lowercase())
                    .starts_with(path.to_string_lossy().to_ascii_lowercase())
            })
    }

    fn near(&mut self, file: &Path, line: Option<u32>) -> bool {
        if self.protected(file) {
            return true;
        }
        self.source(file).is_some_and(|text| {
            (1_u32..)
                .zip(text.lines())
                .any(|(n, s)| line.is_none_or(|target| target.abs_diff(n) <= 20) && sensitive(s))
        })
    }

    pub(super) fn classify(&mut self, review: &Findings, ledger: &mut Ledger) {
        for row in review.structured().filter(|f| !f.is_reuse()) {
            self.mark(row, ledger);
        }
    }

    pub(super) fn mark(&mut self, row: &RecordedFinding, ledger: &mut Ledger) {
        let details = &row.details;
        if details.category.eq_ignore_ascii_case("data")
            || [
                &details.category,
                &details.summary,
                &details.failure_scenario,
                &details.suggested_fix,
            ]
            .iter()
            .any(|s| sensitive(s))
            || match &details.file {
                Some(file) => self.near(file, details.line),
                None => self.changed.iter().any(|path| self.protected(path)),
            }
        {
            ledger.sensitive.insert(identity(&row.id).to_owned());
        }
    }

    pub(super) fn anchored(&mut self, row: &RecordedFinding) -> bool {
        row.anchored
            && row.details.file.as_deref().is_some_and(|path| {
                self.source(path).is_some_and(|text| {
                    row.details.line.is_none_or(|line| {
                        line > 0 && text.lines().nth(line as usize - 1).is_some()
                    })
                })
            })
    }

    pub(super) fn recheck(&mut self, review: &mut Findings, ledger: &mut Ledger) {
        for (id, reason) in std::mem::take(&mut ledger.choices) {
            if review.structured().any(|row| row.id == id) {
                review.owner_choices.insert(id, reason);
            }
        }
        for item in std::mem::take(&mut ledger.dismissed) {
            let mut disputed = false;
            for row in &mut review.findings {
                if let Finding::Structured(f) = row
                    && identity(&f.id) == identity(&item.finding.id)
                {
                    f.details.severity = f.details.severity.max(item.finding.details.severity);
                    ledger
                        .reasons
                        .insert(f.id.clone(), super::REPORTED_AGAIN.into());
                    disputed = true;
                }
            }
            if review.structured().any(|f| f.id == item.finding.id) {
                continue;
            }
            if !disputed && self.still_valid(&item, ledger) {
                review.dismissed.push(item);
            } else {
                ledger.reasons.insert(
                    item.finding.id.clone(),
                    if disputed {
                        super::REPORTED_AGAIN
                    } else {
                        "Earlier evidence no longer holds."
                    }
                    .into(),
                );
                review.findings.push(Finding::Structured(item.finding));
            }
        }
    }

    fn still_valid(&mut self, item: &Dismissal, ledger: &mut Ledger) -> bool {
        self.mark(&item.finding, ledger);
        let id = identity(&item.finding.id);
        if ledger.sensitive.contains(id) {
            return false;
        }
        for cite in &item.evidence {
            let file = Path::new(&cite.file);
            let Some(line) = self.source(file).and_then(|text| {
                (1_u32..)
                    .zip(code_lines(text))
                    .find_map(|(n, s)| (s?.trim() == cite.quote.trim()).then_some(n))
            }) else {
                return false;
            };
            if self.near(file, Some(line)) {
                ledger.sensitive.insert(id.to_owned());
                return false;
            }
        }
        true
    }

    pub(super) fn verify(
        &mut self,
        row: &RecordedFinding,
        evidence: &[Citation],
        input: &ReviewInput<'_>,
        patch: &str,
        ledger: &mut Ledger,
    ) -> Result<(), &'static str> {
        if !(1..=4).contains(&evidence.len()) {
            return Err("Expected one to four citations.");
        }
        let mut own = false;
        let mut visible = BTreeMap::<&str, BTreeSet<u32>>::new();
        for cite in evidence {
            let file = Path::new(&cite.file);
            let quote = cite.quote.trim();
            if !clean(&cite.file) || cite.line == 0 {
                return Err("Invalid citation path or line.");
            }
            if cite
                .quote
                .contains(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'])
                || quote.chars().filter(|c| !c.is_whitespace()).count() < 8
                || ["//", "#", "/*", "*", "--", "<!--"]
                    .iter()
                    .any(|prefix| quote.starts_with(prefix))
            {
                return Err("Expected a single substantial line of code.");
            }
            if self
                .source(file)
                .and_then(|text| code_lines(text).nth(cite.line as usize - 1).flatten())
                .map(str::trim)
                != Some(quote)
            {
                return Err("The cited line does not match code in the tested blob.");
            }
            if self.near(file, Some(cite.line)) {
                ledger.sensitive.insert(identity(&row.id).to_owned());
                return Err("The citation concerns sensitive code.");
            }
            let lines = visible.entry(cite.file.as_str()).or_insert_with(|| {
                crate::acceptance::reviewed_lines(input, &cite.file, Some(patch))
                    .unwrap_or_default()
            });
            if !lines.contains(&cite.line) {
                return Err("The judge did not see the cited line.");
            }
            own |= row.details.file.as_deref() == Some(file);
        }
        if !own {
            return Err("No citation in the reported file.");
        }
        Ok(())
    }
}

#[test]
fn sensitivity_covers_identifier_styles_without_matching_syntax() {
    for text in [
        "taxes",
        "salesTax",
        "calculate_tax",
        "removeFile",
        "access-control",
        "DROP_COLUMN",
        "jwt",
        "decrypt",
        "lost data",
        "email",
        "apikey",
        "wallet",
    ] {
        assert!(sensitive(text), "{text}");
    }
    assert!(!sensitive("syntax error"));
}
