//! Only the pinned offline worker can supply a verified generic profile.
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{Generic, Isolation};
use crate::extensions::{operator_file, outside_git};
use crate::isolation::{IsolationError, MountAccess, Worker, WorkerConfig};
use crate::limits::{Limits, needs_usage};
use crate::provider::{Adapter, ProviderError, ProviderExecution};
use crate::registry::{Entry, Registry};
use crate::supervisor;
use crate::workflow::digest;
use anyhow::{Context, ensure};

fn binding(entry: &Entry, config: &WorkerConfig) -> anyhow::Result<String> {
    let mut provider = serde_json::to_value(entry)?;
    provider
        .as_object_mut()
        .context("invalid CLI")?
        .remove("receipt");
    Ok(digest(&serde_json::to_vec(&(
        "offline-v1",
        provider,
        config,
    ))?))
}

impl Registry {
    /// Bind CLI definitions to the operator's configuration and receipt store.
    ///
    /// # Errors
    /// Rejects repository-controlled files and missing or stale isolation checks.
    pub fn bind_cli(
        &mut self,
        config: &Path,
        state: &Path,
        worker: Option<&WorkerConfig>,
    ) -> anyhow::Result<()> {
        for entry in &mut self.entries {
            let Some(definition) = &entry.cli else {
                continue;
            };
            ensure!(
                operator_file(config),
                "CLI definitions require an operator file outside Git"
            );
            if definition.isolation == Isolation::Unknown {
                let path = Path::new(entry.executable.as_deref().context("missing CLI")?);
                ensure!(
                    operator_file(path),
                    "CLI must be a regular executable outside Git"
                );
            }
            let verified = if let Some(name) = &entry.receipt {
                let worker = worker.context("missing isolated worker")?;
                let proof = binding(entry, worker)?;
                let path = state.join(format!("cli-{proof}.receipt"));
                ensure!(
                    name == &proof
                        && operator_file(&path)
                        && crate::agent::read(&path)? == proof.as_bytes(),
                    "missing or stale CLI isolation receipt"
                );
                Some(worker.image_digest().to_owned())
            } else {
                None
            };
            if let Some(cli) = &mut entry.cli {
                cli.state = Some(state.to_owned());
                cli.verified = verified;
            }
        }
        Ok(())
    }

    /// Probe the network namespace and approved version in the pinned image.
    ///
    /// # Errors
    /// No receipt is issued after any check or cleanup failure.
    pub fn test_isolation(
        &self,
        id: &str,
        config: &WorkerConfig,
        cancel: &AtomicBool,
    ) -> anyhow::Result<String> {
        let entry = self.lookup(id)?;
        let cli = entry.cli.as_deref().context("expected a generic CLI")?;
        ensure!(
            cli.isolation == Isolation::Container,
            "select container isolation first"
        );
        let state = cli.state.as_deref().context("unbound CLI configuration")?;
        let worker = config.open_with_cancel(cancel)?;
        let result = check(entry, cli, &worker, cancel);
        worker.finish()?;
        result?;
        let proof = binding(entry, config)?;
        fs::create_dir_all(state)?;
        ensure!(outside_git(state), "receipts require state outside Git");
        let mut file = tempfile::NamedTempFile::new_in(state)?;
        file.write_all(proof.as_bytes())?;
        file.persist(state.join(format!("cli-{proof}.receipt")))?;
        Ok(proof)
    }
}

fn check(
    entry: &Entry,
    cli: &super::Definition,
    worker: &Worker,
    cancel: &AtomicBool,
) -> anyhow::Result<()> {
    let mut inspect = Command::new("/bin/cat");
    inspect.arg("/proc/net/dev");
    let cmd = worker.command(&inspect, None, MountAccess::ReadOnly)?;
    let timeout = Duration::from_secs(10);
    let result = supervisor::capture(cmd, timeout, cancel)?;
    let interfaces: Vec<_> = std::str::from_utf8(&result.stdout)?
        .lines()
        .skip(2)
        .map(|s| s.split_once(':').map(|(name, _)| name.trim()))
        .collect();
    ensure!(
        result.status.success() && interfaces == [Some("lo")],
        "worker network is not loopback only"
    );
    let mut adapter = Generic::new(entry, cli);
    adapter.execution = ProviderExecution::Isolated(worker.clone());
    adapter.probe_with_limits(timeout, cancel)?;
    Ok(())
}

impl Entry {
    #[must_use]
    pub fn unknown_isolation(&self) -> bool {
        self.cli.as_ref().is_some_and(|cli| cli.verified.is_none())
    }

    /// Refuse an unverified provider or an unmeasurable budget before probing.
    ///
    /// # Errors
    /// Generic CLIs cannot satisfy usage budgets or self-certify isolation.
    pub fn check_requirements(&self, isolated: bool, limits: &Limits) -> anyhow::Result<()> {
        ensure!(
            !isolated || !self.unknown_isolation(),
            "provider isolation is unknown"
        );
        ensure!(
            self.cli.is_none() || !needs_usage(limits),
            "generic CLI usage is unknown"
        );
        Ok(())
    }
}

impl Generic<'_> {
    pub(in crate::registry) fn bind_worker(&mut self, worker: Option<&Worker>) {
        if let Some(worker) = worker
            && self.config.verified.as_deref() == Some(worker.image_digest())
        {
            self.execution = ProviderExecution::Isolated(worker.clone());
        }
    }

    pub(super) fn check_execution(&self, path: &Path) -> Result<(), ProviderError> {
        match (&self.execution, &self.config.isolation) {
            (ProviderExecution::Isolated(_), Isolation::Container) => Ok(()),
            (ProviderExecution::Host, Isolation::Unknown) if operator_file(path) => Ok(()),
            _ => Err(IsolationError::HostCheck("unverified CLI boundary".into()).into()),
        }
    }
}
