//! Check existing links before each provider attempt. Git status omits ignored
//! files, so keep the original targets even if a provider removes a link.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{Revision, Worktree, WorktreeError, approve_path, git};

type Files = BTreeMap<PathBuf, [u8; 32]>;

pub(crate) struct Targets {
    paths: BTreeSet<PathBuf>,
    before: Files,
    protected: Files,
}

impl Worktree {
    pub(crate) fn link_targets(
        &self,
        parent: &Revision,
        allowed: &[PathBuf],
    ) -> Result<Targets, WorktreeError> {
        self.verify_location()?;
        let tree = git::output(&self.path, &["ls-tree", "-rz", parent.as_str()])?;
        let mut paths = BTreeSet::new();
        let mut protected = Files::new();
        for entry in tree
            .split(|&b| b == 0)
            .filter(|row| row.starts_with(b"120000 "))
        {
            let (_, name) = std::str::from_utf8(entry)
                .ok()
                .and_then(|row| row.split_once('\t'))
                .ok_or(WorktreeError::UnsupportedPath)?;
            let link = self.path.join(name);
            let refused = || WorktreeError::UnsafeLink(name.into());
            if fs::read_link(&link).map_err(|_| refused())?.is_absolute() {
                return Err(refused());
            }
            let target = link.canonicalize().map_err(|_| refused())?;
            let relative = target.strip_prefix(&self.path).map_err(|_| refused())?;
            if relative.starts_with(".git") {
                return Err(refused());
            }
            if target.is_file() && approve_path(relative, allowed).is_err() {
                // Index flags can hide changes to a tracked destination.
                if !protected.contains_key(relative) {
                    protected.insert(
                        relative.to_owned(),
                        fingerprint(&target).map_err(|_| refused())?,
                    );
                }
            } else {
                paths.insert(relative.to_owned());
            }
        }
        let before = ignored(&self.path, &paths)?;
        Ok(Targets {
            paths,
            before,
            protected,
        })
    }

    pub(crate) fn verify_targets(&self, targets: &Targets) -> Result<(), WorktreeError> {
        self.verify_location()?;
        for (path, digest) in &targets.protected {
            if fingerprint(&self.path.join(path)).as_ref().ok() != Some(digest) {
                return Err(WorktreeError::OutOfScope(path.clone()));
            }
        }
        let after = ignored(&self.path, &targets.paths)?;
        if let Some(path) = after
            .keys()
            .chain(targets.before.keys())
            .find(|path| after.get(*path) != targets.before.get(*path))
        {
            return Err(WorktreeError::IgnoredTarget(path.clone()));
        }
        Ok(())
    }
}

// One batched lookup for link destinations only. No filesystem walk or file
// hashing for a repository without symbolic links.
fn ignored(root: &Path, paths: &BTreeSet<PathBuf>) -> Result<Files, WorktreeError> {
    let mut files = Files::new();
    if paths.is_empty() {
        return Ok(files);
    }
    let mut args = vec![
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
        "--",
    ];
    for path in paths {
        if path.as_os_str().is_empty() {
            args.push(".");
            break;
        }
        args.push(path.to_str().ok_or(WorktreeError::UnsupportedPath)?);
    }
    let names = git::text(root, &args)?;
    for name in names.split_terminator('\0') {
        let path = root.join(name);
        let refused = || WorktreeError::IgnoredTarget(name.into());
        files.insert(name.into(), fingerprint(&path).map_err(|_| refused())?);
    }
    Ok(files)
}

fn fingerprint(path: &Path) -> std::io::Result<[u8; 32]> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || path.canonicalize()? != path {
        return Err(std::io::Error::other("expected a regular file"));
    }
    let mut hash = Sha256::new();
    let mut file = fs::File::open(path)?;
    let mut buffer = [0; 8192];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().into())
}
