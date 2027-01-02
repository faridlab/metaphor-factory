use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Job, Settings, changes::blob, digest, extensions, fs, git, model_policy};
use crate::{supervisor, worktree::Worktree};

fn fingerprint(path: &Path) -> Result<Value> {
    use std::fmt::Write as _;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() > 0,
        "expected nonempty regular release file"
    );
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(hex, "{byte:02x}")?;
    }
    Ok(json!({"size":meta.len(),"sha256":hex}))
}

pub(crate) fn executable(path: &Path) -> Result<String> {
    ensure!(
        path.is_absolute()
            && extensions::operator_file(path)
            && path.metadata()?.mode() & 0o111 != 0
            // System tools belong to root. Another user must not own the program.
            && [0, nix::unistd::geteuid().as_raw()].contains(&path.metadata()?.uid()),
        "expected absolute operator executable or ./script"
    );
    Ok(fingerprint(path)?["sha256"]
        .as_str()
        .context("missing program hash")?
        .to_owned())
}

pub(crate) fn reject_shell(path: &Path) -> Result<()> {
    ensure!(
        !matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some("sh" | "bash" | "dash" | "zsh" | "fish" | "ksh" | "env")
        ),
        "expected a release program, not a shell"
    );
    Ok(())
}

fn program(job: &Job<'_>, args: &[String]) -> Result<Value> {
    let name = args.first().context("empty release command")?;
    let path = Path::new(name);
    reject_shell(path)?;
    let sha = if let Some(script) = name.strip_prefix("./") {
        let bytes = blob(job, script)?.context("missing committed release script")?;
        digest(&bytes)
    } else {
        executable(path)?
    };
    Ok(json!({"argv":digest(&serde_json::to_vec(args)?),"program":sha}))
}

impl Settings {
    pub(super) fn commands(&self, job: &Job<'_>) -> Result<Value> {
        ensure!(
            !self.artifacts.is_empty()
                && self.artifacts.iter().all(|s| model_policy::valid_id(s))
                && self.artifacts.iter().collect::<BTreeSet<_>>().len() == self.artifacts.len(),
            "invalid or duplicate artifact name"
        );
        ensure!(!self.tools.is_empty(), "configure tool version commands");
        let mut commands = BTreeMap::new();
        for (name, args) in [
            ("build", &self.build),
            ("version", &self.version_command),
            ("install", &self.install),
            ("upgrade", &self.upgrade),
        ] {
            commands.insert(name, program(job, args)?);
        }
        if let Some(args) = &self.verify {
            commands.insert("verify", program(job, args)?);
        }
        let mut tools = BTreeMap::new();
        for (name, args) in &self.tools {
            ensure!(model_policy::valid_id(name), "invalid tool name");
            tools.insert(name, program(job, args)?);
        }
        let previous = job.batch.parent.join(&self.previous);
        ensure!(
            extensions::operator_file(&previous),
            "previous package must be outside Git"
        );
        Ok(json!({"commands":commands,"tools":tools,"previous":fingerprint(&previous)?}))
    }

    pub(super) fn files(&self, dir: &Path) -> Result<Value> {
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "invalid release directory"
        );
        let mut files = BTreeMap::new();
        for name in &self.artifacts {
            files.insert(name, fingerprint(&dir.join(name))?);
        }
        Ok(json!(files))
    }
}

pub(super) struct Runner<'a> {
    pub programs: &'a Value,
    pub settings: &'a Settings,
    pub job: &'a Job<'a>,
    pub cancel: &'a AtomicBool,
}

impl Runner<'_> {
    // Each command starts from the tested commit, with no inherited build
    // directory, credentials, host HOME or outputs from another attempt.
    fn invoke(
        &self,
        args: &[String],
        output: &Path,
        artifact: Option<&Path>,
        upgrade: bool,
    ) -> Result<String> {
        let job = self.job;
        job.available()?;
        job.policy.resource_limits.check_disk(&job.history)?;
        let scratch = tempfile::tempdir_in(&job.history)?;
        let root = scratch.path().canonicalize()?;
        let checkout = Worktree::private_copy(&job.source, &job.revision, &root, None)?;
        crate::gates::verify_revision(checkout.path(), &job.revision)?;
        checkout.check_links(&job.policy.document.write_paths)?;
        checkout.link_targets(&job.revision, &job.policy.document.write_paths)?;
        let home = root.join("home");
        let target = root.join("target");
        let tmp = root.join("tmp");
        for path in [&home, &target, &tmp] {
            fs::create_dir(path)?;
        }
        let command_binding = program(job, args)?;
        ensure!(
            ["commands", "tools"]
                .into_iter()
                .any(|group| self.programs[group]
                    .as_object()
                    .is_some_and(|entries| entries.values().any(|v| v == &command_binding))),
            "release command changed"
        );
        let (name, arguments) = args.split_first().context("empty release command")?;
        let executable = if let Some(path) = name.strip_prefix("./") {
            let file = checkout.path().join(path);
            ensure!(
                file.canonicalize()? == file
                    && file.symlink_metadata()?.is_file()
                    && Some(fs::read(&file)?) == blob(job, path)?,
                "changed release script"
            );
            file
        } else {
            PathBuf::from(name)
        };
        let mut command = Command::new(executable);
        command
            .current_dir(checkout.path())
            .args(arguments)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("TMPDIR", tmp)
            .env("CARGO_TARGET_DIR", target)
            .env("CARGO_NET_OFFLINE", "true")
            .env("npm_config_offline", "true")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("RELEASE_OUTPUT", output);
        if let Some(file) = artifact {
            let inputs = root.join("artifacts");
            fs::create_dir(&inputs)?;
            let copy = inputs.join(file.file_name().context("missing artifact name")?);
            fs::copy(file, &copy)?;
            command.env("RELEASE_ARTIFACT", copy);
        }
        if upgrade {
            let old = root.join("previous-package");
            fs::copy(job.batch.parent.join(&self.settings.previous), &old)?;
            ensure!(
                fingerprint(&old)? == self.programs["previous"],
                "previous package changed"
            );
            command.env("RELEASE_PREVIOUS", old);
        }
        let result = supervisor::capture(
            command,
            job.deadline.saturating_duration_since(Instant::now()),
            self.cancel,
        )?;
        ensure!(result.status.success(), "release program failed");
        job.policy.resource_limits.check_disk(&job.history)?;
        ensure!(
            git::text(checkout.path(), &["rev-parse", "HEAD"])?.trim() == job.revision.as_str(),
            "release checkout changed commit"
        );
        Ok(String::from_utf8(result.stdout)?)
    }

    pub(super) fn build(&self, version: &str) -> Result<Value> {
        let job = self.job;
        let mut tools = BTreeMap::new();
        for (name, args) in &self.settings.tools {
            let out = tempfile::tempdir_in(&job.history)?;
            let report = self.invoke(args, out.path(), None, false)?;
            self.settings.scan(&report)?;
            ensure!(
                !report.trim().is_empty() && report.len() <= 4096,
                "invalid tool version"
            );
            tools.insert(name, report);
        }
        let output = tempfile::tempdir_in(&job.history)?;
        let dir = output.path();
        self.invoke(&self.settings.build, dir, None, false)
            .context("release build failed")?;
        let files = self.settings.files(dir)?;
        let expected = format!("{version} {}", job.revision.as_str());
        for name in &self.settings.artifacts {
            let temp = tempfile::tempdir_in(&job.history)?;
            let text = self.invoke(
                &self.settings.version_command,
                temp.path(),
                Some(&dir.join(name)),
                false,
            )?;
            ensure!(
                text.strip_suffix('\n').unwrap_or(&text) == expected,
                "package identity mismatch"
            );
        }
        ensure!(
            self.settings.files(dir)? == files,
            "package changed during inspection"
        );
        let saved = job.history.join("files");
        if saved.try_exists()? {
            // A crash after moving the output but before saving its receipt.
            let orphan = tempfile::tempdir_in(&job.history)?;
            fs::rename(&saved, orphan.path().join("unused"))?;
        }
        fs::rename(dir, &saved)?;
        Ok(json!({"tools":tools,"identity":expected,"files":files}))
    }

    pub(super) fn test(&self, upgrade: bool) -> Result<()> {
        let args = if upgrade {
            &self.settings.upgrade
        } else {
            &self.settings.install
        };
        let temp = tempfile::tempdir_in(&self.job.history)?;
        let artifact = self
            .job
            .history
            .join("files")
            .join(&self.settings.artifacts[0]);
        self.invoke(args, temp.path(), Some(&artifact), upgrade)?;
        Ok(())
    }

    pub(super) fn downloaded(&self, folder: Option<&Path>) -> Result<Value> {
        if let Some(path) = folder {
            return self.settings.files(path);
        }
        let args = self
            .settings
            .verify
            .as_ref()
            .context("supply --folder or configure verify")?;
        let temp = tempfile::tempdir_in(&self.job.history)?;
        self.invoke(args, temp.path(), None, false)?;
        self.settings.files(temp.path())
    }
}
