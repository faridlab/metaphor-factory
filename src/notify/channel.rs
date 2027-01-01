use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::Deserialize;

use crate::secret_scan::Scanner;

pub(super) const MAX_BYTES: usize = 2048;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Channel {
    Extension(crate::extensions::program::Reference),
    Command {
        program: PathBuf,
        #[serde(default)]
        args: Vec<String>,
    },
    #[cfg(target_os = "macos")]
    Macos,
}

impl Channel {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Extension(reference) => reference.valid(),
            Self::Command { program, args } => {
                program.is_absolute()
                    && !program.as_os_str().as_encoded_bytes().contains(&0)
                    && args.iter().all(|arg| !arg.contains('\0'))
            }
            #[cfg(target_os = "macos")]
            Self::Macos => true,
        }
    }

    pub(super) fn send(&self, text: &str) -> bool {
        if text.len() > MAX_BYTES || Scanner::default().check("notification", text).is_err() {
            return false;
        }
        let mut command;
        match self {
            Self::Extension(reference) => return reference.deliver(text),
            Self::Command { program, args } => {
                command = Command::new(program);
                command.args(args).stdin(Stdio::piped());
            }
            #[cfg(target_os = "macos")]
            Self::Macos => {
                command = Command::new("/usr/bin/osascript");
                command.args(["-e", "on run argv\ndisplay notification (item 1 of argv) with title \"Factory\"\nend run", "--", text])
                    .stdin(Stdio::null());
            }
        }
        let started = Instant::now();
        let Ok(mut child) = command
            .env_clear()
            .current_dir("/")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
        else {
            return false;
        };
        // A single bounded message fits in an empty pipe on both supported systems.
        let written = child
            .stdin
            .take()
            .is_none_or(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
        while written && started.elapsed() < Duration::from_secs(3) {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        if let Ok(group) = i32::try_from(child.id()) {
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
        false
    }
}
