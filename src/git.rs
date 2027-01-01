use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum GitError {
    #[error("could not run Git: {0}")]
    Execute(#[from] std::io::Error),
    #[error("Git {command} failed: {status}")]
    Failed { command: String, status: ExitStatus },
    #[error("Git returned non-UTF-8 data where text was required: {0}")]
    Encoding(#[from] std::string::FromUtf8Error),
    #[error("Git returned an invalid or unresolved Git link")]
    InvalidLink,
}

pub(crate) fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
        ]);
    command
}

pub(crate) fn output(root: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let output = command(root)
        .arg("--literal-pathspecs")
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(GitError::Failed {
            command: args.first().copied().unwrap_or_default().to_owned(),
            status: output.status,
        });
    }
    Ok(output.stdout)
}

pub(crate) fn text(root: &Path, args: &[&str]) -> Result<String, GitError> {
    Ok(String::from_utf8(output(root, args)?)?)
}

// Both ls-tree and ls-files separate the metadata from the literal path with the first tab.
// Decode only Git links so unrelated filenames need not be UTF-8.
fn links(root: &Path, args: &[&str]) -> Result<BTreeSet<(String, String)>, GitError> {
    let entries = output(root, args)?;
    let mut links = BTreeSet::new();
    for entry in entries.split(|byte| *byte == 0) {
        let Some(link) = entry.strip_prefix(b"160000 ") else {
            continue;
        };
        let link = String::from_utf8(link.to_vec())?;
        let (fields, path) = link.split_once('\t').ok_or(GitError::InvalidLink)?;
        let oid = fields
            .strip_prefix("commit ")
            .or_else(|| fields.strip_suffix(" 0"))
            .ok_or(GitError::InvalidLink)?;
        links.insert((path.to_owned(), oid.to_owned()));
    }
    Ok(links)
}

/// Only unchanged, empty Git links outside the write scope may remain in a task checkout.
/// Compare the outer repository's index and trees without consulting a nested repository.
pub(crate) fn invalid_link(
    root: &Path,
    revisions: &[&str],
    allowed: &[PathBuf],
) -> Result<Option<PathBuf>, GitError> {
    let index = links(root, &["ls-files", "--stage", "-z"])?;
    for revision in revisions {
        let tree = links(root, &["ls-tree", "-rz", revision])?;
        if let Some((path, _)) = index.symmetric_difference(&tree).next() {
            return Ok(Some(path.into()));
        }
    }
    for (name, _) in index {
        let path = PathBuf::from(name);
        if allowed
            .iter()
            .any(|scope| path.starts_with(scope) || scope.starts_with(&path))
        {
            return Ok(Some(path));
        }
        // Refuse symlinks before reading the directory, including in its parents.
        let mut directory = root.to_owned();
        for part in &path {
            directory.push(part);
            if !fs::symlink_metadata(&directory).is_ok_and(|meta| meta.is_dir()) {
                return Ok(Some(path));
            }
        }
        if !fs::read_dir(directory).is_ok_and(|mut entries| entries.next().is_none()) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

pub(crate) fn is_clean(root: &Path, revisions: &[&str]) -> Result<bool, GitError> {
    Ok(invalid_link(root, revisions, &[])?.is_none() && status(root)?.is_empty())
}

/// List changed and untracked files without running Git inside a nested repository.
///
/// The checkout may hold a repository whose own configuration names programs to run. A flag is
/// needed because a `.gitmodules` file in the checkout can override the configuration setting.
pub(crate) fn status(root: &Path) -> Result<String, GitError> {
    text(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
        ],
    )
}
