//! Only the provider CLI interprets its credentials. Never relay status output.
use super::{Account, sign_in};
use crate::git;
use anyhow::{Context, Result, ensure};
use std::{path::Path, process::Command, sync::atomic::AtomicBool, time::Duration};

fn github(url: &str) -> Result<bool> {
    if Path::new(url).is_absolute() || url.starts_with("./") || url.starts_with("../") {
        return Ok(false);
    }
    ensure!(
        url.strip_prefix("https://github.com/")
            .is_some_and(|tail| !tail.is_empty()
                && !tail.contains(['@', '\\', '?', '#'])
                && !tail.chars().any(char::is_whitespace)),
        "Private sign-ins require an HTTPS github.com remote without user information \
         or a local path. SSH cannot be separated."
    );
    Ok(true)
}

fn isolate(command: &mut Command, home: &Path, git: bool) {
    for key in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "GH_HOST",
        "SSH_AUTH_SOCK",
        "SSH_ASKPASS",
        "GIT_ASKPASS",
        "GIT_SSH",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG",
        "GIT_SSL_CERT",
        "GIT_SSL_KEY",
        "GIT_SSH_VARIANT",
        "GIT_PROXY_COMMAND",
        "GIT_EXEC_PATH",
        "CODEX_HOME",
        "CODEX_API_KEY",
        "OPENAI_API_KEY",
        "CLAUDE_CONFIG_DIR",
        "ANTHROPIC_CONFIG_DIR",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
    ] {
        command.env_remove(key);
    }
    command
        .env("HOME", home)
        .env("GH_CONFIG_DIR", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "/usr/bin/false")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1");
    if git {
        command.args([
            "-c",
            "credential.helper=",
            "-c",
            "credential.helper=!gh auth git-credential",
            "-c",
            "http.followRedirects=false",
        ]);
    }
}

fn active(bytes: &[u8], home: &Path) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    let file = home.join("hosts.yml");
    value["hosts"]["github.com"]
        .as_array()
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["active"] == true && entry["tokenSource"].as_str() == file.to_str()
            })
        })
}

impl Account {
    pub(crate) fn check_github(&self) -> Result<()> {
        let Some(folder) = self.folder() else {
            return Ok(());
        };
        let home = self.github_home()?;
        let mut command = crate::provider::provider_process("gh", &[]);
        isolate(&mut command, &home, false);
        command.current_dir("/").args([
            "auth",
            "status",
            "--hostname",
            "github.com",
            "--json",
            "hosts",
        ]);
        let result =
            crate::supervisor::capture(command, Duration::from_secs(30), &AtomicBool::new(false));
        ensure!(
            result.is_ok_and(|out| out.status.success() && active(&out.stdout, &home)),
            "{} needs a GitHub file sign-in. {} stores a readable token here \
             with less protection than the system keychain.",
            self.label(),
            sign_in::login(&folder.to_string_lossy(), "gh")
        );
        Ok(())
    }

    pub(super) fn github_home(&self) -> Result<std::path::PathBuf> {
        let home = self.directory("gh").with_context(|| {
            format!(
                "{} requires a private gh folder to use GitHub",
                self.label()
            )
        })?;
        sign_in::private(&home.join("hosts.yml"), true)?;
        Ok(home)
    }

    pub(crate) fn gh(&self, command: &mut Command) -> Result<()> {
        if self.folder().is_some() {
            self.check_github()?;
            isolate(command, &self.github_home()?, false);
        }
        Ok(())
    }

    // Validate before constructing either the configuration probe or the remote command.
    pub(crate) fn git_remote(&self, root: &Path, url: &str) -> Result<()> {
        if self.folder().is_none() {
            return Ok(());
        }
        if github(url)? {
            self.check_github()?;
        } else {
            let home = self.current_folder()?.join("gh");
            if sign_in::exists(&home)? {
                sign_in::private(&home, false)?;
            }
        }

        let unsafe_settings = concat!(
            r"^(url\..*\.(insteadof|pushinsteadof)|",
            r"http(\..*)?\.(extraheader|cookiefile|sslcert|sslkey)|",
            r"core\.askpass)$"
        );
        let result = self
            .git_command(root, url)
            .args(["config", "--name-only", "--get-regexp", unsafe_settings])
            .output()?;
        ensure!(
            result.status.code() == Some(1),
            "Private Git sign-ins refuse local URL rewrites, credentials and askpass programs"
        );
        Ok(())
    }

    pub(crate) fn git_command(&self, root: &Path, url: &str) -> Command {
        let mut command = git::command(root);
        if let Some(folder) = self.folder() {
            isolate(&mut command, &folder.join("gh"), true);
            command.env(
                "GIT_ALLOW_PROTOCOL",
                if url.starts_with("https://") {
                    "https"
                } else {
                    "file"
                },
            );
        }
        command
    }

    pub(crate) fn remote_text(&self, root: &Path, url: &str, args: &[&str]) -> Result<String> {
        if self.folder().is_none() {
            return Ok(git::text(root, args)?);
        }
        self.git_remote(root, url)?;
        let output = git::guarded(|| self.git_command(root, url), args)?.output()?;
        ensure!(output.status.success(), "Remote Git operation failed");
        Ok(String::from_utf8(output.stdout)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_private_helper_can_answer_git() -> Result<()> {
        use std::{fs, io::Write, os::unix::fs::PermissionsExt, process::Stdio};
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let home = root.join("private");
        fs::create_dir(&home)?;
        let helper = root.join("gh");
        fs::write(
            &helper,
            r#"#!/bin/sh
test "$HOME" = "$GH_CONFIG_DIR" && test -z "$GH_TOKEN" && test -z "$SSH_AUTH_SOCK" || exit 2
touch "$HOME/called"
exit 1
"#,
        )?;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
        let search = std::env::join_paths([root, Path::new("/usr/bin"), Path::new("/bin")])?;
        let command = || {
            let mut cmd = Command::new("git");
            cmd.current_dir(root)
                .env_clear()
                .env("HOME", root)
                .env("PATH", &search)
                .env("GIT_CONFIG_NOSYSTEM", "1");
            cmd
        };
        assert!(command().args(["init", "-q"]).status()?.success());
        let settings = r#"
[credential]
    helper = "!touch foreign"
[credential "https://github.com"]
    helper = "!touch foreign"
"#;
        fs::write(root.join(".gitconfig"), settings)?;
        fs::write(root.join(".git/config"), settings)?;
        fs::write(root.join(".netrc"), "machine github.com login foreign")?;
        let mut git = command();
        git.env("GH_TOKEN", "foreign")
            .env("SSH_AUTH_SOCK", "foreign");
        isolate(&mut git, &home, true);
        let mut child = git
            .args(["credential", "fill"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"protocol=https\nhost=github.com\n\n")?;
        assert!(!child.wait()?.success());
        assert!(home.join("called").exists());
        assert!(!root.join("foreign").exists());
        Ok(())
    }

    #[test]
    fn rejects_fallbacks_and_foreign_sources() -> Result<()> {
        for url in [
            "git@github.com:org/repo",
            "https://user@github.com/org/repo",
            "ssh://github.com/org/repo",
            "https://github.com.example.org/repo",
            "https://example.org/org/repo",
        ] {
            assert!(github(url).is_err());
        }
        assert!(github("https://github.com/org/repo.git")?);
        assert!(!github("/local/repository")?);
        let home = Path::new("/example/gh");
        for source in [
            "default",
            "GH_TOKEN",
            "/other/gh/hosts.yml",
            "/example/gh/../hosts.yml",
            "/example/gh/hosts.yml",
        ] {
            let status =
                serde_json::json!({"hosts":{"github.com":[{"active":true,"tokenSource":source}]}});
            assert_eq!(
                active(&serde_json::to_vec(&status)?, home),
                source == "/example/gh/hosts.yml"
            );
        }
        Ok(())
    }
}
