//! Measure only the approved Git tree. Never follow a working copy's links.
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Settings, Tier};
use crate::workflow::{PolicyDocument, WorkflowError, WorktreeError, digest};
use crate::{git, secret_scan::sensitive_path};

#[derive(Serialize)]
pub(super) struct Facts<'a> {
    base: String,
    workflow: &'a str,
    task_size: Size,
    write_paths: &'a [PathBuf],
    files: usize,
    folders: usize,
    pub(super) sensitive_paths: usize,
    sensitive_digest: String,
}

#[derive(Clone, Copy, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Size {
    Small,
    Medium,
    Large,
}

impl Facts<'_> {
    pub(super) fn classify(&self) -> (Tier, Vec<&'static str>) {
        let (mut level, reason) = match self.task_size {
            Size::Small => (Tier::Economy, "small task"),
            Size::Medium => (Tier::Balanced, "medium task"),
            Size::Large => (Tier::Quality, "large task"),
        };
        let mut reasons = vec![reason];
        if self.workflow != "feature.v1" {
            level = level.max(Tier::Balanced);
            reasons.push("bug fix, refactoring or custom workflow");
        }
        if self.files > 12 || self.folders > 4 {
            level = Tier::Quality;
            reasons.push("more than twelve files or four folders");
        } else if self.files > 3 || self.folders > 1 {
            level = level.max(Tier::Balanced);
            reasons.push("more than three files or one folder");
        }
        if self.sensitive_paths > 0 {
            level = level.max(Tier::Balanced);
            reasons.push("sensitive scope requires balanced or higher");
        }
        (level, reasons)
    }
}

impl Settings {
    pub(super) fn sensitive(&self, path: &Path) -> bool {
        sensitive(path, &self.sensitive_paths)
    }
}

pub(crate) fn sensitive(path: &Path, prefixes: &[PathBuf]) -> bool {
    sensitive_path(path)
        || prefixes.iter().any(|prefix| path.starts_with(prefix))
        || path.iter().any(|part| {
            let name = part.to_string_lossy().to_ascii_lowercase();
            [
                "auth",
                "permission",
                "security",
                "credential",
                "password",
                "secret",
                "token",
                "migration",
            ]
            .iter()
            .any(|word| name.contains(word))
        })
}

impl Settings {
    pub(super) fn measure<'a>(
        &mut self,
        doc: &'a PolicyDocument,
        root: &Path,
        base: &str,
    ) -> Result<Facts<'a>, WorkflowError> {
        let revision = format!("{base}^{{commit}}");
        let base = git::text(
            root,
            &["rev-parse", "--verify", "--end-of-options", &revision],
        )
        .map_err(WorktreeError::from)?
        .trim()
        .to_owned();
        let tree = git::output(
            root,
            &["ls-tree", "-rz", "--full-tree", "--name-only", &base],
        )
        .map_err(WorktreeError::from)?;
        let mut files = BTreeSet::new();
        let mut folders = BTreeSet::<&Path>::new();
        for item in tree.split(|&b| b == 0) {
            let path = Path::new(OsStr::from_bytes(item));
            if doc.write_paths.iter().any(|p| path.starts_with(p)) {
                files.insert(path);
                if self.sensitive(path) {
                    self.expected.insert(path.to_owned());
                }
                folders.extend(
                    path.ancestors()
                        .skip(1)
                        .filter(|p| !p.as_os_str().is_empty()),
                );
            }
        }
        // Treat absent targets as proposed files. An explicit sensitive prefix
        // inside a writable directory counts even if it does not exist yet.
        for path in &doc.write_paths {
            folders.extend(
                path.ancestors()
                    .skip(1)
                    .filter(|p| !p.as_os_str().is_empty()),
            );
        }
        for path in &doc.write_paths {
            if !folders.contains(path.as_path()) {
                files.insert(path.as_path());
            }
            if self.sensitive(path) {
                self.expected.insert(path.clone());
            }
            self.expected.extend(
                self.sensitive_paths
                    .iter()
                    .filter(|p| p.starts_with(path))
                    .cloned(),
            );
        }
        // A deep file is not a wide change. Count only folders that hold files.
        let containing: BTreeSet<_> = files
            .iter()
            .filter_map(|path| path.parent())
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        Ok(Facts {
            base,
            workflow: doc.workflow.as_deref().unwrap_or("feature.v1"),
            task_size: self.task_size,
            write_paths: &doc.write_paths,
            files: files.len(),
            folders: containing.len(),
            sensitive_paths: self.expected.len(),
            sensitive_digest: digest(&serde_json::to_vec(&self.expected)?),
        })
    }
}
