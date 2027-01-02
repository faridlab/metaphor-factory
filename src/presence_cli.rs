use std::io::Write;

use anyhow::Context;
use clap::Subcommand;
use metaphor_factory::presence;

use super::{Config, write_json};

#[derive(Subcommand)]
pub(super) enum Action {
    /// Show the requirement, hardware, enrolled keys and approval counts.
    Status,
    /// Create a Touch ID key and show its public enrolment entry.
    Enrol,
}

pub(super) fn run(action: &Action, config: &Config, out: impl Write) -> anyhow::Result<()> {
    let settings = config.approval.as_ref();
    let result = match action {
        Action::Status => presence::status(settings, &config.database_path())?,
        Action::Enrol => metaphor_factory::history::enrol(
            &config.database_path(),
            settings.context("configure approval before enrolling a key")?,
        )?,
    };
    write_json(out, &result)
}
