use crate::{
    Config, ExecutionSpec, Target,
    execution::Prepared,
    queue_cli::{Request, SharedRequest, identify_issue},
    write_json,
};
use anyhow::{Context, Result, ensure};
use metaphor_factory::{
    hotfix::{Controls, Settings},
    store::Store,
    workflow::Policy,
};
use std::{io::Write, path::Path};

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    Start {
        incident: i64,
    },
    Status,
    Show {
        incident: i64,
    },
    Review {
        incident: i64,
    },
    Check {
        incident: i64,
    },
    ConfirmMain {
        incident: i64,
        #[arg(long)]
        commit: String,
        #[arg(long)]
        operator: String,
        #[arg(long)]
        reason: String,
    },
    Cancel {
        incident: i64,
        #[arg(long)]
        operator: String,
        #[arg(long)]
        reason: String,
    },
}

fn target(cfg: &Settings) -> Target {
    Target {
        workspace: cfg.workspace.clone(),
        project: cfg.project.clone(),
        environment: cfg.environment.clone(),
    }
}

fn controls<'a>(config: &'a Config, path: &'a Path) -> Result<Controls<'a>> {
    Ok(Controls {
        deployments: &config.deployments,
        releases: &config.releases,
        watch: config.watch.as_ref(),
        approval: config.approval.as_ref(),
        parent: path.parent().context("missing configuration directory")?,
    })
}

pub(crate) fn validate(config: &Config, path: &Path) -> Result<()> {
    let path = std::path::absolute(path)?;
    let services = controls(config, &path)?;
    for name in config.deployments.keys() {
        if let Some(cfg) = services.watch.and_then(|watch| watch.hotfix(name)) {
            let selected = target(cfg);
            let source = selected.resolve(config)?.project_root;
            services.validate(name, &source)?;
            let mut policy = Policy::decode_for_execution(
                &crate::read_input(&cfg.policy)?,
                &config.workflows,
                &config.providers,
                &source,
                "HEAD",
                None,
                config.approval.as_ref(),
            )?;
            policy.bind_path(&source, &cfg.policy)?;
            policy.resolve_with_agents(&config.providers, &config.agents)?;
        }
    }
    Ok(())
}

pub(crate) fn run(action: &Action, config: &Config, path: &Path, stdout: impl Write) -> Result<()> {
    let path = std::path::absolute(path)?;
    let services = controls(config, &path)?;
    if matches!(action, Action::Start { .. } | Action::Status) {
        ensure!(
            config
                .deployments
                .keys()
                .any(|name| services.watch.and_then(|s| s.hotfix(name)).is_some()),
            "configure hotfix for a watch target first"
        );
    }
    let store = Store::open_for_write(&config.database_path())?;
    let _scope = config.monitor();
    let value = match action {
        Action::Start { incident } => {
            services.start(&store, *incident, |cfg, source, base, file, task| {
                let spec = ExecutionSpec {
                    target: target(cfg),
                    base: base.into(),
                    scope: crate::default_scope(),
                    policy: cfg.policy.canonicalize()?,
                    task: file.canonicalize()?,
                    with_metaphor_brief: false,
                    full: false,
                };
                ensure!(
                    spec.target.resolve(config)?.project_root.canonicalize()? == source,
                    "hotfix.project must use the release checkout"
                );
                let mut prepared = Prepared::read(&spec, config)?;
                prepared.bind_rules(&store, None, false)?;
                prepared.guard(&store, task.tracker())?;
                let fingerprint = prepared.fingerprint()?;
                let (path, issue) = identify_issue(task)?;
                let request = Request::new(spec, fingerprint, path, SharedRequest::create(config)?);
                Ok((serde_json::to_string(&request)?, issue))
            })?
        }
        Action::Status => services.status(&store)?,
        Action::Show { incident } => services.show(&store, *incident, false)?,
        Action::Review { incident } => services.show(&store, *incident, true)?,
        Action::Check { incident } => services.check(&store, *incident, None)?,
        Action::ConfirmMain {
            incident,
            commit,
            operator,
            reason,
        } => services.check(&store, *incident, Some((commit, operator, reason)))?,
        Action::Cancel {
            incident,
            operator,
            reason,
        } => services.cancel(&store, *incident, operator, reason)?,
    };
    write_json(crate::console::Terminal(stdout), &value)
}
