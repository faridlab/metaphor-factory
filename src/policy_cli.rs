use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use clap::{Args, Subcommand};
use metaphor_factory::isolation::IsolationError;
use metaphor_factory::workflow::{Policy, proposal::Proposal};
use serde_json::{Value, json};

use crate::{Config, read_input, write_json};

#[derive(Args)]
pub(crate) struct Source {
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long, default_value = "HEAD")]
    base: String,
}

#[derive(Subcommand)]
pub(crate) enum Action {
    /// Print a proposed policy and its sources without running repository code.
    Init {
        #[command(flatten)]
        source: Source,
        /// Create a new policy file. Never replace an existing file.
        #[arg(long)]
        output: Option<PathBuf>,
        /// Run each proposed check in the configured offline worker.
        #[arg(long)]
        check: bool,
    },
    /// Compare an existing policy with a fresh proposal without running commands.
    Diff {
        file: PathBuf,
        #[command(flatten)]
        source: Source,
    },
}

pub(crate) fn run(action: Action, config: &Path, stdout: impl Write) -> Result<()> {
    match action {
        Action::Init {
            source,
            output,
            check,
        } => {
            let mut proposal = Proposal::read(&source.root, &source.base)?;
            if check && proposal.policy.is_some() {
                if !config.try_exists()? {
                    return Err(IsolationError::Required.into());
                }
                let config = config.canonicalize()?;
                ensure!(
                    !config.starts_with(source.root.canonicalize()?),
                    "use --config with an operator-owned worker configuration outside the repository"
                );
                let worker = Config::load(&config)?
                    .unattended_worker
                    .ok_or(IsolationError::Required)?
                    .open()?;
                proposal.check(&source.root, &worker)?;
            }
            if let Some(path) = output {
                let Some(policy) = &proposal.policy else {
                    write_json(stdout, &proposal)?;
                    anyhow::bail!("Cannot write an incomplete policy");
                };
                let bytes = serde_json::to_vec_pretty(policy)?;
                File::create_new(path)?.write_all(&bytes)?;
            }
            write_json(stdout, &proposal)
        }
        Action::Diff { file, source } => {
            let bytes = read_input(&file)?;
            Policy::decode(&bytes)?;
            let current: Value = serde_json::from_slice(&bytes)?;
            let proposal = Proposal::read(&source.root, &source.base)?;
            let changes = proposal.policy.as_ref().map(|proposed| {
                let fields: BTreeSet<_> = [proposed, &current]
                    .into_iter()
                    .filter_map(Value::as_object)
                    .flat_map(serde_json::Map::keys)
                    .collect();
                fields
                    .into_iter()
                    .filter(|key| current.get(*key) != proposed.get(*key))
                    .map(|key| json!({"field":key,"before":current[key],"after":proposed[key]}))
                    .collect::<Vec<_>>()
            });
            let mut report = serde_json::to_value(proposal)?;
            report["changes"] = json!(changes);
            write_json(stdout, &report)
        }
    }
}
