//! Allocate a single writer for a repository and inspect its actual changes.

#[cfg(unix)]
mod links;
#[cfg(unix)]
mod scope;

use std::fs::{self, File, OpenOptions};
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use thiserror::Error;

use crate::{
    git::{self, GitError},
    handoff::{HandoffError, Revision},
    run::RunId,
};

#[derive(Debug, Error)]
pub enum WorktreeError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Revision(#[from] HandoffError),
    #[error("could not prepare the Factory worktree directory: {0}")]
    Directory(#[source] std::io::Error),
    #[error("another local Factory writer holds this repository: {0}")]
    Writer(#[source] std::fs::TryLockError),
    #[error("Factory worktrees must live outside the source checkout")]
    InsideSource,
    #[error("expected a Git checkout root at {}", .0.display())]
    Source(PathBuf),
    #[error("the patch must be valid UTF-8")]
    InvalidPatch,
    #[error("worktree paths must be valid UTF-8")]
    UnsupportedPath,
    #[error("worktree contains uncommitted changes")]
    Dirty,
    #[error("worktree HEAD no longer matches the expected detached revision")]
    UnexpectedHead,
    #[error("worktree contains a change outside the approved paths: {}", .0.display())]
    OutOfScope(PathBuf),
    #[error("tracked symlink {} is absolute, unresolved or outside the checkout. Use a relative link to an existing checkout path", .0.display())]
    UnsafeLink(PathBuf),
    #[error("an ignored file reachable through a tracked link changed or cannot be checked: {}", .0.display())]
    IgnoredTarget(PathBuf),
    #[error("the implementation created a Git repository inside the checkout: {}", .0.display())]
    NestedRepository(PathBuf),
    #[error("a Git link must be empty, unchanged and outside the approved paths: {}", .0.display())]
    GitLink(PathBuf),
    #[error("the implementation produced no changed files")]
    NoChanges,
    #[error("the Git status response was invalid")]
    InvalidStatus,
}

pub struct Worktree {
    path: PathBuf,
    base: Revision,
    git_file: Vec<u8>,
    _writer: RepositoryWriter,
}

pub(crate) struct RepositoryWriter {
    pinned: Option<Revision>,
    source: PathBuf,
    file: File,
}

impl RepositoryWriter {
    pub(crate) fn acquire_at(
        source: &Path,
        pinned: Option<Revision>,
    ) -> Result<Self, WorktreeError> {
        let mut writer = Self::acquire(source)?;
        writer.pinned = pinned;
        Ok(writer)
    }

    pub(crate) fn acquire(source: &Path) -> Result<Self, WorktreeError> {
        let source = source.canonicalize().map_err(WorktreeError::Directory)?;
        let root = git::text(&source, &["rev-parse", "--show-toplevel"])?;
        if Path::new(root.trim_end_matches(['\r', '\n'])) != source {
            return Err(WorktreeError::Source(source));
        }
        let lock_path = common_directory(&source)?.join("metaphor-factory-writer.lock");
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .map_err(WorktreeError::Directory)?;
        file.try_lock().map_err(WorktreeError::Writer)?;
        Ok(Self {
            source,
            file,
            pinned: None,
        })
    }
}

impl Drop for RepositoryWriter {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Serialize)]
pub struct Changes {
    pub base: Revision,
    pub tested: Revision,
    pub files: Vec<PathBuf>,
}

impl Changes {
    pub(crate) fn between(
        root: &Path,
        base: &Revision,
        tested: Revision,
    ) -> Result<Self, WorktreeError> {
        git::output(
            root,
            &[
                "merge-base",
                "--is-ancestor",
                base.as_str(),
                tested.as_str(),
            ],
        )?;
        let names = git::text(
            root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-renames",
                "--name-only",
                "-z",
                base.as_str(),
                tested.as_str(),
                "--",
            ],
        )?;
        Ok(Self {
            base: base.clone(),
            tested,
            files: names.split_terminator('\0').map(PathBuf::from).collect(),
        })
    }
}

/// Resolve Git's common directory so linked worktrees share the same writer key.
///
/// # Errors
/// Returns an error for an unreadable or invalid Git directory.
pub fn common_directory(source: &Path) -> Result<PathBuf, WorktreeError> {
    let common = git::text(
        source,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Path::new(common.trim_end_matches(['\r', '\n']))
        .canonicalize()
        .map_err(WorktreeError::Directory)
}

impl Worktree {
    /// Allocate a detached worktree from the current source revision and hold its writer lease.
    /// Keep the returned handle through implementation, verification, and review.
    ///
    /// # Errors
    /// Returns an error if the source is not a Git root, allocation fails, or a writer already owns it.
    pub fn allocate(source: &Path, directory: &Path, id: RunId) -> Result<Self, WorktreeError> {
        let writer = RepositoryWriter::acquire(source)?;
        Self::allocate_with_writer(writer, directory, id)
    }

    pub(crate) fn allocate_with_writer(
        writer: RepositoryWriter,
        directory: &Path,
        id: RunId,
    ) -> Result<Self, WorktreeError> {
        Self::allocate_at(writer, directory, id, None, false)
    }

    pub(crate) fn allocate_at(
        writer: RepositoryWriter,
        directory: &Path,
        id: RunId,
        revision_override: Option<&Revision>,
        replace_missing: bool,
    ) -> Result<Self, WorktreeError> {
        let source = &writer.source;
        // Resolve the nearest existing ancestor before creation so a directory symlink
        // cannot redirect state writes inside the approved source checkout.
        let inside = directory
            .ancestors()
            .find(|parent| parent.exists())
            .map(Path::canonicalize)
            .transpose()
            .map_err(WorktreeError::Directory)?
            .is_some_and(|parent| parent.starts_with(source));
        if inside {
            return Err(WorktreeError::InsideSource);
        }
        fs::create_dir_all(directory).map_err(WorktreeError::Directory)?;
        let directory = directory.canonicalize().map_err(WorktreeError::Directory)?;
        if directory.starts_with(source) {
            return Err(WorktreeError::InsideSource);
        }
        let base = writer.pinned.clone().map_or_else(|| revision(source), Ok)?;
        let start = revision_override.unwrap_or(&base);
        let path = directory.join(format!("run-{}", id.get()));
        let mut add = vec!["worktree", "add", "--no-checkout", "--detach"];
        // Removing the checkout by hand can leave its registration behind.
        // One --force still respects a locked registration.
        if replace_missing && !path.try_exists().map_err(WorktreeError::Directory)? {
            add.push("--force");
        }
        add.extend([
            "--",
            path.to_str().ok_or(WorktreeError::UnsupportedPath)?,
            start.as_str(),
        ]);
        git::output(source, &add)?;
        // Read conditional Git configuration in the new worktree before populating it.
        git::output(&path, &["reset", "--hard", start.as_str()])?;
        let git_file = fs::read(path.join(".git")).map_err(WorktreeError::Directory)?;
        Ok(Self {
            git_file,
            path,
            base,
            _writer: writer,
        })
    }

    #[cfg(unix)]
    pub(crate) fn reopen(
        writer: RepositoryWriter,
        path: PathBuf,
        expected: &Revision,
    ) -> Result<Self, WorktreeError> {
        let base = writer
            .pinned
            .clone()
            .map_or_else(|| revision(&writer.source), Ok)?;
        if common_directory(&writer.source)? != common_directory(&path)? {
            return Err(WorktreeError::Source(path));
        }
        let git_file = fs::read(path.join(".git")).map_err(WorktreeError::Directory)?;
        let checkout = Self {
            git_file,
            path,
            base,
            _writer: writer,
        };
        checkout.verify_location()?;
        checkout.require_detached_head(expected)?;
        Ok(checkout)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn base(&self) -> &Revision {
        &self.base
    }

    fn verify_location(&self) -> Result<(), WorktreeError> {
        let marker = self.path.join(".git");
        if self.path.canonicalize().map_err(WorktreeError::Directory)? != self.path
            || !fs::symlink_metadata(&marker)
                .is_ok_and(|meta| meta.is_file() && meta.len() == self.git_file.len() as u64)
            || fs::read(marker).map_err(WorktreeError::Directory)? != self.git_file
        {
            return Err(WorktreeError::UnexpectedHead);
        }
        Ok(())
    }

    // Only the fresh, detached checkout may discard files left by a baseline gate.
    #[cfg(unix)]
    pub(crate) fn restore_baseline(&self) -> Result<(), WorktreeError> {
        self.restore(&self.base)
    }

    #[cfg(unix)]
    pub(crate) fn restore(&self, revision: &Revision) -> Result<(), WorktreeError> {
        self.verify_location()?;
        git::output(
            &self.path,
            &["checkout", "--detach", "--force", revision.as_str()],
        )?;
        git::output(&self.path, &["clean", "-fdx"])?;
        self.require_detached_head(revision)
    }

    pub(crate) fn check_links(&self, allowed: &[PathBuf]) -> Result<(), WorktreeError> {
        if let Some(path) = git::invalid_link(&self.path, &[self.base.as_str()], allowed)? {
            return Err(WorktreeError::GitLink(path));
        }
        Ok(())
    }

    /// Read the tested commit and changed paths from a clean worktree.
    ///
    /// # Errors
    /// Returns an error for an uncommitted or unrelated revision or if Git cannot inspect it.
    pub fn capture(&self) -> Result<Changes, WorktreeError> {
        self.verify_location()?;
        let tested = revision(&self.path)?;
        if let Some(path) =
            git::invalid_link(&self.path, &[self.base.as_str(), tested.as_str()], &[])?
        {
            return Err(WorktreeError::GitLink(path));
        }
        let dirty = git::status(&self.path)?;
        if !dirty.is_empty() {
            return Err(WorktreeError::Dirty);
        }
        Changes::between(&self.path, &self.base, tested)
    }

    /// Commit exactly the worktree's current approved paths and capture the result.
    ///
    /// # Errors
    /// Returns an error for out-of-scope paths, no changes, or a Git failure.
    pub fn commit(&self, allowed: &[PathBuf]) -> Result<Changes, WorktreeError> {
        let empty = self.stage(allowed, &self.base)?;
        self.commit_staged(allowed, "Apply scoped Factory task", &self.base, empty)
    }

    pub(crate) fn stage(
        &self,
        allowed: &[PathBuf],
        parent: &Revision,
    ) -> Result<bool, WorktreeError> {
        self.verify_location()?;
        self.require_detached_head(parent)?;
        self.check_links(allowed)?;
        let status = git::status(&self.path)?;
        let mut paths = Vec::new();
        for entry in status.split_terminator('\0') {
            let path = entry
                .get(3..)
                .filter(|value| !value.is_empty())
                .ok_or(WorktreeError::InvalidStatus)?;
            approve_path(Path::new(path), allowed)?;
            // Git lists an untracked repository as one directory instead of its files.
            if let Some(nested) = path.strip_suffix('/') {
                return Err(WorktreeError::NestedRepository(nested.into()));
            }
            paths.push(path);
        }
        let empty = paths.is_empty();
        if empty {
            if parent == &self.base {
                return Err(WorktreeError::NoChanges);
            }
        } else {
            let mut args = vec!["add", "--"];
            args.extend(paths);
            git::output(&self.path, &args)?;
        }
        self.check_links(allowed)?;
        let staged = git::text(
            &self.path,
            &[
                "diff",
                "--cached",
                "--name-only",
                "--no-renames",
                "-z",
                "--",
            ],
        )?;
        for path in staged.split_terminator('\0') {
            approve_path(Path::new(path), allowed)?;
            let link = self.path.join(path);
            if link.is_symlink() {
                // Absolute targets will point elsewhere after delivery. Resolve
                // relative chains, including links through an existing directory.
                let refused = || WorktreeError::OutOfScope(path.into());
                if fs::read_link(&link).map_err(|_| refused())?.is_absolute() {
                    return Err(refused());
                }
                let target = link.canonicalize().map_err(|_| refused())?;
                let relative = target.strip_prefix(&self.path).map_err(|_| refused())?;
                approve_path(relative, allowed).map_err(|_| refused())?;
            }
        }
        Ok(empty)
    }

    pub(crate) fn commit_staged(
        &self,
        allowed: &[PathBuf],
        subject: &str,
        parent: &Revision,
        empty: bool,
    ) -> Result<Changes, WorktreeError> {
        self.require_detached_head(parent)?;
        // A no-op repair gets its own revision so the runner can check for a repeated failure.
        let mut commit = vec!["commit", "-m", subject];
        if empty {
            commit.push("--allow-empty");
        }
        commit.push("--");
        git::output(&self.path, &commit)?;
        let changes = self.capture()?;
        self.require_detached_head(&changes.tested)?;
        let parents = git::text(
            &self.path,
            &["show", "-s", "--format=%P", changes.tested.as_str()],
        )?;
        if parents.trim() != parent.as_str() {
            return Err(WorktreeError::UnexpectedHead);
        }
        if changes.files.is_empty() && parent == &self.base {
            return Err(WorktreeError::NoChanges);
        }
        for path in &changes.files {
            approve_path(path, allowed)?;
        }
        Ok(changes)
    }

    fn require_detached_head(&self, expected: &Revision) -> Result<(), WorktreeError> {
        let name = git::text(&self.path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        if name.trim() != "HEAD" || &revision(&self.path)? != expected {
            return Err(WorktreeError::UnexpectedHead);
        }
        Ok(())
    }

    /// Read the patch for an already captured worktree revision.
    ///
    /// # Errors
    /// Returns a Git error if the revisions cannot be read.
    pub fn patch(&self, tested: &Revision) -> Result<String, WorktreeError> {
        let bytes = git::output(
            &self.path,
            &[
                "diff",
                "--no-ext-diff",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--no-textconv",
                "--submodule=short",
                "--no-renames",
                self.base.as_str(),
                tested.as_str(),
                "--",
            ],
        )?;
        // FromUtf8Error includes the input bytes in its debug representation.
        String::from_utf8(bytes).map_err(|_| WorktreeError::InvalidPatch)
    }
}

/// Show the tested commit, or the whole change since `base`, for the operator console.
///
/// # Errors
/// Returns an error if Git cannot read the commits.
pub fn show_patch(
    root: &Path,
    base: Option<&Revision>,
    tested: &Revision,
) -> Result<Vec<u8>, WorktreeError> {
    let mut args = vec![
        "--no-pager",
        if base.is_some() { "diff" } else { "show" },
        "--no-ext-diff",
        "--no-textconv",
        "--submodule=short",
        "--no-color",
    ];
    if let Some(base) = base {
        args.extend(["--no-renames", base.as_str()]);
    }
    args.extend([tested.as_str(), "--"]);
    Ok(git::output(root, &args)?)
}

pub(crate) fn approve_path(path: &Path, allowed: &[PathBuf]) -> Result<(), WorktreeError> {
    let safe = path.components().all(|part| match part {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            !matches!(name.as_ref(), ".git" | ".aws" | ".codex" | ".ssh")
                && !name.starts_with(".env")
        }
        _ => false,
    });
    if !safe || !allowed.iter().any(|root| path.starts_with(root)) {
        return Err(WorktreeError::OutOfScope(path.to_path_buf()));
    }
    Ok(())
}

fn revision(root: &Path) -> Result<Revision, WorktreeError> {
    Ok(
        git::text(root, &["rev-parse", "--verify", "HEAD^{commit}"])?
            .trim()
            .to_owned()
            .try_into()?,
    )
}

#[cfg(unix)]
impl Worktree {
    pub(crate) fn private_copy(
        root: &Path,
        revision: &Revision,
        temp: &Path,
        mount: Option<&tempfile::TempDir>,
    ) -> Result<Self, WorktreeError> {
        let destination = mount.map_or(Path::new("work"), tempfile::TempDir::path);
        let path = Self::disposable_at(root, revision, temp, destination)?;
        Ok(Self {
            git_file: fs::read(path.join(".git")).map_err(WorktreeError::Directory)?,
            _writer: RepositoryWriter::acquire(&path)?,
            path,
            base: revision.clone(),
        })
    }

    // Keep Git administration outside the worker mount. A private object alternate
    // reads the pinned tree without adding worktree records or locks to the source.
    pub(crate) fn disposable(
        root: &Path,
        revision: &Revision,
        temp: &Path,
    ) -> Result<PathBuf, WorktreeError> {
        Self::disposable_at(root, revision, temp, Path::new("work"))
    }

    fn disposable_at(
        root: &Path,
        revision: &Revision,
        temp: &Path,
        destination: &Path,
    ) -> Result<PathBuf, WorktreeError> {
        let objects = git::text(
            root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?;
        let objects = objects.strip_suffix('\n').unwrap_or(&objects);
        if objects.contains(['\r', '\n']) {
            return Err(WorktreeError::UnsupportedPath);
        }
        let format = if revision.as_str().len() == 64 {
            "sha256"
        } else {
            "sha1"
        };
        git::output(
            temp,
            &[
                "init",
                "--template=",
                &format!("--object-format={format}"),
                "--separate-git-dir=metadata",
                destination.to_str().ok_or(WorktreeError::UnsupportedPath)?,
            ],
        )?;
        fs::create_dir_all(temp.join("metadata/objects/info")).map_err(WorktreeError::Directory)?;
        fs::write(
            temp.join("metadata/objects/info/alternates"),
            format!("{objects}\n"),
        )
        .map_err(WorktreeError::Directory)?;
        let path = temp
            .join(destination)
            .canonicalize()
            .map_err(WorktreeError::Directory)?;
        git::output(&path, &["checkout", "--detach", revision.as_str()])?;
        Ok(path)
    }
}
