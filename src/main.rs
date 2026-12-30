#![forbid(unsafe_code)]

mod config;
mod run;
mod store;
mod workspace;

use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde::Serialize;
use serde_json::json;

use config::Config;
use run::{RunId, TaskRef};
use store::Store;
use workspace::WorkspaceError;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(long, global = true, default_value = "factory.json")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate the configuration file.
    CheckConfig,
    /// Resolve an existing project and a named environment without starting it.
    Resolve {
        #[arg(long)]
        workspace: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        environment: String,
    },
    /// Work with the local run history.
    Run {
        #[command(subcommand)]
        command: RunCommand,
    },
}

#[derive(Subcommand)]
enum RunCommand {
    /// Register a run for an existing DIT reference.
    Register {
        #[arg(long)]
        tracker: String,
        #[arg(long)]
        issue: NonZeroU32,
    },
    /// Read a run from the local store.
    Show { id: RunId },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config = Config::load(&cli.config)?;
    let stdout = io::stdout().lock();
    match cli.command {
        Command::CheckConfig => write_json(stdout, &json!({ "version": config.version })),
        Command::Resolve {
            workspace,
            project,
            environment,
        } => {
            let workspace = config
                .workspaces
                .get(&workspace)
                .ok_or(WorkspaceError::UnknownWorkspace(workspace))?;
            write_json(stdout, &workspace.select(&project, &environment)?)
        }
        Command::Run {
            command: RunCommand::Register { tracker, issue },
        } => {
            let task = TaskRef::new(tracker, issue)?;
            let store = Store::open_for_write(&config.database_path())?;
            let run = store.register(task)?;
            write_json(
                io::stderr().lock(),
                &json!({ "event": "run_registered", "run_id": run.id }),
            )?;
            write_json(stdout, &run)
        }
        Command::Run {
            command: RunCommand::Show { id },
        } => {
            let store = Store::open_for_read(&config.database_path())?;
            write_json(stdout, &store.run(id)?)
        }
    }
}

fn write_json(mut writer: impl Write, value: &impl Serialize) -> anyhow::Result<()> {
    serde_json::to_writer(&mut writer, value)?;
    writeln!(writer)?;
    Ok(())
}
