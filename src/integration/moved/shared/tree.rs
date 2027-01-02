//! Construct trees without changing the review checkout or its index.
use std::{
    collections::BTreeMap,
    fs,
    io::{Seek, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
};

use anyhow::{Context, Result, ensure};

use super::{Revision, Selected};
use crate::git;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub mode: String,
    oid: String,
}
pub(super) type Tree = BTreeMap<String, Entry>;

fn input(mut cmd: Command, bytes: &[u8]) -> Result<String> {
    let mut file = tempfile::tempfile()?;
    file.write_all(bytes)?;
    file.rewind()?;
    let output = cmd.stdin(file).output()?;
    ensure!(
        output.status.success(),
        "Git could not build the shared tree ({})",
        output.status
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

impl Entry {
    pub(super) fn store(root: &Path, mode: String, bytes: &[u8]) -> Result<Self> {
        let cmd = git::guarded(|| git::command(root), &["hash-object", "-w", "--stdin"])?;
        Ok(Self {
            mode,
            oid: input(cmd, bytes)?,
        })
    }

    pub(super) fn read(&self, root: &Path) -> Result<Vec<u8>> {
        Ok(git::output(root, &["cat-file", "blob", &self.oid])?)
    }
}

pub(super) fn read(root: &Path, revision: &Revision, selected: &Selected<'_>) -> Result<Tree> {
    let mut files = Tree::new();
    let entries = git::output(root, &["ls-tree", "-rz", revision.as_str()])?;
    for row in entries.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let (meta, name) = row.split_at(
            row.iter()
                .position(|&b| b == b'\t')
                .context("invalid tree entry")?,
        );
        let path = Path::new(std::ffi::OsStr::from_bytes(&name[1..]));
        if !selected
            .paths()
            .any(|p| path.starts_with(p) || Path::new(p).starts_with(path))
        {
            continue;
        }
        let name = path.to_str().context("shared paths need UTF-8")?;
        ensure!(selected.covers(name), "unexpected file or link at {name}");
        let mut fields = std::str::from_utf8(meta)?.split_ascii_whitespace();
        let mode = fields.next().context("missing file mode")?;
        ensure!(
            matches!(mode, "100644" | "100755") && fields.next() == Some("blob"),
            "shared file {name} must be a regular file"
        );
        files.insert(
            name.to_owned(),
            Entry {
                mode: mode.into(),
                oid: fields.next().context("missing blob")?.into(),
            },
        );
    }
    Ok(files)
}

pub(super) fn diff(
    root: &Path,
    base: &Revision,
    head: &Revision,
    added: bool,
) -> Result<Vec<String>> {
    let mut args = vec!["diff", "--no-renames", "--name-only", "-z"];
    if added {
        args.push("--diff-filter=A");
    }
    args.extend([base.as_str(), head.as_str(), "--"]);
    Ok(git::text(root, &args)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

fn replace(root: &Path, head: &Revision, old: &Tree, new: &Tree) -> Result<String> {
    let tmp = tempfile::tempdir()?;
    let index = tmp.path().join("index");
    let command = |args: &[&str]| {
        git::guarded(
            || {
                let mut cmd = git::command(root);
                cmd.env("GIT_INDEX_FILE", &index).arg("--literal-pathspecs");
                cmd
            },
            args,
        )
    };
    input(command(&["read-tree", head.as_str()])?, &[])?;
    let mut entries = Vec::new();
    let zero = "0".repeat(head.as_str().len());
    for path in old.keys().filter(|name| !new.contains_key(*name)) {
        write!(entries, "0 {zero}\t{path}\0")?;
    }
    for (path, entry) in new {
        write!(entries, "{} {}\t{path}\0", entry.mode, entry.oid)?;
    }
    input(command(&["update-index", "-z", "--index-info"])?, &entries)?;
    input(command(&["write-tree"])?, &[])
}

pub(super) fn commit(
    root: &Path,
    original: &Revision,
    parent: &Revision,
    old: &Tree,
    new: &Tree,
) -> Result<Revision> {
    let tree = replace(root, original, old, new)?;
    let raw = git::text(root, &["cat-file", "commit", original.as_str()])?;
    let (headers, message) = raw.split_once("\n\n").context("missing commit message")?;
    let author = headers
        .lines()
        .find_map(|line| line.strip_prefix("author "))
        .context("missing author")?;
    let (person, date) = author.rsplit_once("> ").context("missing author date")?;
    let (name, email) = person.rsplit_once(" <").context("missing author email")?;
    let mut cmd = git::guarded(
        || git::command(root),
        &["commit-tree", &tree, "-p", parent.as_str()],
    )?;
    cmd.env("GIT_AUTHOR_NAME", name)
        .env("GIT_AUTHOR_EMAIL", email)
        .env("GIT_AUTHOR_DATE", format!("@{date}"));
    Ok(input(cmd, message.as_bytes())?.try_into()?)
}

pub(super) fn chain(root: &Path, base: &Revision, head: &Revision) -> Result<Vec<Revision>> {
    let range = format!("{}..{}", base.as_str(), head.as_str());
    let output = git::text(root, &["rev-list", "--parents", "--reverse", &range])?;
    let mut commits = Vec::<Revision>::new();
    for row in output.lines() {
        let (id, parent) = row.split_once(' ').context("missing approved parent")?;
        ensure!(
            parent == commits.last().unwrap_or(base).as_str(),
            "shared replay requires linear history"
        );
        commits.push(id.to_owned().try_into()?);
    }
    ensure!(commits.last() == Some(head), "missing replay commits");
    Ok(commits)
}

pub(super) fn union(target: &[u8], base: &[u8], approved: &[u8]) -> Result<Option<Vec<u8>>> {
    let tmp = tempfile::tempdir()?;
    for (name, data) in [("target", target), ("base", base), ("approved", approved)] {
        fs::write(tmp.path().join(name), data)?;
    }
    let result = git::command(tmp.path())
        .args(["merge-file", "--union", "-p", "target", "base", "approved"])
        .output()?;
    Ok(result.status.success().then_some(result.stdout))
}

// Keep the sign on each line. Cancelling opposite signs would accept a move
// that removed and reinserted the same text outside the approved change.
pub(super) fn lines(before: &[u8], after: &[u8]) -> Result<BTreeMap<Vec<u8>, usize>> {
    let mut counts = BTreeMap::new();
    if before == after {
        return Ok(counts);
    }
    let tmp = tempfile::tempdir()?;
    fs::write(tmp.path().join("before"), before)?;
    fs::write(tmp.path().join("after"), after)?;
    let output = git::guarded(
        || git::command(tmp.path()),
        &[
            "diff",
            "--no-index",
            "--text",
            "--no-color",
            "-U0",
            "--",
            "before",
            "after",
        ],
    )?
    .output()?;
    ensure!(
        output.status.code() == Some(1),
        "cannot compare shared lines"
    );
    let mut rows = output
        .stdout
        .split_inclusive(|&c| c == b'\n')
        .skip_while(|s| !s.starts_with(b"@@ "))
        .peekable();
    while let Some(row) = rows.next() {
        if !row.starts_with(b"+") && !row.starts_with(b"-") {
            continue;
        }
        let mut line = row.to_vec();
        if rows.peek().is_some_and(|next| next.starts_with(b"\\")) {
            line.pop();
        }
        *counts.entry(line).or_default() += 1;
    }
    ensure!(!counts.is_empty(), "missing shared line changes");
    Ok(counts)
}
