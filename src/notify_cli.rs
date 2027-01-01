use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use clap::Subcommand;
use metaphor_factory::{notify::Settings, store::Store};
use nix::poll::{PollFd, PollFlags, poll};
use serde_json::json;

use crate::{Config, write_json};

#[derive(Clone, Copy, Subcommand)]
pub(crate) enum Action {
    /// Collect open decisions and deliver a due group.
    Run,
    /// List stored notices and delivery attempts.
    List,
    /// Send a fixed test message to the configured channel.
    Test,
    #[command(hide = true)]
    Worker,
}

pub(crate) fn run(action: Action, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    let path = config.database_path();
    if matches!(action, Action::List) {
        let notices = if path.try_exists()? {
            Store::open_for_read(&path)?.notices()?
        } else {
            Vec::new()
        };
        return write_json(stdout, &notices);
    }
    let Some(settings) = config.notifications.as_ref() else {
        anyhow::ensure!(!matches!(action, Action::Test), "notifications disabled");
        return write_json(stdout, &json!({"enabled":false}));
    };
    match action {
        Action::Test => {
            anyhow::ensure!(settings.test(), "notification test failed");
            write_json(stdout, &json!({"sent":true}))
        }
        Action::Worker => worker(&path, settings),
        Action::Run => {
            Store::open_for_write(&path)?.notify(settings)?;
            write_json(stdout, &json!({"enabled":true}))
        }
        Action::List => unreachable!(),
    }
}

// The queue owns the write end of an empty pipe. Closing it ends polling,
// even if the queue exits during a long job. Dispatch never waits on a channel.
pub(crate) fn watch(config: &Path) -> io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg("--config")
        .arg(config)
        .args(["notify", "worker"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
}

fn worker(path: &Path, settings: &Settings) -> anyhow::Result<()> {
    let stdin = io::stdin();
    let mut pipe = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
    let store = Store::open_for_write(path)?;
    loop {
        let _ = store.notify(settings);
        match poll(&mut pipe, 10_000_u16) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => {}
            Ok(_) => break,
            Err(error) => return Err(error.into()),
        }
    }
    // Include the last completed jobs in a one-shot pass, then recheck
    // anything still open at the end of their grouping window.
    let _ = store.notify(settings);
    if !settings.grouping_window().is_zero() {
        std::thread::sleep(settings.grouping_window());
        let _ = store.notify(settings);
    }
    Ok(())
}
