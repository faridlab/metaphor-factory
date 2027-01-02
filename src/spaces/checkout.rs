use super::{
    Connection, Context, OptionalExtension, Path, PathBuf, Registration, Result, ensure,
    registrations,
};
use crate::{git, prompts::digest, worktree::common_directory};

pub(super) fn path_hash(root: &Path) -> String {
    digest(root.as_os_str().as_encoded_bytes())
}

// Callers supply the original path bytes. In particular, the attempt writer
// must not recanonicalize the path of an unregistered project.
pub(crate) fn identity(db: &Connection, root: &Path) -> rusqlite::Result<String> {
    if crate::store::schema_version(db)? >= crate::store::SPACES_VERSION
        && let Some(key) = db
            .query_row(
                "SELECT identity FROM spaces WHERE root=?1",
                [root.to_str()],
                |r| r.get(0),
            )
            .optional()?
    {
        return Ok(key);
    }
    Ok(path_hash(root))
}

pub(super) fn new_identity(db: &Connection, root: &Path, added_at: i64) -> Result<String> {
    let mut key = path_hash(root);
    if db
        .prepare("SELECT 1 FROM spaces WHERE identity=?1")?
        .exists([&key])?
    {
        let mut bytes = root.as_os_str().as_encoded_bytes().to_vec();
        bytes.extend(added_at.to_be_bytes());
        loop {
            key = digest(&bytes);
            if !db
                .prepare(
                    "SELECT identity FROM spaces WHERE identity=?1
                    UNION ALL SELECT project FROM attempt_usage WHERE project=?1
                    UNION ALL SELECT project FROM solutions WHERE project=?1
                    UNION ALL SELECT project FROM instruction_decisions WHERE project=?1",
                )?
                .exists([&key])?
            {
                break;
            }
            bytes.push(0);
        }
    }
    Ok(key)
}

pub(super) fn repository(root: &Path) -> Result<Option<String>> {
    let actual = git::text(root, &["rev-parse", "--show-toplevel"])?;
    ensure!(
        Path::new(actual.trim_end_matches(['\r', '\n'])) == root,
        "expected a Git checkout root"
    );
    if git::text(root, &["rev-parse", "--is-shallow-repository"])?.trim() == "true" {
        return Ok(None);
    }
    let head = git::command(root)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()?;
    if head.status.code() == Some(1) {
        return Ok(None);
    }
    ensure!(head.status.success(), "cannot inspect Git HEAD");
    let commits = git::text(
        root,
        &[
            "--no-replace-objects",
            "rev-list",
            "--max-parents=0",
            "HEAD",
        ],
    )?;
    let first = commits
        .lines()
        .next()
        .context("Git found no root commit.")?;
    Ok(Some(first.to_owned()))
}

fn has_commit(root: &Path, id: &str) -> Result<bool> {
    ensure!(
        matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "The stored Git commit is invalid."
    );
    let object = format!("{id}^{{commit}}");
    let result = git::command(root)
        .env("LC_ALL", "C")
        .args([
            "--git-dir=.git",
            "--no-replace-objects",
            "cat-file",
            "-e",
            &object,
        ])
        .output()?;
    if result.status.success() {
        return Ok(true);
    }
    // A missing peeled object can exit 128, just like a broken Git checkout.
    let missing = result.status.code() == Some(1) && result.stderr.is_empty()
        || result.status.code() == Some(128)
            && String::from_utf8_lossy(&result.stderr).trim_end()
                == format!("fatal: Not a valid object name {object}");
    ensure!(missing, "Git could not check the stored commit.");
    Ok(false)
}

pub(super) fn verify_move(
    old: &Registration,
    root: &Path,
    confirmed: bool,
) -> Result<Option<String>> {
    ensure!(old.root != root, "the space is already in this folder");
    let anchor = if let Some(id) = &old.repository {
        ensure!(
            has_commit(root, id)?,
            "The new folder holds a different repository."
        );
        Some(id.clone())
    } else {
        ensure!(
            confirmed,
            "Use --same-project to confirm a move from an empty or shallow repository."
        );
        repository(root)?
    };
    if old.root.join(".git").try_exists()? {
        let original = old.root.canonicalize()?;
        let copy = match &anchor {
            Some(id) => has_commit(&original, id)?,
            None => repository(&original)?.is_none(),
        };
        ensure!(!copy, "The old checkout still exists. This is a copy.");
    }
    Ok(anchor)
}

pub(super) fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn tracker_conflict(path: &Path, other: &Registration) -> bool {
    other.tracker_path.as_deref() == Some(path) || path.starts_with(&other.root)
}

/// Validate containment, Git storage and tracker ownership on both add and move.
///
/// # Errors
/// Returns an error when folders or ownership conflict.
pub fn validate_location(
    all: &[Registration],
    new: &Registration,
    old: Option<&Registration>,
) -> Result<()> {
    for other in all {
        if Some(other) == old {
            continue;
        }
        ensure!(
            other.key() != new.key(),
            "Space {} already exists.",
            new.key()
        );
        ensure!(
            other.root != new.root,
            "This folder is already registered as {}.",
            other.key()
        );
        ensure!(
            other.target != new.target,
            "target already registered as {}",
            other.key()
        );
        if other.workspace == new.workspace {
            continue;
        }
        ensure!(
            !overlap(&other.root, &new.root),
            "folder overlaps a space in another workspace"
        );
        if other.root.try_exists()? {
            ensure!(
                common_directory(&new.root)? != common_directory(&other.root)?,
                "Git storage is shared with another workspace"
            );
        }
        ensure!(
            (new.tracker.is_none() || new.tracker != other.tracker)
                && new
                    .tracker_path
                    .as_deref()
                    .is_none_or(|p| !tracker_conflict(p, other))
                && other
                    .tracker_path
                    .as_deref()
                    .is_none_or(|p| !tracker_conflict(p, new)),
            "tracker belongs to another workspace"
        );
    }
    Ok(())
}

impl Registration {
    pub(super) fn move_message(&self, reason: &str) -> String {
        format!("{reason}. Use space move {} NEWPATH.", self.key())
    }

    pub(super) fn state(&self) -> Result<(&'static str, Option<String>)> {
        if !self.root.try_exists()? {
            return Ok((
                "missing",
                Some(self.move_message("The folder of this space is missing")),
            ));
        }
        if !self.root.join(".git").try_exists()? {
            return Ok((
                "unchecked",
                Some(self.move_message("This folder is no longer a Git checkout")),
            ));
        }
        if self.root.canonicalize()? != self.root {
            return Ok((
                "unchecked",
                Some(self.move_message("The registered path now points elsewhere")),
            ));
        }
        let Some(id) = &self.repository else {
            return Ok(("unchecked", None));
        };
        if !has_commit(&self.root, id)? {
            return Ok((
                "other_repository",
                Some(self.move_message(
                    "Factory found that another repository is now in the folder of this space",
                )),
            ));
        }
        Ok(("ready", None))
    }

    fn check(&self) -> Result<()> {
        if let Some(message) = self.state()?.1 {
            anyhow::bail!("{message}");
        }
        Ok(())
    }
}

/// Reject replaced, moved or reused checkouts before consulting their history.
///
/// # Errors
/// Returns a recovery instruction when the checkout is unsafe to use.
pub fn check_root<'a>(all: &'a [Registration], root: &Path) -> Result<Option<&'a Registration>> {
    if let Some(space) = all.iter().find(|s| s.root == root) {
        space.check()?;
        return Ok(Some(space));
    }
    if all.is_empty() {
        return Ok(None);
    }
    let key = path_hash(root);
    ensure!(
        !all.iter().any(|s| s.identity == key),
        "This path once belonged to a moved space; add this folder as its own space."
    );
    for other in all {
        if let Some(id) = &other.repository
            && !other.root.try_exists()?
            && has_commit(root, id)?
        {
            anyhow::bail!(
                "{}",
                other.move_message("This repository belongs to a missing space")
            );
        }
    }
    Ok(None)
}

/// Check a named target before resolution and its canonical checkout afterwards.
///
/// # Errors
/// Returns an error for a stale target or ambiguous checkout history.
pub fn guard_target<'a>(
    all: &'a [Registration],
    workspace: &str,
    project: &str,
    root: Option<&Path>,
) -> Result<Option<&'a Registration>> {
    let named = all
        .iter()
        .find(|s| s.target.workspace == workspace && s.target.project == project);
    if let Some(space) = named {
        if root.is_none() {
            space.check()?;
        }
        ensure!(
            root.is_none_or(|p| p == space.root),
            "{}",
            space.move_message("The configured target now points elsewhere")
        );
    }
    if let Some(folder) = root {
        return check_root(all, folder);
    }
    Ok(named)
}

pub(crate) fn private_files(state: &Path, own: Option<&Path>) -> Result<Vec<PathBuf>> {
    let store = super::read(&state.join("factory.sqlite3"))?;
    let mut paths = Vec::new();
    for space in registrations(store.as_ref())? {
        if Some(space.root.as_path()) == own || !space.root.try_exists()? {
            continue;
        }
        let directory = git::text(&space.root, &["rev-parse", "--absolute-git-dir"])?;
        let head = Path::new(directory.trim_end_matches(['\r', '\n'])).join("HEAD");
        ensure!(
            space.root.join(".git").try_exists()? && head.symlink_metadata()?.is_file(),
            "cannot locate Git HEAD for {}",
            space.key()
        );
        std::fs::File::open(&head).context("cannot open Git HEAD for a private read probe")?;
        paths.push(head);
    }
    Ok(paths)
}

/// Verify the selected DIT checkout against the registry.
///
/// # Errors
/// Rejects a renamed, relocated or foreign tracker.
pub fn check_tracker(
    all: &[Registration],
    space: &Registration,
    name: &str,
    path: &Path,
) -> Result<()> {
    if let Some(expected) = &space.tracker {
        ensure!(
            name == expected && space.tracker_path.as_deref() == Some(path),
            "tracker must be {expected} at its registered folder"
        );
    }
    ensure!(
        !all.iter().any(|s| s.workspace != space.workspace
            && (s.tracker.as_deref() == Some(name) || tracker_conflict(path, s))),
        "tracker belongs to another workspace"
    );
    Ok(())
}
