use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Subcommand};
use metaphor_factory::{
    health::{self, Measure},
    store::Store,
};
use serde::Deserialize;

use crate::{Config, Target, write_json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limit {
    pub workspace: String,
    pub project: String,
    pub repair_label: String,
    pub limits: BTreeMap<Measure, usize>,
}

impl Config {
    pub(crate) fn health_limit(&self, workspace: &str, project: &str) -> Option<&Limit> {
        self.health_limits
            .iter()
            .find(|l| l.workspace == workspace && l.project == project)
    }
}

#[derive(Subcommand)]
pub(crate) enum View {
    /// Measure a local revision. Supply a configured target to record it.
    Measure(Source),
    /// Compare a result with its base, including additions separately.
    Compare {
        #[command(flatten)]
        source: Source,
        #[arg(long)]
        base: String,
    },
    /// Compare finished routed runs for a UTC month (YYYY-MM).
    Profiles {
        #[arg(long)]
        month: String,
    },
    /// Count merged changes and answered questions per important area.
    Unread {
        #[arg(long, default_value_t = 30)]
        days: u32,
    },
    /// Show stored samples, weekly observations and proposed repairs.
    Trend {
        #[arg(long)]
        workspace: String,
        #[arg(long)]
        project: String,
    },
}

#[derive(Args)]
pub(crate) struct Source {
    #[arg(long, conflicts_with = "workspace")]
    root: Option<PathBuf>,
    #[arg(long, default_value = "HEAD")]
    revision: String,
    #[arg(long, requires_all = ["project","environment"])]
    workspace: Option<String>,
    #[arg(long, requires = "workspace")]
    project: Option<String>,
    #[arg(long, requires = "workspace")]
    environment: Option<String>,
}

pub(crate) fn run(
    view: View,
    load: impl FnOnce() -> Result<Config, crate::config::ConfigError>,
    out: impl Write,
) -> Result<()> {
    let (source, base) = match view {
        View::Measure(source) => (source, None),
        View::Compare { source, base } => (source, Some(base)),
        View::Profiles { month } => {
            let store = Store::open_for_read(&load()?.database_path())?;
            return write_json(out, &store.profile_month(&month)?);
        }
        View::Unread { days } => {
            let store = Store::open_for_read(&load()?.database_path())?;
            return write_json(out, &store.unread(days)?);
        }
        View::Trend { workspace, project } => {
            let config = load()?;
            let label = config
                .health_limit(&workspace, &project)
                .map_or("repair", |l| l.repair_label.as_str());
            let store = Store::open_for_read(&config.database_path())?;
            return write_json(out, &store.health_trend(&workspace, &project, label)?);
        }
    };
    let Source {
        root,
        revision,
        workspace,
        project,
        environment,
    } = source;
    let mut record = None;
    let root = if let (Some(workspace), Some(project), Some(environment)) =
        (workspace, project, environment)
    {
        let target = Target {
            workspace,
            project,
            environment,
        };
        let config = load()?;
        let path = target.resolve(&config)?.project_root;
        record = Some((config.database_path(), target));
        path
    } else {
        root.unwrap_or_else(|| ".".into())
    };
    let (_done, wait) = std::sync::mpsc::channel::<()>();
    let _ = std::thread::Builder::new()
        .name("health-progress".into())
        .spawn(move || {
            if matches!(
                wait.recv_timeout(std::time::Duration::from_secs(3)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                eprintln!("Health scan in progress, reading committed sources and Git history...");
            }
        });
    let save = |before: Option<&health::Measurement>, after: &health::Measurement| -> Result<()> {
        if let Some((path, target)) = &record {
            if !after.complete() || before.is_some_and(|report| !report.complete()) {
                eprintln!("Incomplete copy coverage. No health sample recorded.");
                return Ok(());
            }
            Store::open_for_write(path)?.record_health(
                &target.workspace,
                &target.project,
                before,
                after,
            )?;
        }
        Ok(())
    };
    if let Some(base) = base {
        let report = health::compare(&root, &base, &revision)?;
        save(Some(&report.base), &report.result)?;
        write_json(out, &report)
    } else {
        let report = health::measure(&root, &revision)?;
        save(None, &report)?;
        write_json(out, &report)
    }
}
