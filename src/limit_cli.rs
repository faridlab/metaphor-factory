use crate::{Config, write_json};
use metaphor_factory::{history, limits::wait::Checker, safety, store::Store};
use std::{
    io::{self, BufRead, Read, Write},
    sync::atomic::AtomicBool,
};

impl Config {
    pub(crate) fn configure_limits(&self, store: Store) -> Store {
        store
            .with_limits(self.provider_limits.clone())
            .with_workspace_limits(self.workspace_limits.clone())
            .with_workspace_rules(&self.workspace_rules)
            .with_provider_budgets(&self.providers)
    }

    pub(crate) fn limited_store(&self, store: Store) -> anyhow::Result<Store> {
        let store = self.configure_limits(store);
        store.check_workspace_limits()?;
        Ok(store)
    }

    pub(crate) fn read_limit_store(&self) -> anyhow::Result<Store> {
        let path = self.database_path();
        if !self.workspace_limits.is_empty() && !path.try_exists()? {
            let names = self
                .workspace_limits
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::bail!(
                "workspace_limits names the unknown workspace {names}. Correct the name or add the workspace."
            );
        }
        if !self.workspace_rules.is_empty() && !path.try_exists()? {
            anyhow::bail!(
                "workspace_rules names the unknown workspace {}. Correct the name or add the workspace.",
                self.workspace_rules
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        self.limited_store(Store::open_for_read(&path)?)
    }

    pub(crate) fn selected_limits(
        &self,
        root: &std::path::Path,
    ) -> anyhow::Result<metaphor_factory::limits::Limits> {
        if self.workspace_limits.is_empty() && self.workspace_rules.is_empty() {
            return Ok(self.provider_limits.clone());
        }
        let store = self.read_limit_store()?;
        Ok(store.project_limits(root)?)
    }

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
