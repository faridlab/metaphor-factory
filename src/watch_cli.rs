use anyhow::{Context, Result, ensure};
use metaphor_factory::{history, store::Store, watch::Monitor};
use serde_json::json;
use std::io::Write;
use std::path::Path;

use crate::{Config, execution, write_json};

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Observe the configured services in the foreground.
    Run,
    /// Inspect a single reading and the sanitized evidence without saving.
    Preview { target: String },
    /// Check whether every monitored target is healthy.
    Status {
        #[arg(long)]
        check: bool,
    },
    /// Inspect one incident and optionally its private excerpts.
    Show {
        incident: i64,
        #[arg(long)]
        evidence: bool,
    },
    /// Disable a stopped watcher and close outstanding incidents.
    Off {
        #[arg(long)]
        reason: String,
    },
    #[command(hide = true)]
    Guard { session: i64 },
}

pub(crate) fn run(action: &Action, path: &Path, stdout: impl Write) -> Result<()> {
    // A command-wide safety scope would also stop the free observations.
    let config = Config::load(path)?;
    let database = config.database_path();
    match action {
        Action::Run => {
            ensure!(
                config.notifications.is_some(),
                "configure notifications first, the watcher could not tell anybody"
            );
            Monitor {
                settings: config.watch.context("watch is not configured")?,
                deployments: config.deployments,
                providers: config.providers,
                approval: config.approval,
                watchdog: config.watchdog,
                limits: config.provider_limits,
                limit_checks: config.limit_checks,
                retention_days: config.retention_days.unwrap_or(30),
                database,
            }
            .run(path, &execution::cancellation(false)?)
        }
        Action::Guard { session } => Store::open_for_write(&database)?.watch_guard(
            *session,
            config
                .notifications
                .as_ref()
                .context("notifications disabled")?,
        ),
        Action::Preview { target } => write_json(
            stdout,
            &config
                .watch
                .context("watch is not configured")?
                .preview(target, &config.deployments)?,
        ),
        Action::Status { check } => {
            let report = if database.try_exists()? {
                Store::open_for_read(&database)?.watch_status()?
            } else {
                json!({"state":"never started","ok":false})
            };
            write_json(stdout, &report)?;
            ensure!(!check || report["ok"] == true, "watch is not healthy");
            Ok(())
        }
        Action::Show { incident, evidence } => write_json(
            stdout,
            &Store::open_for_read(&database)?.watch_show(*incident, *evidence)?,
        ),
        Action::Off { reason } => {
            Store::open_for_write(&database)?
                .watch_off(reason)
                .inspect_err(|error| {
                    history::failed_command(&database, "watch-off", None, error);
                })?;
            write_json(stdout, &json!({"state":"off"}))
        }
    }
}
