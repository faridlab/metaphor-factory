use std::io::Write;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use metaphor_factory::agent::{Agent, Catalogue};
use metaphor_factory::registry::Registry;
use metaphor_factory::workflow::Policy;

use crate::{Config, read_input, write_json};

#[derive(Subcommand)]
pub(crate) enum Action {
    #[command(hide = true)]
    Bridge { socket: PathBuf },
    /// Hash a checked text skill directory without loading a configuration.
    SkillHash { directory: PathBuf },
    /// Hash a saved MCP tools array without starting a server.
    ToolsHash { file: PathBuf },
    /// Show each seat's duties, limits, inputs, outputs and allowed messages.
    Duties,
    /// List available agent identities.
    List,
    /// Show a checked definition and its SHA-256.
    Show { id: String },
    /// Validate one JSON file or all agents against the selected policy.
    Check {
        path: Option<PathBuf>,
        #[arg(long)]
        policy: Option<PathBuf>,
    },
}

pub(crate) fn run(action: Action, config: &Path, stdout: impl Write) -> anyhow::Result<()> {
    let load = || -> anyhow::Result<_> {
        let config = config
            .try_exists()?
            .then(|| Config::load(config))
            .transpose()?;
        let catalogue = Catalogue::load(config.as_ref().map_or(&[], |c| c.agents.as_slice()))?;
        Ok((config, catalogue))
    };
    match action {
        Action::Bridge { socket } => Ok(metaphor_factory::extensions::bridge(&socket)?),
        Action::SkillHash { directory } => {
            let sha256 = metaphor_factory::extensions::skill_hash(&directory)?;
            write_json(stdout, &serde_json::json!({"sha256":sha256}))
        }
        Action::ToolsHash { file } => {
            let tools_sha256 = metaphor_factory::extensions::tools_hash(&read_input(&file)?)?;
            write_json(stdout, &serde_json::json!({"tools_sha256":tools_sha256}))
        }
        Action::Duties => write_json(stdout, &metaphor_factory::team::DUTIES),
        Action::List => write_json(
            stdout,
            &load()?.1.agents().map(Agent::summary).collect::<Vec<_>>(),
        ),
        Action::Show { id } => write_json(stdout, load()?.1.get(&id)?),
        Action::Check { path, policy } => {
            let (config, catalogue) = load()?;
            let defaults = Registry::default();
            let registry = config.as_ref().map_or(&defaults, |c| &c.providers);
            let policy = match policy {
                Some(file) => Some(Policy::decode_scoped(
                    &read_input(&file)?,
                    config.as_ref().map_or(&[], |c| c.workflows.as_slice()),
                    registry,
                    Path::new("."),
                    "HEAD",
                    None,
                )?),
                None => None,
            };
            let checked = catalogue.check(path.as_deref(), policy, registry)?;
            write_json(stdout, &serde_json::json!({"checked":checked}))
        }
    }
}
