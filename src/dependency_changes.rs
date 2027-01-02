//! Compare dependency declarations and resolutions without running package managers.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    git,
    handoff::Revision,
    review::{Finding, Findings, RecordedFinding, ReportedFinding, Severity},
    secret_scan::{ScanError, Scanner},
    workflow::WorkflowError,
    worktree::{Changes, WorktreeError},
};

mod decisions;
pub(crate) mod locks;
mod pnpm;
mod readers;

const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "lowercase")]
enum Ecosystem {
    Cargo,
    Npm,
    Composer,
}

impl Ecosystem {
    // Manifest first, followed by all lock files that can resolve its dependencies.
    fn files(self) -> &'static [&'static str] {
        match self {
            Self::Cargo => &["Cargo.toml", "Cargo.lock"],
            Self::Npm => &[
                "package.json",
                "package-lock.json",
                "npm-shrinkwrap.json",
                "pnpm-lock.yaml",
            ],
            Self::Composer => &["composer.json", "composer.lock"],
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Policy {
    #[serde(default)]
    allow: Vec<Allowed>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Allowed {
    ecosystem: Ecosystem,
    name: String,
    version: String,
}

impl Policy {
    pub(crate) fn valid(&self) -> bool {
        self.allow.iter().all(|rule| {
            [&rule.name, &rule.version].into_iter().all(|field| {
                !field.is_empty()
                    && field.len() <= 128
                    && field.trim() == field.as_str()
                    && !field.chars().any(char::is_control)
            })
        })
    }

    fn allows(&self, ecosystem: Ecosystem, name: &str, version: &str) -> bool {
        self.allow
            .iter()
            .any(|rule| rule.ecosystem == ecosystem && rule.name == name && rule.version == version)
    }
}

#[derive(Default)]
pub(crate) struct Report {
    pub(crate) held: bool,
    pub(crate) summary: String,
    pub(crate) proposal: Option<Vec<u8>>,
    unsupported: bool,
    indirect: usize,
    omitted: usize,
    script_signals: usize,
}

impl Report {
    // Use the console's normal findings format. A pre-gate hold has no review receipt.
    pub(crate) fn findings(&self, revision: &Revision) -> Findings {
        let finding = ReportedFinding {
            severity: Severity::Critical,
            category: "dependency-change".into(),
            file: None,
            line: None,
            summary: format!("Dependency changes require a decision at {}", revision.as_str()),
            failure_scenario: format!("Installation may execute unreviewed code.\n{}", self.summary),
            suggested_fix: if self.unsupported {
                "Correct the unsupported format before retrying. This decision cannot authorize a rerun."
            } else {
                "Inspect the full dependency diff, then use run finding accept or reject with a reason and start a fresh run."
            }.into(),
        };
        Findings {
            dismissed: Vec::new(),
            owner_choices: std::collections::BTreeMap::new(),
            same_adapter_review: None,
            summary: "Dependency hold before gates. This revision has not passed review.".into(),
            findings: vec![Finding::Structured(RecordedFinding::from_report(
                finding,
                |_| false,
            ))],
            blocking_findings: Some(1),
            criteria: BTreeMap::new(),
        }
    }

    fn add(&mut self, message: &str, hold: bool) {
        self.held |= hold;
        if self.summary.len() + message.len() > 12 * 1024 {
            self.omitted += 1;
            return;
        }
        self.summary.push_str(message);
        self.summary.push('\n');
    }

    fn finish(&mut self) {
        if self.omitted > 0 {
            let _ = writeln!(self.summary, "{} more changes omitted.", self.omitted);
        }
        if !self.summary.is_empty() {
            let _ = write!(
                self.summary,
                "{} new indirect packages. {} changed entries show scripts or plugins. Unless shown, install and build scripts, licence, age, maintainers, known faults and existing alternatives are unknown. This check performed no network lookup, package fetch or audit.",
                self.indirect, self.script_signals
            );
        }
    }
}

fn field(text: &str) -> String {
    let mut escaped = text.chars().flat_map(char::escape_default);
    let mut result: String = escaped.by_ref().take(128).collect();
    if escaped.next().is_some() {
        result.push_str("...");
    }
    result
}

#[derive(Default, PartialEq)]
struct Package {
    version: String,
    source: String,
    checksum: Option<String>,
    scripts: String,
    metadata: String,
    // Keep changes to dependency options visible even at the same version.
    options: Value,
}

#[derive(Default)]
struct Snapshot {
    packages: BTreeMap<String, Vec<Package>>,
    controls: BTreeMap<String, Value>,
}

impl Snapshot {
    fn insert(&mut self, name: &str, package: Package) -> Option<()> {
        if name.is_empty() || package.version.is_empty() {
            return None;
        }
        self.packages
            .entry(name.to_owned())
            .or_default()
            .push(package);
        Some(())
    }
}

fn identify(name: &str) -> Option<Ecosystem> {
    [Ecosystem::Cargo, Ecosystem::Npm, Ecosystem::Composer]
        .into_iter()
        .find(|eco| eco.files().contains(&name))
}

pub(crate) fn assess(
    root: &Path,
    changes: &Changes,
    policy: &Policy,
    scanner: Scanner<'_>,
) -> Result<Report, WorkflowError> {
    let mut groups = BTreeMap::<_, BTreeSet<_>>::new();
    for path in &changes.files {
        if let Some(name) = path.file_name().and_then(|name| name.to_str())
            && let Some(eco) = identify(name)
            && let Some(dir) = path.parent()
        {
            groups.entry((dir, eco)).or_default().insert(name);
        }
    }
    let mut report = Report::default();
    if groups.is_empty() {
        return Ok(report);
    }
    let mut proposal = Sha256::new();
    for ((dir, eco), files) in groups {
        let manifest = eco.files()[0];
        let direct = files.contains(manifest);
        if !direct || files.len() == 1 {
            let reason = if direct {
                "manifest changed without lock file"
            } else {
                "lock file changed without manifest"
            };
            let location = dir.join(manifest);
            let location = location.to_str().ok_or(WorktreeError::UnsupportedPath)?;
            scanner.check("dependency path", location)?;
            report.add(&format!("{}: {reason}", field(location)), true);
        }
        let mut names = BTreeSet::new();
        for &name in eco.files() {
            let path = dir.join(name);
            let path = path.to_str().ok_or(WorktreeError::UnsupportedPath)?;
            scanner.check("dependency path", path)?;
            let after = read(root, &changes.tested, path, name, scanner, &mut proposal)?;
            if name == manifest
                && let Some(snapshot) = &after
            {
                names.extend(snapshot.packages.keys().cloned());
            }
            let before = if files.contains(name) {
                read(root, &changes.base, path, name, scanner, &mut proposal)?
            } else if after.is_some() {
                continue;
            } else {
                None
            };
            let (Some(before), Some(after)) = (before, after) else {
                report.unsupported = true;
                report.add(
                    &format!("{}: unsupported or invalid dependency format", field(path)),
                    true,
                );
                continue;
            };
            let file = Comparison {
                eco,
                path,
                manifest: name == manifest,
                direct: &names,
                policy,
            };
            file.compare(before, after, &mut report);
        }
    }
    if !report.unsupported {
        report.proposal = Some(proposal.finalize().to_vec());
    }
    report.finish();
    scanner.check("dependency-assessment.json", &report.summary)?;
    Ok(report)
}

// An absent side of an addition or deletion is empty. A malformed object is never empty.
fn read(
    root: &Path,
    revision: &Revision,
    path: &str,
    name: &str,
    scanner: Scanner<'_>,
    proposal: &mut Sha256,
) -> Result<Option<Snapshot>, WorkflowError> {
    // Bind decisions to complete, untruncated inputs, including unchanged partner
    // files. Paths distinguish ecosystems. Unrelated code and commit IDs do not enter the key.
    proposal.update(path.as_bytes());
    proposal.update([0]);
    let entry = git::text(root, &["ls-tree", "-zl", revision.as_str(), "--", path])
        .map_err(WorktreeError::from)?;
    if entry.is_empty() {
        proposal.update([0]);
        return Ok(Some(Snapshot::default()));
    }
    let size = entry
        .split_once('\t')
        .and_then(|(meta, _)| meta.split_ascii_whitespace().nth(3))
        .and_then(|size| size.parse::<usize>().ok());
    if !entry.starts_with("100") || size.is_none_or(|size| size > MAX_FILE_BYTES) {
        return Ok(None);
    }
    let bytes = git::output(
        root,
        &["cat-file", "blob", &format!("{}:{path}", revision.as_str())],
    )
    .map_err(WorktreeError::from)?;
    let Some(value) = decode(name, &bytes) else {
        return Ok(None);
    };
    scan(&value, scanner)?;
    proposal.update([1]);
    proposal.update(Sha256::digest(serde_json::to_vec(&value)?));
    Ok(readers::parse(name, &value))
}

fn decode(name: &str, bytes: &[u8]) -> Option<Value> {
    if bytes.len() > MAX_FILE_BYTES {
        return None;
    }
    match name {
        "Cargo.toml" | "Cargo.lock" => toml::from_slice(bytes).ok(),
        "pnpm-lock.yaml" => pnpm::parse(std::str::from_utf8(bytes).ok()?),
        _ => serde_json::from_slice(bytes).ok(),
    }
}

fn scan(value: &Value, scanner: Scanner<'_>) -> Result<(), ScanError> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                scanner.check("dependency field", key)?;
                scan(child, scanner)?;
            }
        }
        Value::Array(values) => {
            for child in values {
                scan(child, scanner)?;
            }
        }
        Value::String(text) => scanner.check("dependency field", text)?,
        _ => {}
    }
    Ok(())
}

struct Comparison<'a> {
    eco: Ecosystem,
    path: &'a str,
    manifest: bool,
    direct: &'a BTreeSet<String>,
    policy: &'a Policy,
}

// A registry tarball URL often embeds the release number in its filename.
// Keep the scheme, host and directory exact, even on a version update.
fn same_release_url(old: &Package, new: &Package) -> bool {
    let Some((base, file)) = old.source.rsplit_once('/') else {
        return false;
    };
    let Some((other_base, other_file)) = new.source.rsplit_once('/') else {
        return false;
    };
    let Some((prefix, suffix)) = file.split_once(&old.version) else {
        return false;
    };
    base == other_base
        && base.starts_with("https://")
        && other_file
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            == Some(new.version.as_str())
}

impl Comparison<'_> {
    fn compare(&self, mut before: Snapshot, after: Snapshot, report: &mut Report) {
        let path = field(self.path);
        let start = report.summary.len();
        for (control, value) in &after.controls {
            if before.controls.get(control) != Some(value) {
                report.add(&format!("{path}: {} changed", field(control)), true);
            }
        }
        for control in before.controls.keys() {
            if !after.controls.contains_key(control) {
                report.add(&format!("{path}: {} removed", field(control)), true);
            }
        }
        for (name, mut packages) in after.packages {
            let mut old = before.packages.remove(&name).unwrap_or_default();
            // Match unchanged instances first. A lock can contain several versions of one name.
            packages.retain(|pkg| {
                if let Some(index) = old.iter().position(|item| item == pkg) {
                    old.swap_remove(index);
                    return false;
                }
                true
            });
            for package in packages {
                let previous = old
                    .iter()
                    .position(|item| item.version == package.version)
                    .or_else(|| old.len().checked_sub(1))
                    .map(|index| old.swap_remove(index));
                self.changed(&name, &package, previous.as_ref(), report);
            }
            if !old.is_empty() {
                before.packages.insert(name, old);
            }
        }
        for (name, packages) in before.packages {
            for package in packages {
                report.add(
                    &format!(
                        "{path}: removed {} {}",
                        field(&name),
                        field(&package.version)
                    ),
                    true,
                );
            }
        }
        if !self.manifest && start == report.summary.len() {
            report.add(
                &format!("{path}: lock changes outside recognized package details"),
                true,
            );
        }
    }

    fn changed(
        &self,
        name: &str,
        package: &Package,
        previous: Option<&Package>,
        report: &mut Report,
    ) {
        if !package.scripts.is_empty() {
            report.script_signals += 1;
        }
        let source_changed = previous
            .is_some_and(|old| old.source != package.source && !same_release_url(old, package));
        let allowed = self.policy.allows(self.eco, name, &package.version)
            && !matches!(package.version.as_str(), "unknown" | "workspace" | "link")
            && !source_changed
            && previous.is_none_or(|old| old.version != package.version);
        let change = if let Some(old) = previous {
            if old.version == package.version {
                "changed".to_owned()
            } else {
                format!("version {} ->", field(&old.version))
            }
        } else if self.manifest {
            "new direct".to_owned()
        } else if self.direct.contains(name) {
            "new resolution".to_owned()
        } else {
            report.indirect += 1;
            if report.indirect > 20 {
                report.held |= !allowed;
                report.omitted += 1;
                return;
            }
            "new indirect".to_owned()
        };
        let mut message = format!(
            "{}: {change} {} {}",
            field(self.path),
            field(name),
            field(&package.version)
        );
        if source_changed {
            message.push_str(", changed source or registry");
        }
        if previous.is_some_and(|old| old.checksum != package.checksum) {
            message.push_str(", changed checksum");
        }
        if !package.source.is_empty() {
            let kind = if package.source.starts_with("git")
                || package.source.starts_with("vcs:")
                || package
                    .source
                    .rsplit_once('.')
                    .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("git"))
            {
                "git"
            } else if ["file:", "link:", "path:", "workspace:", "./", "../", "/"]
                .iter()
                .any(|prefix| package.source.starts_with(*prefix))
            {
                "path"
            } else {
                "registry or URL"
            };
            let _ = write!(message, ", {kind} source");
        }
        if self.eco == Ecosystem::Cargo {
            message.push_str(", build scripts unknown");
        }
        if !package.scripts.is_empty() {
            let _ = write!(message, ", {}", field(&package.scripts));
        }
        if !package.metadata.is_empty() {
            let _ = write!(message, ", {}", field(&package.metadata));
        }
        if allowed {
            message.push_str(" (allowed)");
        }
        report.add(&message, !allowed);
    }
}

#[cfg(test)]
#[path = "dependency_changes_tests.rs"]
mod tests;
