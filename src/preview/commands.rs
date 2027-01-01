//! Expand operator arguments without interpreting shell syntax.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::Record;
use crate::{git, safety, supervisor};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub(super) start: Vec<String>,
    pub(super) prepare: Option<Vec<String>>,
    pub(super) stop: Option<Vec<String>>,
    pub(super) health_path: String,
    #[serde(default = "capacity")]
    pub(super) max_concurrent: u32,
    #[serde(default = "lifetime")]
    pub(super) lifetime_seconds: u64,
    #[serde(default = "memory")]
    pub(super) min_free_memory_bytes: u64,
}

fn capacity() -> u32 {
    2
}
fn lifetime() -> u64 {
    900
}
fn memory() -> u64 {
    512 * 1024 * 1024
}

impl Settings {
    /// Check the operator file and the shape of every command before starting any of them.
    ///
    /// # Errors
    /// Refuses project configuration, unsafe paths and invalid limits.
    pub fn validate(&self, config: &Path) -> Result<()> {
        ensure!(
            crate::extensions::operator_file(config),
            "preview configuration must be outside repositories"
        );
        ensure!(
            (1..=16).contains(&self.max_concurrent)
                && (1..=86_400).contains(&self.lifetime_seconds)
                && self.min_free_memory_bytes > 0,
            "invalid preview limits"
        );
        ensure!(
            health_path(&self.health_path),
            "invalid preview health path"
        );
        ensure!(
            self.start.iter().any(|s| s.contains("{port}"))
                && self.start.iter().any(|s| s.contains("{data}")),
            "preview needs {{port}} and {{data}}"
        );
        for args in self.prepare.iter().chain([&self.start]).chain(&self.stop) {
            let program = args.first().context("empty preview command")?;
            ensure!(
                Path::new(program).is_absolute() && !program.contains(['{', '}', '\0']),
                "expected an absolute preview executable"
            );
            let scanner = crate::secret_scan::Scanner::default();
            scanner.check("preview command", &args.join(" "))?;
            for arg in &args[1..] {
                argument(arg, None)?;
            }
        }
        Ok(())
    }
}

pub(super) fn health_path(value: &str) -> bool {
    value.starts_with('/')
        && !value.starts_with("//")
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
}

fn argument(raw: &str, dir: Option<&Path>) -> Result<()> {
    let (flag, value) = raw.split_once('=').unwrap_or(("", raw));
    ensure!(
        flag.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            && !raw.starts_with('=')
            && !value.is_empty(),
        "invalid preview argument"
    );
    let (base, tail) = if value == "{data}" {
        ("data", "")
    } else if let Some(tail) = value.strip_prefix("{data}/") {
        ("data", tail)
    } else {
        ("app", value)
    };
    ensure!(
        !(tail.starts_with('/') || tail.starts_with('-') && tail.contains('/'))
            && tail
                .replace("{port}", "0")
                .replace("{name}", "n")
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)),
        "invalid preview argument"
    );
    let mut path = dir.map(|p| p.join(base));
    for part in Path::new(tail).components() {
        ensure!(
            matches!(part, Component::Normal(_) | Component::CurDir),
            "preview path escapes its directory"
        );
        if let Some(path) = &mut path {
            path.push(part);
            match path.symlink_metadata() {
                Ok(meta) => ensure!(!meta.is_symlink(), "symlink in preview argument"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

impl Record {
    pub(super) fn command(&self, dir: &Path, args: &[String]) -> Result<Command> {
        let (executable, arguments) = args.split_first().context("empty preview command")?;
        let program = Path::new(executable).canonicalize()?;
        ensure!(
            crate::extensions::outside_git(&program)
                && !program.starts_with(dir.parent().context("invalid preview directory")?)
                && program.is_file()
                && program.metadata()?.permissions().mode() & 0o111 != 0,
            "preview needs an installed operator executable"
        );
        let data = dir.join("data");
        let app = dir.join("app");
        for path in [&app, &data] {
            ensure!(path.symlink_metadata()?.is_dir(), "invalid preview folder");
        }
        // Wait for the supervisor to persist our identity before exec. Arguments
        // are positional parameters and never become part of the script.
        let mut command = Command::new("/bin/sh");
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &data)
            .env("TMPDIR", &data)
            .env("HOST", "127.0.0.1")
            .current_dir(app)
            .args(["-c", r#"read -r ready && exec "$@" </dev/null"#, "preview"])
            .arg(program);
        for raw in arguments {
            let expanded = raw
                .replace("{name}", &self.name)
                .replace("{port}", &self.port.to_string());
            argument(&expanded, Some(dir))?;
            command.arg(expanded.replace(
                "{data}",
                data.to_str().context("preview path is not UTF-8")?,
            ));
        }
        Ok(command)
    }

    pub(super) fn copy(&self, dir: &Path, source: &Path) -> Result<()> {
        let tree = dir.join("app");
        fs::create_dir(&tree)?;
        fs::create_dir(dir.join("data"))?;
        let make = || {
            let mut cmd = git::command(source);
            cmd.env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_INDEX_FILE", dir.join("index"))
                .env("GIT_WORK_TREE", &tree);
            cmd
        };
        let command = {
            // A preview never opts into local filter drivers.
            let _scope = safety::install(None);
            git::guarded(
                make,
                &[
                    "--no-replace-objects",
                    "read-tree",
                    "--reset",
                    "-u",
                    "--no-sparse-checkout",
                    self.revision.as_str(),
                ],
            )?
        };
        ensure!(
            supervisor::capture(command, Duration::from_secs(60), &AtomicBool::new(false))?
                .status
                .success(),
            "could not copy tested revision"
        );
        check_tree(&tree)
    }
}

// A local file server may follow links even when they are not named on
// the command line. Reject links outside this copy and deployment secrets.
fn check_tree(tree: &Path) -> Result<()> {
    let mut pending = vec![tree.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                ensure!(
                    path.canonicalize()?.starts_with(tree),
                    "link leaves the preview copy"
                );
            } else if kind.is_dir() {
                pending.push(path);
            } else {
                ensure!(
                    !name.contains(".production.")
                        && !name.ends_with(".production")
                        && !matches!(
                            name.as_str(),
                            "production.json" | "production.yaml" | "production.yml"
                        )
                        && (matches!(
                            name.as_str(),
                            ".gitignore" | "agents.md" | "claude.md" | ".env.example"
                        ) || !crate::secret_scan::sensitive_path(Path::new(&name))),
                    "preview copy contains sensitive configuration"
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuse_escapes_including_option_values_and_symlink_parents() -> Result<()> {
        let temp = tempfile::tempdir()?;
        fs::create_dir(temp.path().join("app"))?;
        std::os::unix::fs::symlink("/", temp.path().join("app/link"))?;
        for arg in [
            "../outside",
            "--file=/outside",
            "{data}/../other",
            "--file=link/new",
            "-f/etc/file",
            "{data}//outside",
        ] {
            assert!(argument(arg, Some(temp.path())).is_err(), "{arg}");
        }
        argument("--db={data}/local.db", Some(temp.path()))
    }
}
