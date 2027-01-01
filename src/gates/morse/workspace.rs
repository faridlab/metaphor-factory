//! Commit only the tested inputs and registration. Keep machine settings out of Git.
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use super::{GateError, ResultRow, Run, Target, contract, digest, runner::remaining};
use crate::{git, supervisor};

pub(super) fn private_dir() -> Result<tempfile::TempDir, GateError> {
    Ok(tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?)
}

pub(super) fn isolate(command: &mut Command, home: &Path, root: &Path) {
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(root);
}

fn write(root: &Path, path: &str, bytes: &[u8]) -> Result<(), GateError> {
    let file = root.join(path);
    fs::create_dir_all(file.parent().ok_or(GateError::MorsePolicy)?)?;
    File::create_new(file)?.write_all(bytes)?;
    Ok(())
}

impl Target {
    pub(super) fn stage(
        &self,
        run: &Run<'_>,
        home: &Path,
        row: &ResultRow,
        spec_hash: &str,
        deadline: Instant,
    ) -> Result<std::path::PathBuf, GateError> {
        let root = home.join("work");
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let git = |args: &[&str]| -> Result<(), GateError> {
            // git::command disables hooks. Clear inherited identity, index and config overrides.
            let mut command = git::command(&root);
            isolate(&mut command, home, &root);
            command.arg("--literal-pathspecs").args(args);
            if !supervisor::capture(command, remaining(deadline)?, run.cancel)?
                .status
                .success()
            {
                return Err(GateError::MorsePolicy);
            }
            Ok(())
        };
        git(&["init", "-q", "--template="])?;
        let scenario = &self.scenarios[&row.name];
        for (file, expected) in [
            (&scenario.file, row.sha256.as_str()),
            (&self.specification, spec_hash),
        ] {
            let bytes = contract::required(run.root, run.tested, file)?;
            if file == &self.specification {
                contract::check_servers(&bytes, self.socket(run.port)?)?;
            }
            if digest(&bytes) != expected {
                return Err(GateError::StaleRevision);
            }
            write(&root, file, &bytes)?;
        }
        let registration = format!(
            "schema_version: 1\nlayout: root\nnumbering: local\nspecs:\n  - {{ id: {}, path: \"{}\" }}\n",
            self.spec_id, self.specification
        );
        write(&root, ".dit/config.yaml", registration.as_bytes())?;
        git(&[
            "add",
            "--",
            ".dit/config.yaml",
            &scenario.file,
            &self.specification,
        ])?;
        git(&[
            "-c",
            "user.name=Factory",
            "-c",
            "user.email=factory@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Check the selected Morse scenario",
        ])?;
        Ok(root)
    }

    pub(super) fn settings(
        &self,
        root: &Path,
        environment: &str,
        socket: SocketAddr,
    ) -> Result<(), GateError> {
        let mut yaml =
            format!("envs:\n  {environment}:\n    server: \"http://{socket}\"\n").into_bytes();
        if !self.vars.is_empty() {
            yaml.extend_from_slice(b"    vars:\n");
            for (key, value) in &self.vars {
                writeln!(yaml, "      {key}: {}", serde_json::to_string(value)?)?;
            }
        }
        writeln!(yaml, "allow_hosts:\n  - \"{socket}\"")?;
        write(root, ".dit/morse.local.yaml", &yaml)
    }
}
