use crate::{Config, write_json};
use metaphor_factory::recovery::{Action, Controls};

pub(crate) fn run(
    action: &Action,
    config: &Config,
    out: impl std::io::Write,
) -> anyhow::Result<()> {
    let controls = Controls {
        deployments: &config.deployments,
        watch: config.watch.as_ref(),
        approval: config.approval.as_ref(),
    };
    write_json(out, &action.execute(&config.database_path(), &controls)?)
}
