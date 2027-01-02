use std::{io::Write, path::PathBuf};

use anyhow::{Context, Result};
use metaphor_factory::{
    change_set::{ChangeSets, Definition},
    run::RunId,
    store::Store,
};
use serde_json::json;

use crate::{Config, integration_cli, write_json};

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    Define {
        file: PathBuf,
    },
    Attach {
        name: String,
        project: String,
        #[arg(long)]
        run: RunId,
    },
    Test {
        name: String,
        #[arg(long)]
        again: bool,
    },
    Show {
        name: String,
        #[arg(long)]
        digest: bool,
    },
    List,
    Approve {
        name: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        operator: String,
    },
    Integrate {
        name: String,
    },
    Close {
        name: String,
        #[arg(long)]
        operator: String,
    },
}

pub(crate) fn run(action: &Action, config: &Config, mut out: impl Write) -> Result<()> {
    let path = config.database_path();
    if let Action::Define { file } = action {
        let definition = Definition::read(file)?;
        let workspace = config
            .workspaces
            .get(&definition.workspace)
            .with_context(|| format!("unknown workspace {}", definition.workspace))?;
        let environment = definition.environment.clone();
        let name = definition.define(&path, &config.workflows, workspace.graph()?, |name| {
            Ok(workspace.select(name, &environment)?.project_root)
        })?;
        return write_json(out, &json!({"name":name}));
    }
    let store = if matches!(action, Action::Show { .. } | Action::List) {
        Store::open_for_read(&path)?
    } else {
        Store::open_for_write(&path)?
    };
    let sets = ChangeSets {
        store: &store,
        workflows: &config.workflows,
        settings: config.approval.as_ref(),
        limits: &config.resource_limits,
    };
    let view = match action {
        Action::Define { .. } => unreachable!(),
        Action::List => sets.list()?,
        Action::Show { name, digest } => sets.show(name, *digest)?,
        Action::Attach { name, project, run } => {
            sets.attach(name, project, *run)?;
            json!({"name":name,"project":project,"run":run})
        }
        Action::Close { name, operator } => sets.close(name, operator)?,
        Action::Test { name, again } => {
            sets.test(name, *again)?;
            sets.show(name, false)?
        }
        Action::Approve {
            name,
            digest,
            operator,
        } => {
            sets.approve(name, digest, operator)?;
            sets.show(name, false)?
        }
        Action::Integrate { name } => {
            let result = sets.integrate(name, &|step, policy| {
                integration_cli::deliver(step, policy, config)
            })?;
            write_json(&mut out, &result.report)?;
            out.flush()?;
            if let Some(error) = result.error {
                return Err(error);
            }
            if result.waiting {
                std::process::exit(3);
            }
            return Ok(());
        }
    };
    write_json(out, &view)
}
