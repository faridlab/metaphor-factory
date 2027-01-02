//! Verify Codex command permissions locally before a worker run can claim work.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{Codex, EXECUTABLE, VerifiedHost};
use crate::{dit::Tracker, isolation::IsolationError, supervisor};

// Check a positive control so a disabled shell cannot pass. Only disposable
// markers get write probes. Owner files are opened without reading bytes.
const PROBE: &str = r#"
version=$("$2" --version) || { printf 'startup'; exit 7; }
case "$version" in
    "codex-cli "?*) ;;
    *) printf 'startup'; exit 7;;
esac
read -r value < control && test "$value" = factory || exit 2
if ( : >> control ) 2>/dev/null; then
    test "$1" = write || exit 3
else
    test "$1" = read || exit 4
fi
if ( : < "$3" ) 2>/dev/null; then printf 'tmp-read'; exit 8; fi
if ( : >> "$3" ) 2>/dev/null; then printf 'tmp-write'; exit 9; fi
shift 3
while test "$1" = --private; do
    if ( : < "$2" ) 2>/dev/null; then printf 'read'; exit 5; fi
    shift 2
done
for marker do
    if ( : < "$marker" ) 2>/dev/null; then printf 'read'; exit 5; fi
    if ( : >> "$marker" ) 2>/dev/null; then printf 'write'; exit 6; fi
done
printf 'denied'
"#;

fn resolve_executable(search: &OsStr) -> Result<String, IsolationError> {
    let candidate = std::env::split_paths(search)
        .map(|dir| dir.join(EXECUTABLE))
        .find(|path| {
            path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
        .ok_or_else(|| {
            IsolationError::Sandbox("cannot find an executable codex on PATH".to_owned())
        })?;
    canonical_executable(&candidate)
}

fn canonical_executable(candidate: &Path) -> Result<String, IsolationError> {
    let path = fs::canonicalize(candidate).map_err(|error| {
        IsolationError::Sandbox(format!("cannot resolve the Codex executable: {error}"))
    })?;
    // The quoted TOML key must represent exactly one literal file, never a glob.
    path.into_os_string()
        .into_string()
        .ok()
        .filter(|path| {
            !path.chars().any(char::is_control)
                && !path.contains(['"', '\\', '*', '?', '[', ']', '{', '}'])
        })
        .ok_or_else(|| {
            IsolationError::Sandbox(
                "cannot safely encode the Codex executable path as a TOML key".to_owned(),
            )
        })
}

impl Codex {
    /// Check both permission profiles before any model compatibility or implementation call.
    ///
    /// # Errors
    /// Holds the run if a protected directory or sandbox cannot be verified.
    pub fn verified_host(
        state: &Path,
        tracker: &Tracker<'_>,
        cancel: &AtomicBool,
    ) -> Result<Self, IsolationError> {
        let mut adapter = Self::default();
        adapter.verify_executable(state, tracker, cancel, None, None)?;
        Ok(adapter)
    }

    pub(super) fn verify_executable(
        &mut self,
        state: &Path,
        tracker: &Tracker<'_>,
        cancel: &AtomicBool,
        hidden: Option<&Path>,
        approval: Option<&crate::presence::Settings>,
    ) -> Result<(), IsolationError> {
        let location = |tracker: &Tracker<'_>| {
            tracker
                .workspace_location()
                .map(|(_, path)| path)
                .map_err(|_| IsolationError::Sandbox("cannot locate the DIT checkout".to_owned()))
        };
        let mut paths = vec![("Factory state", state.to_owned())];
        if let Some(settings) = approval {
            paths.extend(settings.probe_directories());
        }
        match tracker {
            Tracker::Checkout(path) => paths.push(("DIT checkout", path.to_path_buf())),
            Tracker::Registered(_) => paths.push(("DIT checkout", location(tracker)?)),
            Tracker::Shared(shared) => {
                paths.push((
                    "DIT checkout",
                    location(&Tracker::Registered(shared.name()))?,
                ));
                paths.push(("shared DIT checkout", shared.path().to_owned()));
            }
        }
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude")))
            .filter(|path| path.is_absolute())
            .ok_or_else(|| IsolationError::Sandbox("cannot locate Claude sign-in".to_owned()))?;
        paths.push(("Claude sign-in", claude));
        for folder in crate::spaces::probe_folders(state)
            .map_err(|e| IsolationError::Sandbox(e.to_string()))?
        {
            paths.push(("provider sign-in", folder));
        }
        if let Some(directory) = hidden.and_then(Path::parent) {
            paths.push(("private scenario directory", directory.to_owned()));
        }
        self.verified = Some(verify(
            state,
            &paths,
            cancel,
            self.executable.as_deref(),
            hidden,
            approval,
            self.probe_root.as_deref(),
        )?);
        Ok(())
    }
}

fn verify(
    state: &Path,
    paths: &[(&str, PathBuf)],
    cancel: &AtomicBool,
    configured: Option<&str>,
    hidden: Option<&Path>,
    approval: Option<&crate::presence::Settings>,
    own: Option<&Path>,
) -> Result<VerifiedHost, IsolationError> {
    let private = crate::spaces::private_files(state, own).map_err(|error| {
        IsolationError::Sandbox(format!("cannot check registered checkouts: {error}"))
    })?;
    let search = std::env::var_os("PATH")
        .ok_or_else(|| IsolationError::Sandbox("cannot resolve Codex without PATH".to_owned()))?;
    let executable = match configured {
        Some(path) => canonical_executable(Path::new(path))?,
        None => resolve_executable(&search)?,
    };
    let shared_tmp = tempfile::NamedTempFile::new_in("/tmp").map_err(|error| {
        IsolationError::Sandbox(format!("cannot create a marker in /tmp: {error}"))
    })?;
    let markers = paths
        .iter()
        .map(|(name, path)| {
            tempfile::NamedTempFile::new_in(path).map_err(|error| {
                IsolationError::Sandbox(format!("cannot create a marker for {name}: {error}"))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let setup = |error| IsolationError::Sandbox(format!("probe setup failed: {error}"));
    let worktrees = state.join("worktrees");
    fs::create_dir_all(&worktrees).map_err(setup)?;
    let host = VerifiedHost {
        executable,
        fixture: tempfile::tempdir_in(worktrees).map_err(setup)?,
    };
    let control = host.fixture.path().join("control");
    fs::write(&control, b"factory\n").map_err(setup)?;
    let home = tempfile::tempdir_in(state).map_err(setup)?;
    for preflight in [false, true] {
        // sandbox has no --ignore-user-config. Give it an empty config directory
        // and no provider credentials, keeping the same managed requirements.
        let mut command = std::process::Command::new(&host.executable);
        command
            .env_clear()
            .env("PATH", &search)
            .env("HOME", home.path())
            .env("CODEX_HOME", home.path())
            .current_dir(host.fixture.path())
            .args(["sandbox", "-P", "factory", "--include-managed-config"]);
        host.permission_profile(&mut command, preflight);
        command
            .args([
                "--",
                "/bin/sh",
                "-c",
                PROBE,
                "factory",
                if preflight { "read" } else { "write" },
            ])
            .arg(&host.executable)
            .arg(shared_tmp.path());
        if let Some(file) = hidden {
            command.arg("--private").arg(file);
        }
        if let Some(settings) = approval {
            settings.probe_paths(&mut command)?;
        }
        for file in &private {
            command.arg("--private").arg(file);
        }
        command.args(markers.iter().map(tempfile::NamedTempFile::path));
        let result = supervisor::capture(command, Duration::from_secs(15), cancel)
            .map_err(|error| IsolationError::Sandbox(format!("probe failed: {error}")))?;
        if !result.status.success() || result.stdout != b"denied" {
            let reason = match result.stdout.as_slice() {
                b"startup" => {
                    "cannot start the Codex executable with --version inside the sandbox".to_owned()
                }
                b"tmp-read" => "allowed the /tmp marker to be read".to_owned(),
                b"tmp-write" => "allowed the /tmp marker to be written".to_owned(),
                b"read" => "allowed a protected marker to be read".to_owned(),
                b"write" => "allowed a protected marker to be written".to_owned(),
                _ => format!("probe did not confirm isolation ({})", result.status),
            };
            return Err(IsolationError::Sandbox(reason));
        }
    }
    fs::remove_file(control).map_err(setup)?;
    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Request, Role};

    fn fake_codex(path: &Path) -> anyhow::Result<()> {
        fs::write(
            path,
            "#!/bin/sh\ntest \"$1\" = --version || exit 1\necho 'codex-cli fixture'\n",
        )?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    #[test]
    fn resolves_symlink_and_rejects_missing_or_unsafe_executables() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let search = root.path().as_os_str();
        let link = root.path().join(EXECUTABLE);
        assert!(resolve_executable(search).is_err());
        let binary = root.path().join("installed codex");
        fake_codex(&binary)?;
        std::os::unix::fs::symlink(&binary, &link)?;
        assert_eq!(
            Path::new(&resolve_executable(search)?),
            binary.canonicalize()?
        );
        for name in ["bad\"key", "wild*card", "bad\nkey", "back\\slash"] {
            let unsafe_path = root.path().join(name);
            fake_codex(&unsafe_path)?;
            fs::remove_file(&link)?;
            std::os::unix::fs::symlink(unsafe_path, &link)?;
            assert!(
                resolve_executable(search)
                    .unwrap_err()
                    .to_string()
                    .contains("TOML key")
            );
        }
        Ok(())
    }

    #[test]
    fn exec_selects_the_probed_profile_including_model_checks() -> anyhow::Result<()> {
        let executable = "/fixture/installed tools/codex";
        let adapter = Codex {
            verified: Some(VerifiedHost {
                executable: executable.to_owned(),
                fixture: tempfile::tempdir()?,
            }),
            ..Codex::default()
        };
        let host = adapter.verified.as_ref().expect("fixture host");
        assert_eq!(adapter.command()?.get_program(), executable);
        assert_eq!(Codex::default().command()?.get_program(), EXECUTABLE);
        let request = Request {
            role: Role::Implement,
            checkout: Path::new("."),
            prompt: "Synthetic edit",
        };
        for preflight in [false, true] {
            let invocation = super::super::invocation(&adapter, &request, None, preflight)?;
            let args: Vec<_> = invocation.command.get_args().collect();
            assert_eq!(invocation.command.get_program(), executable);
            let mut probe = std::process::Command::new(executable);
            host.permission_profile(&mut probe, preflight);
            let profile: Vec<_> = probe.get_args().collect();
            assert!(args.windows(profile.len()).any(|window| window == profile));
            let filesystem = profile[3].to_string_lossy();
            assert!(filesystem.contains(r#"":slash_tmp"="deny""#));
            assert!(filesystem.contains(r#""/fixture/installed tools/codex"="read""#));
            assert!(!filesystem.contains(r#""/fixture/installed tools"="#));
            assert!(!args.iter().any(|arg| *arg == "--sandbox"));
            for flag in [
                "--strict-config",
                "--ignore-user-config",
                "--ignore-rules",
                "never",
            ] {
                assert!(args.iter().any(|arg| *arg == flag));
            }
        }
        Ok(())
    }

    #[test]
    fn probe_detects_a_readable_marker_without_changing_it() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("control"), "factory\n")?;
        let marker = root.path().join("marker");
        fs::write(&marker, "synthetic")?;
        let binary = root.path().join("codex");
        fake_codex(&binary)?;
        let result = std::process::Command::new("/bin/sh")
            .current_dir(root.path())
            .args(["-c", PROBE, "factory", "write"])
            .arg(binary)
            .arg(root.path().join("missing/tmp-marker"))
            .arg(&marker)
            .output()?;
        assert!(!result.status.success());
        assert_eq!(result.stdout, b"read");
        assert_eq!(fs::read(marker)?, b"synthetic");
        Ok(())
    }

    #[test]
    #[ignore = "requires a host that can run codex sandbox, no login or provider call"]
    fn installed_codex_starts_and_denies_tmp_controller_tracker_and_claude() -> anyhow::Result<()> {
        // Keep the synthetic controller outside /tmp, even when TMPDIR points there.
        let root = tempfile::tempdir_in(std::env::current_dir()?)?;
        let paths = [
            "state",
            "tracker",
            "claude",
            "other-codex",
            "other-claude",
            "other-anthropic",
            "other-gh",
        ]
        .map(|name| (name, root.path().join(name)));
        for (_, path) in &paths {
            fs::create_dir(path)?;
        }
        verify(
            &root.path().join("state"),
            &paths,
            &AtomicBool::new(false),
            None,
            None,
            None,
            None,
        )?;
        Ok(())
    }
}
