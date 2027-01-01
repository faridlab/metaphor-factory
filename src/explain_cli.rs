use std::{io::Write, path::PathBuf};

use metaphor_factory::{run::RunId, store::Store};

use crate::{Config, write_json};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Inspect a review and its questions before approval.
    #[arg(long,conflicts_with_all=["path","line","root"])]
    run: Option<RunId>,
    /// Path in the operator's checkout.
    #[arg(long, required_unless_present = "run", requires = "line")]
    path: Option<String>,
    #[arg(long, requires = "path")]
    line: Option<u32>,
    /// Checkout directory. Defaults to the current directory.
    #[arg(long, requires = "path")]
    root: Option<PathBuf>,
}

pub(crate) fn run(args: &Args, config: &Config, out: impl Write) -> anyhow::Result<()> {
    let store = Store::open_for_read(&config.database_path())?;
    let view = match (args.run, &args.path, args.line) {
        (Some(id), None, None) => store.explain_run(id)?,
        (None, Some(path), Some(line)) => store.explain_line(
            args.root
                .as_deref()
                .unwrap_or_else(|| std::path::Path::new(".")),
            path,
            line,
        )?,
        _ => anyhow::bail!("supply --run or --path and --line"),
    };
    write_json(out, &view)
}
