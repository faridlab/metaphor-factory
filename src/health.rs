//! Versioned observations of committed sources. No gate, provider or issue writes.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use anyhow::Result;
use serde::{Deserialize, Serialize};

mod copies;
mod cycles;
mod history;
mod scan;
#[cfg(test)]
mod tests;

const VERSION: u32 = 2;
const LONG_FILE: usize = 1_000;
const LONG_FUNCTION: usize = 100;
const FREQUENT: usize = 8;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Measure {
    LongFiles,
    LongFunctions,
    Copies,
    Cycles,
    FrequentFiles,
}

use Measure::{Copies, Cycles, FrequentFiles, LongFiles, LongFunctions};

const MEASURES: [Measure; 5] = [LongFiles, LongFunctions, Copies, Cycles, FrequentFiles];

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Site {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    function: Option<String>,
    #[serde(skip)]
    fingerprint: Option<[u8; 32]>,
}

impl Site {
    fn file(path: &str) -> Self {
        Self {
            path: path.into(),
            line: None,
            function: None,
            fingerprint: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Finding {
    sites: Vec<Site>,
    value: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    existing: Vec<Site>,
    #[serde(skip_serializing_if = "Option::is_none")]
    omitted_sites: Option<usize>,
}

impl Finding {
    fn new(sites: Vec<Site>, value: usize) -> Self {
        Self {
            sites,
            value,
            existing: Vec::new(),
            omitted_sites: None,
        }
    }

    fn displayed(&self) -> Self {
        const SHOW: usize = 20;
        let mut display = Self::new(self.sites.iter().take(SHOW).cloned().collect(), self.value);
        if self.sites.len() > SHOW {
            display.omitted_sites = Some(self.sites.len() - SHOW);
        }
        display
    }

    // Lines are evidence, not identity. Match repeated names as a multiset.
    fn key<'a>(&'a self, moves: &BTreeMap<&str, &'a str>) -> Vec<(&'a str, Option<&'a str>)> {
        let mut key: Vec<_> = self
            .sites
            .iter()
            .map(|s| {
                let path = s.path.as_str();
                (
                    moves.get(path).copied().unwrap_or(path),
                    s.function.as_deref(),
                )
            })
            .collect();
        key.sort_unstable();
        key
    }
}

type Evidence = BTreeMap<Measure, Vec<Finding>>;
type Totals = BTreeMap<Measure, usize>;

#[derive(Deserialize, Serialize)]
struct Coverage {
    measure: Measure,
    skipped_candidate_visits: u64,
    window_limit: usize,
    action: String,
}

#[derive(Deserialize)]
pub struct Measurement {
    version: u32,
    revision: String,
    totals: Totals,
    changes: BTreeMap<String, usize>,
    evidence: Evidence,
    incomplete_coverage: Option<Coverage>,
    #[serde(skip)]
    singletons: Vec<Site>,
}

// Storage and comparison need every site. Limit only the public rendering.
#[derive(Serialize)]
struct Report<'a> {
    version: u32,
    revision: &'a str,
    totals: &'a Totals,
    changes: &'a BTreeMap<String, usize>,
    evidence: BTreeMap<Measure, std::borrow::Cow<'a, [Finding]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    incomplete_coverage: Option<&'a Coverage>,
}

impl Measurement {
    fn report(&self, full: bool) -> Report<'_> {
        use std::borrow::Cow;
        let evidence = self
            .evidence
            .iter()
            .map(|(&key, items)| {
                let items = if !full && key == Copies {
                    Cow::Owned(items.iter().map(Finding::displayed).collect::<Vec<_>>())
                } else {
                    Cow::Borrowed(items.as_slice())
                };
                (key, items)
            })
            .collect();
        Report {
            version: self.version,
            revision: &self.revision,
            totals: &self.totals,
            changes: &self.changes,
            evidence,
            incomplete_coverage: self.incomplete_coverage.as_ref(),
        }
    }

    /// Whether all candidate lookups completed.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.incomplete_coverage.is_none()
    }
}

impl Serialize for Measurement {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.report(false).serialize(serializer)
    }
}

#[derive(Serialize)]
pub struct Comparison {
    pub base: Measurement,
    pub result: Measurement,
    added: Evidence,
}

fn additions(base: &Evidence, result: &Evidence, moves: &BTreeMap<&str, &str>) -> Evidence {
    let mut added = Evidence::new();
    let original = BTreeMap::new();
    for (&measure, items) in result {
        if measure == Copies {
            continue;
        }
        let mut old = BTreeMap::new();
        for item in base.get(&measure).into_iter().flatten() {
            *old.entry(item.key(&original)).or_insert(0_usize) += 1;
        }
        for item in items {
            if let Some(count) = old.get_mut(&item.key(moves))
                && *count > 0
            {
                *count -= 1;
            } else {
                added.entry(measure).or_default().push(item.clone());
            }
        }
    }
    added
}

fn advisory(base: &str, revision: &str, added: &Evidence) -> Option<serde_json::Value> {
    (!added.is_empty()).then(|| {
        serde_json::json!({
            "version": VERSION, "base":base, "revision":revision, "added":added
        })
    })
}

impl Comparison {
    fn new(base: Measurement, result: Measurement, moves: &BTreeMap<&str, &str>) -> Self {
        let mut added = additions(&base.evidence, &result.evidence, moves);
        if base.complete()
            && result.complete()
            && let Some(items) = result.evidence.get(&Copies)
        {
            let new = copies::additions(&base, items, moves);
            if !new.is_empty() {
                added.insert(Copies, new);
            }
        }
        Self {
            base,
            result,
            added,
        }
    }

    pub(crate) fn note(&self) -> Option<serde_json::Value> {
        advisory(&self.base.revision, &self.result.revision, &self.added)
    }
}

/// Inspect one local commit without checking it out.
///
/// # Errors
/// Returns an error for incomplete history, invalid Git data or exceeded scan limits.
pub fn measure(root: &Path, revision: &str) -> Result<Measurement> {
    let scan = scan::Scan::new(root, scan::Budget::OPERATOR);
    scan.read(&scan.tree(revision)?)
}

/// Compare two commits within one time budget.
///
/// # Errors
/// Returns an error if either revision cannot be read or a scan budget is exhausted.
pub fn compare(root: &Path, base: &str, revision: &str) -> Result<Comparison> {
    compare_with(root, base, revision, scan::Budget::OPERATOR, || {})
}

fn compare_with(
    root: &Path,
    base: &str,
    revision: &str,
    budget: scan::Budget,
    small: impl FnOnce(),
) -> Result<Comparison> {
    let scan = scan::Scan::new(root, budget);
    let before = scan.tree(base)?;
    let after = scan.tree(revision)?;
    if before.small() && after.small() {
        small();
    }
    let base = scan.read(&before)?;
    let result = scan.read(&after)?;
    if !budget.operator {
        for item in [&base, &result] {
            if let Some(coverage) = &item.incomplete_coverage {
                anyhow::bail!(
                    "health copy window limit {}, skipped {} candidate visits. {}",
                    coverage.window_limit,
                    coverage.skipped_candidate_visits,
                    coverage.action
                );
            }
        }
    }
    let report = Comparison::new(base, result, &before.moves(&after));
    scan.remaining()?;
    Ok(report)
}

pub(crate) struct Partial {
    base: String,
    revision: String,
    reason: String,
    added: Evidence,
}

impl Partial {
    fn note(&self) -> serde_json::Value {
        let base = &self.base;
        let revision = &self.revision;
        serde_json::json!({
            "version":VERSION, "base":base, "revision":revision, "status":"partial",
            "reason":self.reason, "added":self.added,
            "not_compared":format!(
                "Whole-tree totals were not compared. No trend or queue sample was recorded. \
                 To measure everything, run health compare --base {base} --revision {revision} \
                 with its own {} s limit.", scan::Budget::OPERATOR.seconds
            )
        })
    }
}

pub(crate) enum RunReport {
    Full(Box<Comparison>),
    Changed(Partial),
}

impl RunReport {
    fn review_note(&self) -> Option<serde_json::Value> {
        match self {
            Self::Full(report) => report.note(),
            Self::Changed(report) => advisory(&report.base, &report.revision, &report.added),
        }
    }
}

fn compare_run(
    root: &Path,
    base: &str,
    revision: &str,
    small: impl FnOnce(),
    full: scan::Budget,
    changed: scan::Budget,
) -> Result<RunReport> {
    let reason = match compare_with(root, base, revision, full, small) {
        Ok(report) => return Ok(RunReport::Full(Box::new(report))),
        Err(error) => error.to_string(),
    };
    let scan = scan::Scan::new(root, changed);
    let added = scan.changed(base, revision).map_err(|error| {
        anyhow::anyhow!(
            "Full comparison failed ({reason}). Changed-files comparison failed ({error})"
        )
    })?;
    Ok(RunReport::Changed(Partial {
        base: base.into(),
        revision: revision.into(),
        reason,
        added,
    }))
}

// Start with verification. Large or still unknown trees get no extra time
// at review. Only a known small pair gets a short grace period.
pub(crate) struct Job {
    small: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<RunReport>>,
    started: std::time::Instant,
}

impl Job {
    pub(crate) fn start(root: &Path, changes: &crate::worktree::Changes) -> Self {
        let started = std::time::Instant::now();
        let path = root.to_path_buf();
        let base = changes.base.clone();
        let tested = changes.tested.clone();
        let (send, result) = mpsc::channel();
        let small = Arc::new(AtomicBool::new(false));
        let flag = small.clone();
        let control = crate::safety::beside_run();
        let _ = std::thread::Builder::new()
            .name("health".into())
            .spawn(move || {
                let _scope = crate::safety::install(control);
                let report = compare_run(
                    &path,
                    base.as_str(),
                    tested.as_str(),
                    || {
                        flag.store(true, Ordering::Release);
                    },
                    scan::Budget::RUN,
                    scan::Budget::CHANGED,
                );
                let _ = send.send(report);
            });
        Self {
            small,
            result,
            started,
        }
    }

    pub(crate) fn for_review(&self) -> Option<Result<RunReport>> {
        if self.small.load(Ordering::Acquire) {
            self.result
                .recv_timeout(std::time::Duration::from_millis(500))
                .ok()
        } else {
            self.result.try_recv().ok()
        }
    }

    pub(crate) fn review_note(early: Option<&Result<RunReport>>) -> Option<serde_json::Value> {
        early?.as_ref().ok()?.review_note()
    }

    pub(crate) fn skipped(
        base: &str,
        tested: &str,
        reason: impl std::fmt::Display,
    ) -> serde_json::Value {
        serde_json::json!({
            "version":VERSION, "base":base, "revision":tested, "status":"skipped",
            "reason":format!("{reason}. Retry with health compare --base {base} --revision {tested}")
        })
    }

    pub(crate) fn finish(
        &self,
        early: Option<Result<RunReport>>,
        base: &str,
        tested: &str,
    ) -> (Option<Comparison>, Option<serde_json::Value>) {
        let report = early.unwrap_or_else(|| match self.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => Err(anyhow::anyhow!(
                "scan still running after {} ms when review finished, no further wait allowed",
                self.started.elapsed().as_millis()
            )),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("background health worker unavailable"))
            }
        });
        match report {
            Ok(RunReport::Full(report)) => {
                let note = report.note();
                (Some(*report), note)
            }
            Ok(RunReport::Changed(report)) => (None, Some(report.note())),
            Err(error) => (None, Some(Self::skipped(base, tested, error))),
        }
    }
}
