use crate::{Config, write_json};
use metaphor_factory::{history, limits::wait::Checker, safety, store::Store};
use std::{
    io::{self, BufRead, Read, Write},
    sync::atomic::AtomicBool,
};

impl Config {
    pub(crate) fn checker<'a>(&'a self, cancel: &'a AtomicBool) -> Checker<'a> {
        Checker {
            registry: &self.providers,
            worker: self.unattended_worker.as_ref(),
            settings: self.limit_checks,
            cancel,
        }
    }
}

pub(crate) fn grant(
    config: &Config,
    provider: &str,
    operator: &str,
    stdout: impl Write,
) -> anyhow::Result<()> {
    safety::require_operator()?;
    anyhow::ensure!(
        metaphor_factory::spaces::Account::valid_key(provider),
        "unknown provider account"
    );
    eprintln!(
        "Allow one immediate check of {provider}, even above the daily budget. Type the provider name to confirm."
    );
    let mut answer = String::new();
    io::BufReader::new(io::stdin().lock().take(64)).read_line(&mut answer)?;
    anyhow::ensure!(
        answer.trim_end() == provider,
        history::Refused::Confirmation("provider check was not confirmed")
    );
    Store::open_for_write(&config.database_path())?.grant_check(provider, operator)?;
    write_json(
        stdout,
        &serde_json::json!({"provider":provider,"granted":true}),
    )
}

pub(crate) mod preview;
