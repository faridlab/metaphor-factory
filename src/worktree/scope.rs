//! Inspect the index, working files and parent before asking for a correction.
use super::{Path, PathBuf, Revision, Worktree, WorktreeError, approve_path, fs, git};
use std::collections::BTreeSet;

impl Worktree {
    pub(crate) fn check_parent(&self, parent: &Revision) -> Result<(), WorktreeError> {
        self.verify_location()?;
        self.require_detached_head(parent)
    }

    pub(crate) fn outside_paths(
        &self,
        parent: &Revision,
        allowed: &[PathBuf],
        protected: &BTreeSet<PathBuf>,
        route_allows: impl Fn(&[PathBuf]) -> bool,
    ) -> Result<Vec<PathBuf>, WorktreeError> {
        self.check_parent(parent)?;
        self.check_links(allowed)?;
        let status = git::status(&self.path)?;
        let mut changed = Vec::new();
        let mut outside = BTreeSet::new();
        for entry in status.split_terminator('\0') {
            let name = entry
                .get(3..)
                .filter(|s| !s.is_empty())
                .ok_or(WorktreeError::InvalidStatus)?;
            let path = PathBuf::from(name);
            if !allowed.iter().any(|root| path.starts_with(root)) {
                outside.insert(path.clone());
                changed.push((&entry[..2], name, path));
                if outside.len() > 64 {
                    return Err(WorktreeError::OutOfScope(changed[0].2.clone()));
                }
            }
        }
        if outside.is_empty() {
            return Ok(Vec::new());
        }
        for (flags, name, path) in &changed {
            // A forbidden component is never a repairable scope miss.
            approve_path(path, std::slice::from_ref(path))?;
            if flags.contains(['T', 'U'])
                || name.ends_with('/')
                || protected.contains(path)
                || !route_allows(std::slice::from_ref(path))
                || !ordinary(&self.path, path)
            {
                return Err(WorktreeError::OutOfScope(path.clone()));
            }
        }
        // Batch literal pathspecs. A deleted link, including one staged and
        // deleted again, need not have a filesystem entry.
        for chunk in changed.chunks(16) {
            let names: Vec<_> = chunk.iter().map(|(_, name, _)| *name).collect();
            check_modes(
                &self.path,
                &["ls-tree", "-z", parent.as_str(), "--"],
                &names,
                true,
            )?;
            check_modes(
                &self.path,
                &["ls-files", "--stage", "-z", "--"],
                &names,
                false,
            )?;
        }
        Ok(outside.into_iter().collect())
    }
}

fn check_modes<'a>(
    root: &Path,
    command: &[&'a str],
    paths: &[&'a str],
    parent: bool,
) -> Result<(), WorktreeError> {
    let mut args = command.to_vec();
    args.extend_from_slice(paths);
    let entries = git::text(root, &args)?;
    for entry in entries.split_terminator('\0') {
        let (fields, name) = entry.split_once('\t').ok_or(WorktreeError::InvalidStatus)?;
        let path = Path::new(name);
        if !(fields.starts_with("100644 ") || fields.starts_with("100755 "))
            || (parent && crate::check_changes::check_path(path))
        {
            return Err(WorktreeError::OutOfScope(path.to_owned()));
        }
    }
    Ok(())
}

fn ordinary(root: &Path, path: &Path) -> bool {
    let mut current = root.to_owned();
    let mut parts = path.iter().peekable();
    while let Some(part) = parts.next() {
        if matches!(
            part.to_str(),
            Some(".git" | ".gitmodules" | ".gitattributes" | ".gitignore")
        ) {
            return false;
        }
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if parts.peek().is_none() => return meta.is_file(),
            Ok(meta) if meta.is_dir() => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            _ => return false,
        }
    }
    true
}
