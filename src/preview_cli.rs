use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use metaphor_factory::{run::RunId, store::Store};
use serde_json::{Value, json};

use crate::{Config, write_json};

#[derive(Clone, Copy, Subcommand)]
pub(crate) enum Action {
    /// Serve a private copy of the current reviewed revision.
    Start { id: RunId },
    /// Show live previews and reclaim abandoned previews.
    List,
    /// Stop one preview and remove its files.
    Stop { id: RunId },
    #[command(hide = true)]
    Worker { id: RunId },
}

pub(crate) fn run(action: Action, config: &Config, path: &Path, mut out: impl Write) -> Result<()> {
    let database = config.database_path();
    match action {
        Action::Start { id } => {
            ensure!(config.preview.is_some(), "previews are disabled");
            start(path, id, out)
        }
        Action::List if !database.try_exists()? => write_json(out, &json!([])),
        Action::List => write_json(out, &Store::open_for_read(&database)?.previews()?),
        Action::Stop { id } => {
            let stopped = Store::open_for_read(&database)?.stop_preview(id)?;
            write_json(out, &json!({"run":id,"stopped":stopped}))
        }
        Action::Worker { id } => {
            let settings = config.preview.as_ref().context("previews are disabled")?;
            let store = Store::open_for_read(&database)?;
            let mut announced = false;
            let result = settings.supervise(&store, id, |view| {
                write_json(&mut out, view)?;
                out.flush()?;
                announced = true;
                Ok(())
            });
            if let Err(error) = result
                && !announced
            {
                let message = error.to_string();
                write_json(
                    out,
                    &json!({"error": &message[..message.floor_char_boundary(3072)]}),
                )?;
            }
            Ok(())
        }
    }
}

fn start(path: &Path, id: RunId, out: impl Write) -> Result<()> {
    // Only the first line crosses the startup pipe. The supervisor keeps
    // ownership of the app after this command exits.
    let mut worker = Command::new(std::env::current_exe()?)
        .arg("--config")
        .arg(path)
        .args(["preview", "worker", &id.get().to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let mut line = String::new();
    BufReader::new(
        worker
            .stdout
            .take()
            .context("missing preview startup pipe")?,
    )
    .read_line(&mut line)?;
    if line.is_empty() {
        worker.wait()?;
        anyhow::bail!("preview supervisor exited before startup");
    }
    let view: Value = serde_json::from_str(&line)?;
    if let Some(message) = view["error"].as_str() {
        worker.wait()?;
        anyhow::bail!("{message}");
    }
    ensure!(worker.try_wait()?.is_none(), "preview ended during startup");
    write_json(out, &view)
}
