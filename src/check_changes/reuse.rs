//! Compare new bodies against surviving definitions and local review patches.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use super::{Kind, ReportedFinding, Revision, Severity, definitions::definitions, source_kind};
use crate::context::selection::{name_exclusion, safe_text, visit_sources};
use crate::secret_scan::hunk_start;

mod index;
pub(crate) use index::{WINDOW_LIMIT, indexed_pairs};

pub(crate) const MIN_TOKENS: usize = 48;
pub(crate) const SIMILAR: usize = 85;
// Reserve a rank above 100% window overlap for ordered equality.
const COPY: usize = 101;
const MAX_NEW: usize = 256;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntendedCopy {
    path: PathBuf,
    function: String,
    reason: String,
}

impl IntendedCopy {
    pub(crate) fn valid(&self) -> bool {
        !self.path.as_os_str().is_empty()
            && self
                .path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            && !self.function.trim().is_empty()
            && !self.reason.trim().is_empty()
    }
}

pub(crate) struct Function {
    pub(crate) kind: Kind,
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) line: u32,
    pub(crate) end: u32,
    pub(crate) body: Vec<u8>,
}

impl Function {
    fn location(&self) -> String {
        format!("{}:{} {}", self.path, self.line, self.name)
    }

    pub(crate) fn grams(&self) -> Vec<u32> {
        let mut grams: Vec<_> = self
            .body
            .windows(4)
            .map(|g| u32::from_be_bytes([g[0], g[1], g[2], g[3]]))
            .collect();
        grams.sort_unstable();
        grams
    }
}

pub(crate) fn functions(path: &str, text: &str) -> Vec<Function> {
    let Some(kind) = source_kind(path) else {
        return Vec::new();
    };
    definitions(kind, text, true)
        .into_iter()
        .filter_map(|def| {
            let body = def.body?;
            Some(Function {
                kind,
                path: path.into(),
                line: def.line,
                end: def.end,
                name: def.name.into(),
                body,
            })
        })
        .collect()
}

// Dice overlap counts repeated four-token sequences only as often as both
// bodies contain them. Equality still requires the full sequence in order.
pub(crate) fn similarity(left: &[u32], right: &[u32]) -> usize {
    let (mut i, mut j, mut shared) = (0, 0, 0);
    while i < left.len() && j < right.len() {
        match left[i].cmp(&right[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                shared += 1;
                i += 1;
                j += 1;
            }
        }
    }
    200 * shared / (left.len() + right.len())
}

struct Candidate {
    function: Function,
    grams: Vec<u32>,
    best: Option<(usize, String)>,
}

impl Candidate {
    fn new(function: Function) -> Self {
        Self {
            grams: function.grams(),
            function,
            best: None,
        }
    }

    fn consider(&mut self, other: &Function, grams: &mut Option<Vec<u32>>, source: &str) {
        let a = self.grams.len();
        let b = other.body.len() - 3;
        if self.function.kind != other.kind
            || 200 * a.min(b) < SIMILAR * (a + b)
            || self.best.as_ref().is_some_and(|(score, _)| *score == COPY)
        {
            return;
        }
        let score = if self.function.body == other.body {
            COPY
        } else {
            similarity(&self.grams, grams.get_or_insert_with(|| other.grams()))
        };
        if score >= SIMILAR && self.best.as_ref().is_none_or(|(best, _)| score > *best) {
            self.best = Some((score, format!("{source} {}", other.location())));
        }
    }

    fn finding(self) -> Option<ReportedFinding> {
        let (score, location) = self.best?;
        let relation = if score == COPY {
            "a normalized copy of"
        } else {
            "similar to"
        };
        Some(ReportedFinding {
            severity: Severity::Minor,
            category: "reuse".into(),
            summary: format!("{} is {relation} {location}", self.function.location()),
            file: Some(self.function.path.into()),
            line: Some(self.function.line),
            failure_scenario: "Separate implementations can drift.".into(),
            suggested_fix: "Reuse the existing code or explain why the behavior must differ."
                .into(),
        })
    }
}

#[derive(Default)]
pub(super) struct Comparison {
    added: Vec<Candidate>,
    retained: Vec<Function>,
}

impl Comparison {
    pub(super) fn changed(
        &mut self,
        original: &str,
        path: &str,
        before: &str,
        after: &str,
        intended: &[IntendedCopy],
    ) {
        if source_kind(path).is_none()
            || name_exclusion(path).is_some()
            || (original != path && name_exclusion(original).is_some())
            || after.is_empty()
            || safe_text(after.as_bytes()).is_err()
            || safe_text(before.as_bytes()).is_err()
        {
            return;
        }
        let mut old = functions(original, before);
        let mut fresh = Vec::new();
        for f in functions(path, after) {
            if let Some(i) = old
                .iter()
                .position(|g| g.name == f.name && g.body == f.body)
            {
                let kept = old.swap_remove(i);
                if kept.body.len() >= MIN_TOKENS {
                    self.retained.push(kept);
                }
            } else {
                fresh.push(f);
            }
        }
        for f in fresh {
            if let Some(i) = old.iter().position(|g| g.name == f.name) {
                old.swap_remove(i);
            } else if f.body.len() >= MIN_TOKENS
                && self.added.len() < MAX_NEW
                && !intended
                    .iter()
                    .any(|item| item.path == Path::new(path) && item.function == f.name)
            {
                self.added.push(Candidate::new(f));
            }
        }
    }

    fn compare(&mut self, other: &Function, source: &str) {
        if other.body.len() >= MIN_TOKENS {
            let mut grams = None;
            for candidate in &mut self.added {
                candidate.consider(other, &mut grams, source);
            }
        }
    }

    pub(super) fn findings(
        mut self,
        root: &Path,
        base: &Revision,
        touched: &BTreeSet<PathBuf>,
        peers: &[(i64, String)],
    ) -> Vec<ReportedFinding> {
        if self.added.is_empty() {
            return Vec::new();
        }
        for f in std::mem::take(&mut self.retained) {
            self.compare(&f, "base");
        }
        let include =
            |path: &str| !touched.contains(Path::new(path)) && source_kind(path).is_some();
        // A missing optional source must not stop the review.
        let _ = visit_sources(root, base.as_str(), include, |path, text| {
            for f in functions(path, text) {
                self.compare(&f, "base");
            }
        });
        for (run, patch) in peers {
            self.patch(patch, &format!("run {run}"));
        }
        self.added
            .into_iter()
            .filter_map(Candidate::finding)
            .take(20)
            .collect()
    }

    fn patch(&mut self, patch: &str, source: &str) {
        for file in patch.split("\ndiff --git ") {
            let mut hunks = file.split("\n@@ -");
            let Some(header) = hunks
                .next()
                .and_then(|intro| intro.lines().find_map(|line| line.strip_prefix("+++ b/")))
            else {
                continue;
            };
            let name = header.trim_end_matches('\t');
            if source_kind(name).is_none() || name_exclusion(name).is_some() {
                continue;
            }
            for hunk in hunks {
                let Some((_, first)) = hunk_start(hunk) else {
                    continue;
                };
                let mut added = BTreeSet::new();
                let mut text = String::new();
                let mut next = first;
                for line in hunk.lines().skip(1) {
                    if let Some(rest) = line.strip_prefix(['+', ' ']) {
                        if line.starts_with('+') {
                            added.insert(next);
                        }
                        text.push_str(rest);
                        text.push('\n');
                        next = next.saturating_add(1);
                    }
                }
                if safe_text(text.as_bytes()).is_err() {
                    break;
                }
                for mut f in functions(name, &text) {
                    let line = first.saturating_add(f.line as usize - 1);
                    if added.contains(&line)
                        && let Ok(number) = u32::try_from(line)
                    {
                        f.line = number;
                        self.compare(&f, source);
                    }
                }
            }
        }
    }
}
