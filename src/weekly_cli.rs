use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use metaphor_factory::workflow::weekly::{Action, Operator, release::Action as ReleaseAction};

use crate::{Config, write_json};

pub(crate) fn run(
    action: Option<Action>,
    config: &Config,
    path: &Path,
    stdout: impl Write,
) -> Result<()> {
    let settings = config
        .weekly
        .as_ref()
        .context("configure weekly.repositories first")?;
    write_json(
        stdout,
        &settings.execute(
            action.unwrap_or_default(),
            &operator(config, &std::path::absolute(path)?),
        )?,
    )
}

pub(crate) fn release(
    action: &ReleaseAction,
    config: &Config,
    path: &Path,
    stdout: impl Write,
) -> Result<()> {
    let result = action.execute(
        &config.releases,
        &operator(config, &std::path::absolute(path)?),
    )?;
    write_json(crate::console::Terminal(stdout), &result)
}

fn operator<'a>(config: &'a Config, path: &'a Path) -> Operator<'a> {
    Operator {
        config: path,
        state: config.state_dir(),
        limits: &config.resource_limits,
        worker: config.unattended_worker.as_ref(),
        workflows: &config.workflows,
        approval: config.approval.as_ref(),
        notifications: config.notifications.as_ref(),
        retention_days: config.retention_days,
    }
}

pub(crate) fn deploy(
    action: &metaphor_factory::workflow::weekly::deploy::Action,
    config: Result<Config, crate::config::ConfigError>,
    path: &Path,
    stdout: impl Write,
) -> Result<()> {
    let config = config.map_err(|_| anyhow::anyhow!("invalid deployment configuration"))?;
    let result = action.execute(
        &config.deployments,
        &config.releases,
        &operator(&config, &std::path::absolute(path)?),
    )?;
    write_json(crate::console::Terminal(stdout), &result)
}
