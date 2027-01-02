use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{Config, read_input};
use metaphor_factory::{provider::Role, registry::Registry, workflow::Policy};

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Print the local role prompt. No gates, provider or tracker are started.
    Preview {
        #[arg(long)]
        policy: PathBuf,
        #[arg(long)]
        task: PathBuf,
        #[arg(long, value_enum)]
        role: Role,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long, default_value = ".")]
        scope: PathBuf,
        #[arg(long, alias = "base", default_value = "HEAD")]
        revision: String,
    },
}

pub(crate) fn run(action: &Action, config: &Path, mut stdout: impl Write) -> anyhow::Result<()> {
    let Action::Preview {
        policy: path,
        task,
        role,
        root,
        scope,
        revision,
    } = action;
    let config = config
        .try_exists()?
        .then(|| Config::load(config))
        .transpose()?;
    let imports = config.as_ref().map_or(&[][..], |c| c.workflows.as_slice());
    let defaults = Registry::default();
    let registry = config.as_ref().map_or(&defaults, |c| &c.providers);
    let mut policy =
        Policy::decode_scoped(&read_input(path)?, imports, registry, root, revision, None)?;
    policy.bind_workspace(Config::preview_rules(config.as_ref(), root)?)?;
    policy.bind_path(root, path)?;
    if let Some(config) = &config {
        policy.bind_decision_sources(&config.decision_sources)?;
        policy.resolve_with_agents(&config.providers, &config.agents)?;
    } else {
        policy.resolve_providers(registry)?;
    }
    let task = String::from_utf8(read_input(task)?)?;
    let prompt = policy.preview_prompt(
        root,
        scope,
        revision,
        *role,
        &task,
        config.as_ref().map(Config::state_dir),
    )?;
    stdout.write_all(prompt.as_bytes())?;
    Ok(())
}
