use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use metaphor_factory::workflow::weekly::{Action, Operator};

use crate::{Config, write_json};

pub(crate) fn run(action: Action, config: &Config, path: &Path, stdout: impl Write) -> Result<()> {
    let settings = config
        .weekly
        .as_ref()
        .context("configure weekly.repositories first")?;
    let path = std::path::absolute(path)?;
    let operator = Operator {
        config: &path,
        state: config.state_dir(),
        limits: &config.resource_limits,
        worker: config.unattended_worker.as_ref(),
        workflows: &config.workflows,
        notifications: config.notifications.as_ref(),
        retention_days: config.retention_days,
    };
    write_json(stdout, &settings.execute(action, &operator)?)
}
