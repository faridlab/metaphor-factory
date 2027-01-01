use std::io::Write;

use anyhow::{Context, Result};

use crate::{Config, write_json};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Approved name in the operator configuration.
    source: String,
    /// Create missing backlog bugs and reopen finished bugs on recurrence.
    #[arg(long)]
    create: bool,
}

impl Args {
    pub(crate) fn run(&self, config: &Config, out: impl Write) -> Result<()> {
        let source = config
            .fault_sources
            .get(&self.source)
            .context("unknown fault source")?;
        write_json(
            out,
            &source.run(&config.database_path(), &self.source, self.create)?,
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::{Cli, Command, Config};
    use clap::Parser;

    #[test]
    fn defaults_have_no_sources_and_cannot_publish() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("factory.json");
        std::fs::write(&path, r#"{"version":1,"state_dir":"state"}"#)?;
        let config = Config::load(&path)?;
        assert_eq!(config.fault_sources.len(), 0);
        let Command::Faults(args) = Cli::try_parse_from(["factory", "faults", "sample"])?.command
        else {
            anyhow::bail!("expected fault preview");
        };
        assert!(!args.create);
        assert!(args.run(&config, std::io::sink()).is_err());
        assert!(!config.database_path().exists());
        Ok(())
    }
}
