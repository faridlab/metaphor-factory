use std::io::Write;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use metaphor_factory::workflow::definition::{self, Catalogue, File};

use crate::{Config, read_input, write_json};

#[derive(Subcommand)]
pub(crate) enum Action {
    /// List available workflow identities.
    List,
    /// Show a definition and its SHA-256.
    Show { id: String },
    /// Check one candidate file or the entire catalogue.
    Check {
        path: Option<PathBuf>,
        #[arg(long)]
        policy: Option<PathBuf>,
    },
}

pub(crate) fn run(action: Action, config: &Path, stdout: impl Write) -> anyhow::Result<()> {
    let config = config
        .try_exists()?
        .then(|| Config::load(config))
        .transpose()?;
    let catalogue = Catalogue::load(config.as_ref().map_or(&[], |c| c.workflows.as_slice()))?;
    match action {
        Action::List => write_json(
            stdout,
            &catalogue.files().map(File::summary).collect::<Vec<_>>(),
        ),
        Action::Show { id } => write_json(stdout, &catalogue.get(&id)?.show()),
        Action::Check { path, policy } => {
            let defaults = metaphor_factory::registry::Registry::default();
            let registry = config.as_ref().map_or(&defaults, |c| &c.providers);
            let agents = config.as_ref().map_or(&[][..], |c| c.agents.as_slice());
            let policy = policy.as_deref().map(read_input).transpose()?;
            let checked = if let Some(path) = path {
                vec![File::candidate(&path)?.check(policy.as_deref(), registry, agents)?]
            } else {
                catalogue.check(policy.as_deref(), registry, agents)?
            };
            write_json(stdout, &serde_json::json!({"checked":checked}))
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct Preview {
    #[arg(long)]
    policy: PathBuf,
    /// Repository used to count the routing scope.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long, default_value = "HEAD")]
    base: String,
    /// Preview a catalogue ID or candidate file without running it.
    #[arg(long)]
    workflow: Option<String>,
    /// Show variable names filtered from the current shell for each check.
    #[arg(long)]
    check_environment: bool,
}

pub(crate) fn plan(args: &Preview, config: &Path, stdout: impl Write) -> anyhow::Result<()> {
    let config = config
        .try_exists()?
        .then(|| Config::load(config))
        .transpose()?;
    let imports = config.as_ref().map_or(&[][..], |c| c.workflows.as_slice());
    let defaults = metaphor_factory::registry::Registry::default();
    let registry = config.as_ref().map_or(&defaults, |c| &c.providers);
    let agents = config.as_ref().map_or(&[][..], |c| c.agents.as_slice());
    let worker = config
        .as_ref()
        .and_then(|c| c.unattended_worker.as_ref())
        .map(metaphor_factory::isolation::WorkerConfig::limits);
    let catalogue;
    let file;
    let candidate = match args.workflow.as_deref() {
        Some(name) => {
            catalogue = Catalogue::load(imports)?;
            match catalogue.get(name) {
                Ok(selected) => Some(selected),
                Err(_) if Path::new(name).try_exists()? => {
                    file = match File::candidate(Path::new(name)) {
                        Err(metaphor_factory::workflow::WorkflowError::Definition(_, report)) => {
                            return write_json(stdout, &report);
                        }
                        result => result?,
                    };
                    Some(&file)
                }
                Err(error) => return Err(error.into()),
            }
        }
        None => None,
    };
    let plan = definition::preview_at(
        &read_input(&args.policy)?,
        candidate,
        imports,
        registry,
        agents,
        (worker, args.check_environment),
        (&args.root, &args.base),
    )?;
    write_json(stdout, &plan)
}
