//! Count the complete change from the approved base, including all repairs.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::io::{Seek, Write};
use std::path::Path;
use std::process::Command;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use super::{Inputs, Round, WorkflowError};
use crate::context::selection;
use crate::git::{self, GitError};
use crate::review::{Finding, RecordedFinding, ReportedFinding, Severity};
use crate::run::RunId;
use crate::store::{SIZE_VERSION, Store, StoreError, schema_version};
use crate::worktree::{Changes, WorktreeError};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) target: Option<Bounds>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<Bounds>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bounds {
    #[serde(skip_serializing_if = "Option::is_none")]
    lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<usize>,
}

impl Bounds {
    pub(super) fn exceeded(self, lines: u64, files: usize) -> bool {
        self.lines.is_some_and(|n| lines > n) || self.files.is_some_and(|n| files > n)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Excluded {
    lines: u64,
    files: usize,
    paths: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct FileSize {
    path: String,
    lines: u64,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Report {
    revision: String,
    lines: u64,
    files: usize,
    largest: Vec<FileSize>,
    generated: Excluded,
    lockfiles: Excluded,
    binary: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<Bounds>,
    exceeded_limit: bool,
}

fn output(command: &mut Command) -> Result<String, WorktreeError> {
    let result = command.output().map_err(GitError::from)?;
    if !result.status.success() {
        return Err(GitError::Failed {
            command: "change size".into(),
            status: result.status,
        }
        .into());
    }
    Ok(String::from_utf8(result.stdout).map_err(GitError::from)?)
}

// Read only the repository's objects. A private Git directory keeps local
// drivers, info/attributes, the index and the proposed .gitattributes out.
fn diff(root: &Path, changes: &Changes) -> Result<(String, BTreeSet<String>), WorkflowError> {
    let dir = tempfile::tempdir()?;
    let base = changes.base.as_str();
    let objects = crate::worktree::common_directory(root)?.join("objects");
    let command = || {
        let mut cmd = git::command(dir.path());
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CONFIG_COUNT", "0")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_ATTR_SOURCE")
            .args([
                "--no-replace-objects",
                "-c",
                "core.attributesFile=/dev/null",
            ]);
        cmd
    };
    let format = if base.len() == 64 { "sha256" } else { "sha1" };
    output(command().args([
        "init",
        "-q",
        "--bare",
        "--template=",
        &format!("--object-format={format}"),
    ]))?;
    let read = || {
        let mut cmd = command();
        cmd.env("GIT_OBJECT_DIRECTORY", &objects);
        cmd
    };
    let stats = output(read().arg(format!("--attr-source={base}")).args([
        "diff",
        "--numstat",
        "-z",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--diff-algorithm=myers",
        "--no-indent-heuristic",
        "--no-color",
        "--submodule=short",
        base,
        changes.tested.as_str(),
        "--",
    ]))?;
    let mut paths = tempfile::tempfile()?;
    for path in &changes.files {
        paths.write_all(path.as_os_str().as_encoded_bytes())?;
        paths.write_all(&[0])?;
    }
    paths.rewind()?;
    let attrs = output(
        read()
            .args([
                "check-attr",
                &format!("--source={base}"),
                "-z",
                "--stdin",
                "linguist-generated",
            ])
            .stdin(paths),
    )?;
    let mut fields = attrs.split_terminator('\0');
    let mut generated = BTreeSet::new();
    for path in &changes.files {
        let name = fields.next().ok_or(WorktreeError::InvalidStatus)?;
        if Path::new(name) != path || fields.next() != Some("linguist-generated") {
            return Err(WorktreeError::InvalidStatus.into());
        }
        if matches!(
            fields.next().ok_or(WorktreeError::InvalidStatus)?,
            "set" | "true"
        ) {
            generated.insert(name.to_owned());
        }
    }
    Ok((stats, generated))
}

impl Report {
    fn measure(root: &Path, changes: &Changes, settings: &Settings) -> Result<Self, WorkflowError> {
        let (stats, mut generated) = diff(root, changes)?;
        generated.extend(selection::generated_at_base(
            root,
            changes.base.as_str(),
            &changes.files,
        )?);
        let mut report = Self {
            revision: changes.tested.as_str().to_owned(),
            limit: settings.limit,
            ..Self::default()
        };
        let mut seen = BTreeSet::new();
        for record in stats.split_terminator('\0') {
            let mut fields = record.splitn(3, '\t');
            let (Some(added), Some(deleted), Some(path)) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err(WorktreeError::InvalidStatus.into());
            };
            if !seen.insert(Path::new(path)) {
                return Err(WorktreeError::InvalidStatus.into());
            }
            let lines = if (added, deleted) == ("-", "-") {
                report.binary.push(path.to_owned());
                0
            } else {
                added
                    .parse::<u64>()
                    .ok()
                    .and_then(|n| n.checked_add(deleted.parse().ok()?))
                    .ok_or(WorktreeError::InvalidStatus)?
            };
            let excluded = match selection::name_exclusion(path) {
                Some("lock") => Some(&mut report.lockfiles),
                Some("generated") => Some(&mut report.generated),
                _ if generated.contains(path) => Some(&mut report.generated),
                _ => None,
            };
            if let Some(group) = excluded {
                group.files += 1;
                group.lines += lines;
                group.paths.push(path.to_owned());
            } else {
                report.files += 1;
                report.lines += lines;
                report.largest.push(FileSize {
                    path: path.to_owned(),
                    lines,
                });
            }
        }
        if seen.len() != changes.files.len()
            || changes.files.iter().any(|p| !seen.contains(p.as_path()))
        {
            return Err(WorktreeError::InvalidStatus.into());
        }
        report.largest.sort_by_key(|file| Reverse(file.lines));
        report.largest.truncate(5);
        report.exceeded_limit = settings
            .limit
            .is_some_and(|limit| limit.exceeded(report.lines, report.files));
        Ok(report)
    }
}

impl Store {
    pub(crate) fn change_size(&self, run: RunId) -> rusqlite::Result<Option<Report>> {
        if schema_version(&self.connection)? < SIZE_VERSION {
            return Ok(None);
        }
        self.connection
            .query_row(
                "SELECT report FROM change_sizes WHERE run_id=?1",
                [run.get()],
                |row| {
                    serde_json::from_str(&row.get::<_, String>(0)?).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })
                },
            )
            .optional()
    }

    pub(super) fn record_size(
        &self,
        input: &Inputs<'_>,
        root: &Path,
        changes: &Changes,
    ) -> Result<(), WorkflowError> {
        let Some(settings) = &input.policy.document.change_size else {
            return Ok(());
        };
        let report = Report::measure(root, changes, settings)?;
        let json = serde_json::to_string(&report)?;
        input.scanner().check("change size", &json)?;
        self.connection
            .execute(
                "INSERT INTO change_sizes(run_id,report) VALUES(?1,?2)
             ON CONFLICT(run_id) DO UPDATE SET report=excluded.report",
                (input.run.get(), json),
            )
            .map_err(StoreError::from)?;
        Ok(())
    }
}

impl Round<'_> {
    pub(super) fn size_finding(&self, revision: &str) -> Result<Option<Finding>, WorkflowError> {
        let Some(limit) = self
            .input
            .policy
            .document
            .change_size
            .as_ref()
            .and_then(|s| s.limit)
        else {
            return Ok(None);
        };
        let report = self
            .store
            .change_size(self.input.run)
            .map_err(StoreError::from)?
            .filter(|r| r.revision == revision)
            .ok_or(WorkflowError::ReviewMismatch)?;
        if !limit.exceeded(report.lines, report.files) {
            return Ok(None);
        }
        let summary = format!(
            "{} changed lines in {} files exceed the review limit {}. Largest files: {}",
            report.lines,
            report.files,
            serde_json::to_string(&limit)?,
            serde_json::to_string(&report.largest)?
        );
        let details = ReportedFinding {
            category: "change_size".into(),
            severity: Severity::Major,
            file: None,
            line: None,
            summary,
            failure_scenario: "A large change can hide mistakes during review.".into(),
            suggested_fix: "Split the work into independently usable slices or explicitly accept this revision with a reason.".into(),
        };
        Ok(Some(Finding::Structured(RecordedFinding {
            id: "change-size".into(),
            anchored: false,
            reviewers: Vec::new(),
            details,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_dimension_can_hold_the_change_but_equality_passes() -> anyhow::Result<()> {
        let bounds: Bounds = serde_json::from_str(r#"{"lines":20,"files":2}"#)?;
        assert!(!bounds.exceeded(20, 2));
        assert!(bounds.exceeded(21, 1));
        assert!(bounds.exceeded(0, 3));
        let files: Bounds = serde_json::from_str(r#"{"files":1}"#)?;
        assert!(!files.exceeded(1000, 1));
        Ok(())
    }
}
