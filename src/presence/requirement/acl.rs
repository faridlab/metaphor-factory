//! macOS exposes ACLs by name. Check the names against the open files afterwards.
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
pub(super) fn check(opened: &[(PathBuf, std::fs::File)]) -> Result<()> {
    use std::{
        os::unix::fs::MetadataExt,
        process::{Command, Stdio},
    };
    let paths: Vec<_> = opened.iter().map(|(path, _)| path.clone()).collect();
    let target = paths
        .last()
        .context("missing access control list path")?
        .display();
    let output = Command::new("/bin/ls")
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .arg("-lden")
        .args(&paths)
        .output()
        .with_context(|| {
            format!("cannot run /bin/ls to check access control lists for {target}")
        })?;
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "cannot check access control lists for {target} with /bin/ls"
    );
    let listing = std::str::from_utf8(&output.stdout)
        .with_context(|| format!("invalid access control list output for {target}"))?;
    parse(listing, &paths)?;
    for (path, file) in opened {
        let name = path.display();
        let saved = file
            .metadata()
            .with_context(|| format!("cannot check open file {name}"))?;
        let current = path
            .symlink_metadata()
            .with_context(|| format!("cannot recheck {name}"))?;
        ensure!(
            (saved.dev(), saved.ino()) == (current.dev(), current.ino()),
            "{name} changed while checking its access control list. Try again"
        );
    }
    Ok(())
}

fn header(line: &str) -> Option<&str> {
    let (fields, name) = line.split_at(line.find('/')?);
    let mut parts = fields.split_ascii_whitespace();
    let mode = parts.next()?;
    let bits = mode.trim_end_matches(['@', '+']);
    if bits.len() != 10
        || mode.len() > 11
        || !bits.starts_with(['d', '-'])
        || !bits[1..].bytes().all(|b| b"rwxstST-".contains(&b))
    {
        return None;
    }
    // Link count, numeric owner, group, size and the three date fields.
    for _ in 0..4 {
        parts.next()?.parse::<u64>().ok()?;
    }
    if parts.count() != 3 || !fields.ends_with(' ') {
        return None;
    }
    Some(name)
}

fn deny(entry: &str) -> bool {
    let Some((index, rest)) = entry.trim_start().split_once(": ") else {
        return false;
    };
    let Some((who, rights)) = rest.split_once(" deny ") else {
        return false;
    };
    let principal = who.strip_suffix(" inherited").unwrap_or(who);
    index.parse::<u32>().is_ok()
        && !principal.contains(char::is_whitespace)
        && (principal.starts_with("group:")
            || principal.starts_with("user:")
            || (principal.len() == 36
                && principal
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b == b'-')))
        && rights.split(',').all(|right| {
            matches!(
                right,
                "delete"
                    | "readattr"
                    | "writeattr"
                    | "readextattr"
                    | "writeextattr"
                    | "readsecurity"
                    | "writesecurity"
                    | "chown"
                    | "list"
                    | "search"
                    | "add_file"
                    | "add_subdirectory"
                    | "delete_child"
                    | "read"
                    | "write"
                    | "append"
                    | "execute"
                    | "file_inherit"
                    | "directory_inherit"
                    | "limit_inherit"
                    | "only_inherit"
                    | "synchronize"
            )
        })
}

pub(super) fn parse(output: &str, paths: &[PathBuf]) -> Result<()> {
    // ls sorts its arguments. The mode suffix can be @ even when ACLs follow.
    let mut pending: Vec<_> = paths.iter().map(PathBuf::as_path).collect();
    let target = paths
        .last()
        .context("missing access control list path")?
        .display();
    let mut current = None;
    for line in output.lines() {
        if let Some(name) = header(line) {
            let index = pending
                .iter()
                .position(|path| path.to_str() == Some(name))
                .with_context(|| format!("unexpected access control list header for {target}"))?;
            current = Some(pending.swap_remove(index));
        } else {
            let path: &Path = current
                .with_context(|| format!("unrecognized access control list output for {target}"))?;
            ensure!(
                deny(line),
                "{} has an access control list entry that allows changes or is unclear. Remove it",
                path.display()
            );
        }
    }
    if let Some(path) = pending.first() {
        anyhow::bail!("missing access control list header for {}", path.display());
    }
    Ok(())
}
