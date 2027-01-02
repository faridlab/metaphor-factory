use std::io::Write;

use anyhow::Result;
use clap::Args;
use metaphor_factory::{run::RunId, store::Store};

use crate::{Config, write_json};

#[derive(Args)]
pub(crate) struct Decision {
    pub(crate) id: RunId,
    /// Exact conflict ID from run audit.
    #[arg(long)]
    conflict: String,
    #[arg(long)]
    operator: String,
    #[arg(long)]
    reason: String,
}

pub(crate) fn decide(args: &Decision, config: &Config, stdout: impl Write) -> Result<()> {
    let store = Store::open_for_write(&config.database_path())?;
    store.decide_instruction(args.id, &args.conflict, &args.operator, &args.reason)?;
    write_json(
        stdout,
        &config.audit(&store, args.id)?.instruction_conflicts,
    )
}

pub(crate) fn questions(id: RunId, config: &Config, stdout: impl Write) -> Result<()> {
    let store = Store::open_for_read(&config.database_path())?;
    if let Some(report) = store
        .instruction_conflicts(id)?
        .filter(metaphor_factory::context::rules::Report::pending)
    {
        return write_json(stdout, &report);
    }
    write_json(stdout, &store.questions(id)?)
}

pub(crate) fn messages(
    id: RunId,
    json: bool,
    config: &Config,
    mut stdout: impl Write,
) -> Result<()> {
    let store = Store::open_for_read(&config.database_path())?;
    let rows = store.messages(id)?;
    if json {
        return write_json(stdout, &rows);
    }
    for row in rows {
        let field = |key: &str| row[key].as_str().unwrap_or("-");
        writeln!(
            stdout,
            "{}  reply_to={}  {}  {} -> {}  {}  {}  {}  settled={}",
            row["id"],
            row["reply_to"],
            field("topic"),
            field("sender"),
            field("receiver"),
            field("kind"),
            row["reason"],
            row["evidence"],
            field("settled")
        )?;
    }
    Ok(())
}
