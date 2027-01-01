//! Materialize regular text blobs without a checkout, filters or Git metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions, Permissions};
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::WorkflowError;
use crate::git;
use crate::handoff::Revision;
use crate::secret_scan::{Scanner, sensitive_path};

pub(super) struct ReviewCopy {
    directory: tempfile::TempDir,
    directories: BTreeSet<PathBuf>,
    files: BTreeMap<PathBuf, String>,
    omitted: Vec<Value>,
    omitted_total: usize,
}

impl ReviewCopy {
    pub(super) fn new(
        source: &Path,
        revision: &Revision,
        artifacts: &Path,
        cancel: &AtomicBool,
    ) -> Result<Self, WorkflowError> {
        check_cancel(cancel)?;
        let mut builder = tempfile::Builder::new();
        builder
            .prefix("review-")
            .permissions(Permissions::from_mode(0o700));
        let directory = builder.tempdir_in(artifacts)?;
        let mut copy = Self {
            directories: BTreeSet::from([directory.path().to_owned()]),
            directory,
            files: BTreeMap::new(),
            omitted: Vec::new(),
            omitted_total: 0,
        };
        let tree = git::text(
            source,
            &["--no-replace-objects", "ls-tree", "-rz", revision.as_str()],
        )
        .map_err(crate::context::ContextError::from)?;
        let mut blobs = Vec::new();
        // Evaluate ignore rules from this revision even if the checkout has changed.
        let rules = builder.tempdir_in(artifacts)?;
        let mut names = tempfile::tempfile_in(artifacts)?;
        for entry in tree.split_terminator('\0') {
            check_cancel(cancel)?;
            let (meta, name) = entry.split_once('\t').ok_or_else(invalid)?;
            let path = Path::new(name);
            let mut fields = meta.split_ascii_whitespace();
            if !matches!(fields.next(), Some("100644" | "100755")) || fields.next() != Some("blob")
            {
                copy.omit(path, "not a regular file");
                continue;
            }
            let oid = fields.next().ok_or_else(invalid)?;
            // A directory name may exclude data files while allowing source.
            // Its ignore rules must still apply to that source.
            if path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
                && path
                    .file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|name| name.eq_ignore_ascii_case(".gitignore"))
            {
                let bytes = git::output(source, &["--no-replace-objects", "cat-file", "blob", oid])
                    .map_err(crate::context::ContextError::from)?;
                write_blob(&rules.path().join(path), &bytes)?;
            }
            if sensitive_path(path) {
                copy.omit(path, "sensitive name");
            } else {
                names.write_all(name.as_bytes())?;
                names.write_all(&[0])?;
                blobs.push((path, oid));
            }
        }
        names.rewind()?;
        let git_dir = git::text(source, &["rev-parse", "--absolute-git-dir"])
            .map_err(crate::context::ContextError::from)?;
        let ignored = git::command(rules.path())
            .env("GIT_DIR", git_dir.trim_end_matches(['\n', '\r']))
            .env("GIT_WORK_TREE", rules.path().canonicalize()?)
            .args(["check-ignore", "--no-index", "-z", "--stdin"])
            .stdin(names)
            .output()?;
        if !matches!(ignored.status.code(), Some(0 | 1)) || !ignored.stderr.is_empty() {
            return Err(invalid());
        }
        let ignored: BTreeSet<_> = ignored.stdout.split(|byte| *byte == 0).collect();
        blobs.retain(|(path, _)| {
            let skip = ignored.contains(path.as_os_str().as_encoded_bytes());
            if skip {
                copy.omit(path, "ignored");
            }
            !skip
        });
        rules.close()?;
        Self::stream_blobs(
            source,
            artifacts,
            &blobs,
            cancel,
            |reader, path, oid, size| copy.copy_blob(reader, path, oid, size),
        )?;
        for path in copy.directories.iter().rev() {
            fs::set_permissions(path, Permissions::from_mode(0o500))?;
        }
        Ok(copy)
    }

    // One Git process for all files. Read at most one blob into memory at a time.
    pub(super) fn stream_blobs(
        source: &Path,
        scratch: &Path,
        blobs: &[(&Path, &str)],
        cancel: &AtomicBool,
        mut consume: impl FnMut(
            &mut BufReader<std::process::ChildStdout>,
            &Path,
            &str,
            u64,
        ) -> Result<(), WorkflowError>,
    ) -> Result<(), WorkflowError> {
        let mut ids = tempfile::tempfile_in(scratch)?;
        for (_, oid) in blobs {
            writeln!(ids, "{oid}")?;
        }
        ids.rewind()?;
        let mut child = git::command(source)
            .args(["--no-replace-objects", "cat-file", "--batch"])
            .stdin(ids)
            .stdout(Stdio::piped())
            .spawn()?;
        let result = (|| {
            let mut reader = BufReader::new(child.stdout.take().ok_or_else(invalid)?);
            for &(path, oid) in blobs {
                check_cancel(cancel)?;
                let mut header = String::new();
                reader.read_line(&mut header)?;
                let size = header
                    .strip_prefix(&format!("{oid} blob "))
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .ok_or_else(invalid)?;
                consume(&mut reader, path, oid, size)?;
                let mut newline = [0];
                reader.read_exact(&mut newline)?;
                if newline != *b"\n" {
                    return Err(invalid());
                }
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        result?;
        if !status.success() {
            return Err(invalid());
        }
        Ok(())
    }

    fn copy_blob(
        &mut self,
        reader: &mut impl Read,
        path: &Path,
        oid: &str,
        size: u64,
    ) -> Result<(), WorkflowError> {
        if size > 8 * 1024 * 1024 {
            std::io::copy(&mut reader.take(size), &mut std::io::sink())?;
            self.omit(path, "too large");
            return Ok(());
        }
        let mut bytes = vec![0; usize::try_from(size).map_err(|_| invalid())?];
        reader.read_exact(&mut bytes)?;
        let Some(text) = std::str::from_utf8(&bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
        else {
            self.omit(path, "not text");
            return Ok(());
        };
        if Scanner::default().check("review file", text).is_err() {
            self.omit(path, "flagged content");
            return Ok(());
        }
        let target = self.path().join(path);
        write_blob(&target, &bytes)?;
        self.directories.extend(
            target
                .ancestors()
                .skip(1)
                .take_while(|p| *p != self.directory.path())
                .map(Path::to_owned),
        );
        self.files.insert(path.to_owned(), oid.to_owned());
        Ok(())
    }

    fn omit(&mut self, path: &Path, reason: &'static str) {
        self.omitted_total += 1;
        if self.omitted.len() >= 64 {
            return;
        }
        // Even a symlink or a skipped configuration file can have a credential in its name.
        let name = path
            .to_str()
            .filter(|name| {
                !name.chars().any(char::is_control)
                    && Scanner::default().check("omitted path", name).is_ok()
            })
            .unwrap_or("[redacted]");
        self.omitted.push(json!({"path":name,"reason":reason}));
    }

    pub(super) fn omissions(&self) -> Result<Value, WorkflowError> {
        let mut entries = self.omitted.as_slice();
        loop {
            let summary = json!({"total":self.omitted_total,"entries":entries});
            let text = serde_json::to_string(&summary)?;
            if text.len() <= 8 * 1024 {
                Scanner::default().check("review omissions", &text)?;
                return Ok(summary);
            }
            entries = &entries[..entries.len() - 1];
        }
    }

    pub(super) fn path(&self) -> &Path {
        self.directory.path()
    }

    pub(super) fn opened(&self, value: &str) -> Option<crate::context::InstructionSource> {
        let path = Path::new(value);
        let relative = if path.is_absolute() {
            path.strip_prefix(self.path())
                .ok()
                .or_else(|| path.strip_prefix(self.path().canonicalize().ok()?).ok())?
        } else {
            path
        };
        let relative = relative.strip_prefix(".").unwrap_or(relative);
        let (path, oid) = self.files.get_key_value(relative)?;
        Some(crate::context::InstructionSource {
            path: path.clone(),
            git_blob: oid.clone(),
        })
    }

    fn unlock(&self) -> std::io::Result<()> {
        for directory in &self.directories {
            fs::set_permissions(directory, Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    pub(super) fn remove(mut self) -> std::io::Result<()> {
        self.unlock()?;
        self.directories.clear();
        fs::remove_dir_all(self.path())
    }
}

impl Drop for ReviewCopy {
    fn drop(&mut self) {
        let _ = self.unlock();
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkflowError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(WorkflowError::Cancelled);
    }
    Ok(())
}

fn invalid() -> WorkflowError {
    WorkflowError::ReviewHeld(
        "cannot verify the Git objects or ignore rules for the review copy".into(),
    )
}

fn write_blob(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| std::io::Error::other("invalid blob path"))?,
    )?;
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.set_permissions(Permissions::from_mode(0o400))
}
