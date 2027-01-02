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
    #[error("Git filter configuration cannot be safely overridden")]
    FilterConfig,
    #[error(
        "Git LFS files require a configured LFS driver and the exact name \"lfs\" in allowed_git_filters in factory.json before claiming this task"
    )]
    Lfs,
}

pub(crate) fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_CONFIG")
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

#[cfg(unix)]
use crate::safety::allows_git_filter as allowed;

#[cfg(not(unix))]
fn allowed(_: &str) -> bool {
    false
}

// Discover the effective configuration with the same directory, environment
// and Git administration paths as the operation. Never copy driver commands.
fn filters(mut config: Command) -> Result<BTreeSet<String>, GitError> {
    let result = config
        .args(["config", "--null", "--name-only", "--list"])
        .output()?;
    if !result.status.success() {
        return Err(GitError::Failed {
            command: "config".into(),
            status: result.status,
        });
    }
    let mut names = BTreeSet::new();
    for key in result.stdout.split(|&b| b == 0) {
        let Some(rest) = key.strip_prefix(b"filter.") else {
            continue;
        };
        let rest = std::str::from_utf8(rest).map_err(|_| GitError::FilterConfig)?;
        if let Some((name, "clean" | "smudge" | "process" | "required")) = rest.rsplit_once('.') {
            // Git parses the first '=' as the start of the value in -c.
            if name.contains('=') {
                return Err(GitError::FilterConfig);
            }
            names.insert(name.to_owned());
        }
    }
    Ok(names)
}

pub(crate) fn guarded(make: impl Fn() -> Command, args: &[&str]) -> Result<Command, GitError> {
    let mut cmd = make();
    let (options, rest) =
        args.split_at(args.iter().take_while(|arg| arg.starts_with("--")).count());
    let Some((&action, paths)) = rest.split_first() else {
        return Err(GitError::FilterConfig);
    };
    // Object and metadata reads never convert worktree contents.
    if !matches!(
        action,
        "rev-parse"
            | "rev-list"
            | "ls-tree"
            | "ls-files"
            | "cat-file"
            | "merge-base"
            | "for-each-ref"
            | "check-ref-format"
            | "config"
            | "init"
            | "remote"
    ) {
        for name in filters(make())? {
            if !allowed(&name) {
                for setting in ["clean=", "smudge=", "process=", "required=false"] {
                    cmd.arg("-c").arg(format!("filter.{name}.{setting}"));
                }
            }
        }
    }
    cmd.args(options).arg(action);
    if matches!(action, "diff" | "show" | "log") {
        for flag in ["--no-ext-diff", "--no-textconv"] {
            if !paths
                .iter()
                .take_while(|&&arg| arg != "--")
                .any(|&arg| arg == flag)
            {
                cmd.arg(flag);
            }
        }
    }
    cmd.args(paths);
    Ok(cmd)
}

#[cfg(unix)]
fn lfs_configured(root: &Path) -> Result<bool, GitError> {
    let setting = |key: &str| -> Result<Option<bool>, GitError> {
        let result = command(root).args(["config", "--get", key]).output()?;
        match result.status.code() {
            Some(0) => Ok(Some(!result.stdout.trim_ascii().is_empty())),
            Some(1) => Ok(None),
            _ => Err(GitError::Failed {
                command: "config".into(),
                status: result.status,
            }),
        }
    };
    // Git ignores clean and smudge when process is present, even if it is empty.
    if let Some(ready) = setting("filter.lfs.process")? {
        return Ok(ready);
    }
    Ok(setting("filter.lfs.clean")? == Some(true) && setting("filter.lfs.smudge")? == Some(true))
}

#[cfg(unix)]
pub(crate) fn check_lfs(root: &Path, base: &str) -> Result<(), GitError> {
    use std::io::{Seek, Write};
    // Resolve attributes from the approved tree, including nested rules and
    // macros. A host with LFS installed need not use LFS in every repository.
    let paths = output(root, &["ls-tree", "-rz", "--name-only", base])?;
    let mut input = tempfile::tempfile()?;
    input.write_all(&paths)?;
    input.rewind()?;
    let attrs = command(root)
        .args([
            "check-attr",
            &format!("--source={base}"),
            "--stdin",
            "-z",
            "filter",
        ])
        .stdin(input)
        .output()?;
    if !attrs.status.success() {
        return Err(GitError::Failed {
            command: "check-attr".into(),
            status: attrs.status,
        });
    }
    if attrs
        .stdout
        .split(|&b| b == 0)
        .skip(2)
        .step_by(3)
        .any(|value| value == b"lfs")
        && (!allowed("lfs") || !lfs_configured(root)?)
    {
        return Err(GitError::Lfs);
    }
    Ok(())
}

pub(crate) fn output(root: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let output = guarded(
        || {
            let mut cmd = command(root);
            cmd.arg("--literal-pathspecs");
            cmd
        },
        args,
    )?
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
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
        ],
    )
}
