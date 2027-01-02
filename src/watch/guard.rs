use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Result, ensure};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, poll};

use super::{Store, now};

pub(super) struct Guard<'a> {
    path: &'a Path,
    session: i64,
    child: Child,
    restarted: Option<i64>,
}

impl<'a> Guard<'a> {
    pub fn start(path: &'a Path, session: i64) -> Result<Self> {
        let child = Command::new(std::env::current_exe()?)
            .arg("--config")
            .arg(path)
            .args(["watch", "guard"])
            .arg(session.to_string())
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(pipe) = &child.stdin {
            fcntl(pipe, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        }
        Ok(Self {
            path,
            session,
            child,
            restarted: None,
        })
    }

    pub fn check(&mut self) -> Result<()> {
        if self.child.try_wait()?.is_some() {
            ensure!(
                self.restarted.is_none_or(|at| now() - at >= 10),
                "could not keep notification guard running"
            );
            *self = Self::start(self.path, self.session)?;
            self.restarted = Some(now());
        }
        Ok(())
    }

    // Only wake early when a fact changes. A full pipe already has a wakeup.
    pub fn wake(&mut self) -> Result<()> {
        self.check()?;
        if let Some(pipe) = &mut self.child.stdin {
            let _ = pipe.write_all(b"!");
        }
        Ok(())
    }
}

impl Store {
    /// Poll the outbox independently, even after the parent process dies.
    ///
    /// # Errors
    /// Returns an error for an unusable parent pipe.
    pub fn watch_guard(&self, session: i64, settings: &crate::notify::Settings) -> Result<()> {
        let mut stdin = io::stdin();
        let mut connected = true;
        loop {
            if !self.path.try_exists().unwrap_or(true) {
                return Ok(());
            }
            let _ = self.notify(settings);
            if !connected {
                let finished = self.connection.query_row(
                    "SELECT session<>?1 OR off_at IS NOT NULL OR EXISTS(
                        SELECT 1 FROM notices WHERE fact='watch_stopped:'||watcher.beat AND closed_at IS NULL
                        AND state IN ('sent','reminded','unknown')) FROM watcher",
                    [session],
                    |r| r.get::<_, bool>(0),
                );
                if matches!(finished, Ok(true)) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_secs(10));
                continue;
            }
            let mut pipe = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
            match poll(&mut pipe, 10_000_u16) {
                Ok(0) | Err(nix::errno::Errno::EINTR) => {}
                Ok(_) => connected = stdin.read(&mut [0; 256])? != 0,
                Err(error) => return Err(error.into()),
            }
        }
    }
}
