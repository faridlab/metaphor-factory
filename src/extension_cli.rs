use std::io::Write;

use crate::{Config, write_json};

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Show approved programs and the state of their installed digests.
    List,
    /// Check the protocol with synthetic input.
    Check { name: String },
}

pub(crate) fn run(action: &Action, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    match action {
        Action::List => write_json(stdout, &config.providers.extension_list()),
        Action::Check { name } => {
            config.providers.check_extension(name)?;
            write_json(
                stdout,
                &serde_json::json!({"name":name,"interface":1,"checked":true}),
            )
        }
    }
}
