use crate::{Config, write_json};
use metaphor_factory::{spend, store::Store};

#[derive(clap::Args)]
pub(crate) struct Period {
    /// Local calendar day, YYYY-MM-DD. Defaults to today.
    #[arg(long, conflicts_with = "month")]
    day: Option<String>,
    /// Local calendar month, YYYY-MM.
    #[arg(long)]
    month: Option<String>,
}

pub(crate) fn run(
    period: &Period,
    config: &Config,
    out: impl std::io::Write,
) -> anyhow::Result<()> {
    let path = config.database_path();
    let store = path
        .try_exists()?
        .then(|| Store::open_for_read(&path))
        .transpose()?;
    let report = spend::report(
        store.as_ref(),
        period.day.as_deref(),
        period.month.as_deref(),
        &config.provider_limits,
        &config.providers,
    )?;
    write_json(out, &report)
}
