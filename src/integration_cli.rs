use std::{io::Write, path::PathBuf};

use anyhow::{Context, Result, ensure};
use metaphor_factory::{
    change_set::Delivery, integration::IntegrationReceipt, run::RunId, store::Store,
    workflow::Policy,
};

use crate::{Config, publish_integration, read_input, write_json};

#[derive(clap::Args)]
pub(crate) struct Args {
    pub(crate) id: RunId,
    #[arg(long)]
    policy: PathBuf,
    /// Skip an earlier approval for a policy with `target_moved`.
    #[arg(long, requires = "operator")]
    out_of_order: bool,
    #[arg(long, requires = "out_of_order")]
    operator: Option<String>,
}

pub(crate) fn integrate(args: &Args, config: &Config, stdout: impl Write) -> Result<()> {
    write_json(stdout, &execute(args, config, None)?)
}

pub(crate) fn deliver(
    step: &Delivery<'_>,
    policy: &std::path::Path,
    config: &Config,
) -> Result<IntegrationReceipt> {
    execute(
        &Args {
            id: step.id(),
            policy: policy.to_owned(),
            operator: None,
            out_of_order: false,
        },
        config,
        Some(step),
    )
}

fn execute(
    args: &Args,
    config: &Config,
    change_set: Option<&Delivery<'_>>,
) -> Result<IntegrationReceipt> {
    let id = args.id;
    let bytes = read_input(&args.policy)?;
    let mut document = Policy::decode_with_workflows(&bytes, &config.workflows)?;
    let (policy, _) = document
        .integration()
        .context("policy does not authorize integration")?;
    let recheck = policy.target_moved.is_some();
    ensure!(
        recheck || !args.out_of_order,
        "--out-of-order requires integration.target_moved"
    );
    let store = Store::open_for_write(&config.database_path())?;
    let _lease = store.lock_workflow(id)?;
    if recheck {
        document = store.recheck_policy(
            id,
            config.unattended_worker.as_ref(),
            |source, base, route| {
                let mut policy = Policy::decode_for_execution(
                    &bytes,
                    &config.workflows,
                    &config.providers,
                    source,
                    base,
                    route,
                    config.approval.as_ref(),
                )?;
                policy.bind_path(source, &args.policy)?;
                policy.force_full();
                policy.set_resource_limits(&config.resource_limits)?;
                policy.resolve_with_agents(&config.providers, &config.agents)?;
                policy.verify_extensions(source)?;
                Ok(policy)
            },
        )?;
    } else {
        document.restore_workspace(&store, id)?;
    }
    let (policy, _) = document
        .integration()
        .context("policy does not authorize integration")?;
    let result = publish_integration(
        &store,
        id,
        config,
        &document,
        policy,
        args.operator.as_deref(),
        change_set,
    );
    let _ = store.record_integration_result(id, result.is_ok());
    if recheck
        && change_set.is_none()
        && let Err(error) = result
    {
        let message = format!("{error:#}");
        if ![
            "repeat run integrate",
            "changeset integrate",
            "start a new run",
            "integrate it first",
        ]
        .iter()
        .any(|hint| message.contains(*hint))
        {
            let message = format!(
                "{message}. Resolve this and repeat run integrate {} --policy FILE",
                id.get()
            );
            return Err(
                metaphor_factory::integration::IntegrationError::Retry { message, error }.into(),
            );
        }
        return Err(error);
    }
    result
}
