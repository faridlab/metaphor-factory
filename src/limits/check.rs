//! A synthetic preflight has no workflow claim, attempt or compatibility cache.
use super::{Checks, RunId, Selection, Store, StoreError, budget::Outcome, selected};
use crate::{
    isolation::{Worker, WorkerConfig},
    model_policy::{COMPATIBILITY_PROMPT, ModelSelection, Provider},
    provider::{self, Adapter, Invocation, ProviderError, Request, Role, Usage},
    registry::{Entry, Registered, Registry},
    safety,
    store::LocalLease,
    supervisor::{self, ExecutionError},
    workflow::Policy,
};
use std::{
    collections::BTreeSet,
    fs::TryLockError,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub struct Checker<'a> {
    pub registry: &'a Registry,
    pub worker: Option<&'a WorkerConfig>,
    pub settings: Checks,
    pub cancel: &'a AtomicBool,
}

impl Checker<'_> {
    /// Check only accounts blocking eligible queued work.
    ///
    /// # Errors
    /// Returns storage, lease and worker cleanup errors.
    pub fn queue(&self, store: &Store) -> anyhow::Result<()> {
        let _scope = safety::for_store(store)?;
        let due = store
            .connection
            .prepare(
                "SELECT provider FROM provider_waits WHERE ended_at IS NULL
             AND next_check<=unixepoch() ORDER BY provider",
            )?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for provider in due {
            self.check(store, &provider, None, None)?;
        }
        if !self.cancel.load(Ordering::Relaxed) {
            store.release_waits()?;
        }
        Ok(())
    }

    /// Defer queued work or check a direct run after trying approved substitutes.
    ///
    /// # Errors
    /// Returns the original pause if the account still cannot be used.
    pub fn blocked(
        &self,
        store: &Store,
        id: RunId,
        policy: &Policy,
        pair: [&Entry; 2],
        error: anyhow::Error,
        queued: bool,
    ) -> anyhow::Result<()> {
        let Some(StoreError::Paused { provider, .. }) = error.downcast_ref::<StoreError>() else {
            return Err(error);
        };
        let selection = pair
            .into_iter()
            .zip([Role::Implement, Role::Review])
            .find(|(entry, _)| {
                entry.adapter.as_str() == provider.split('@').next().unwrap_or_default()
            })
            .and_then(|(_, role)| policy.model(role).map(|model| selected(model, role)));
        if queued {
            store.defer_provider(id, provider, selection.as_deref())?;
        } else if store.queue_request(id)?.is_none()
            && matches!(
                store.run(id)?.status,
                crate::run::RunStatus::Registered
                    | crate::run::RunStatus::Implementing
                    | crate::run::RunStatus::Checking
                    | crate::run::RunStatus::Reviewing
                    | crate::run::RunStatus::Interrupted
            )
            && self.check(store, provider, Some(id), selection)?
        {
            return Ok(());
        }
        Err(error)
    }

    pub(crate) fn inline(
        &self,
        store: &Store,
        id: RunId,
        entry: &Entry,
        model: Option<&ModelSelection>,
        role: Role,
    ) -> anyhow::Result<()> {
        let sign_in = crate::spaces::Account::for_run(store, id)?;
        let provider = sign_in.key(entry.adapter.as_str());
        if store.check_due(provider, Some(id))? {
            self.check(store, provider, Some(id), model.map(|m| selected(m, role)))?;
        }
        Ok(())
    }

    fn check(
        &self,
        store: &Store,
        provider: &str,
        direct: Option<RunId>,
        extra: Option<String>,
    ) -> anyhow::Result<bool> {
        let _scope = safety::for_store(store)?;
        if self.cancel.load(Ordering::Relaxed) || !store.check_due(provider, direct)? {
            return Ok(false);
        }
        anyhow::ensure!(
            crate::spaces::Account::valid_key(provider),
            "invalid adapter"
        );
        let path = store
            .path
            .canonicalize()?
            .with_extension(format!("limit-{provider}.lock"));
        let _lease = match LocalLease::open(&path) {
            Err(StoreError::Lock(TryLockError::WouldBlock)) => return Ok(false),
            other => other?,
        };
        if !store.check_due(provider, direct)? || !store.budget_free(provider, self.settings)? {
            return Ok(false);
        }
        let _watch = supervisor::watch(store, None, self.cancel)?;
        let first: String = store.connection.query_row(
            "SELECT selection FROM provider_waits WHERE provider=?1",
            [provider],
            |r| r.get(0),
        )?;
        let waiting = store.waiting(provider)?;
        let candidates = std::iter::once(first)
            .chain(extra)
            .chain(waiting.into_iter().map(|(_, s, _)| s));
        let worker = if provider == "generic" {
            let Ok(worker) = self
                .worker
                .map(|cfg| cfg.open_with_cancel(self.cancel))
                .transpose()
            else {
                local_failure(store, provider, "worker unavailable")?;
                return Ok(false);
            };
            worker
        } else {
            None
        };
        let result = self.try_candidates(store, provider, direct, worker.as_ref(), candidates);
        let cleanup = worker.as_ref().map_or(Ok(()), Worker::finish);
        let Some((id, mut outcome)) = result? else {
            cleanup?;
            return Ok(false);
        };
        if cleanup.is_err() {
            outcome.code = "worker cleanup failed";
        }
        store.finish_check(provider, id, self.settings, &outcome)?;
        cleanup?;
        Ok(outcome.code == "passed")
    }

    fn try_candidates(
        &self,
        store: &Store,
        provider: &str,
        direct: Option<RunId>,
        worker: Option<&Worker>,
        candidates: impl Iterator<Item = String>,
    ) -> anyhow::Result<Option<(i64, Outcome)>> {
        let limits = direct.map(|id| store.run_limits(id)).transpose()?;
        let mut seen = BTreeSet::new();
        let account = crate::spaces::Account::from_key(store, provider)?;
        let mut problem = "not installed";
        let timeout = Duration::from_secs(u64::from(self.settings.timeout_seconds));
        let fixture = tempfile::tempdir()?;
        for text in candidates {
            let selection: Selection = serde_json::from_str(&text)?;
            if !seen.insert(serde_json::to_string(&selection)?) {
                continue;
            }
            if supervisor::check_cancel(self.cancel).is_err() {
                return Ok(None);
            }
            let Ok(entry) = self.registry.lookup(&selection.provider) else {
                continue;
            };
            if account.key(entry.adapter.as_str()) != provider || !entry.allows(selection.role) {
                continue;
            }
            if entry
                .check_requirements(worker.is_some(), limits.as_ref().unwrap_or(&store.limits))
                .is_err()
            {
                problem = "profile unavailable";
                continue;
            }
            let mut adapter = entry.install_for_run(&account, worker);
            adapter.disable_tools();
            let prepared = prepare(&adapter, &selection, fixture.path(), timeout, self.cancel);
            let (invocation, model) = match prepared {
                Ok(call) => call,
                Err(reason) => {
                    problem = reason;
                    continue;
                }
            };
            if supervisor::check_cancel(self.cancel).is_err() {
                return Ok(None);
            }
            let Some(id) = store.claim_check(provider, self.settings, direct)? else {
                return Ok(None);
            };
            let result = execute(
                &mut adapter,
                invocation,
                model.as_ref(),
                timeout,
                self.cancel,
            );
            return Ok(Some((id, result)));
        }
        local_failure(store, provider, problem)?;
        Ok(None)
    }
}

fn local_failure(store: &Store, provider: &str, reason: &str) -> rusqlite::Result<()> {
    store.connection.execute(
        "UPDATE provider_waits SET last_outcome=?2 WHERE provider=?1 AND ended_at IS NULL",
        (provider, reason),
    )?;
    Ok(())
}

fn prepare(
    adapter: &Registered<'_>,
    selection: &Selection,
    path: &std::path::Path,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(Invocation, Option<ModelSelection>), &'static str> {
    let caps = provider::probe_for_run(adapter, timeout, cancel).map_err(|error| match error {
        ExecutionError::TimedOut => "probe timed out",
        ExecutionError::Protocol(ProviderError::AuthenticationUnavailable) => "sign-in required",
        _ => "not installed",
    })?;
    caps.require(selection.role).map_err(|error| match error {
        ProviderError::AuthenticationUnavailable => "sign-in required",
        _ => "profile unavailable",
    })?;
    if caps.version != selection.accepted_tool_version {
        return Err("version changed");
    }
    // An implicit built-in selection must stay implicit. Never choose another model.
    let model = selection.model.as_ref().map(|name| ModelSelection {
        provider: selection.provider.clone(),
        model: name.clone(),
        effort: selection.effort.clone(),
        accepted_tool_version: selection.accepted_tool_version.clone(),
    });
    let request = Request {
        role: selection.role,
        checkout: path,
        prompt: COMPATIBILITY_PROMPT,
    };
    let invocation = adapter
        .prepare_probed(&request, model.as_ref(), true)
        .map_err(|_| "profile unavailable")?;
    if adapter.provider() == Some(Provider::Claude)
        && !invocation
            .command
            .get_args()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|args| args[0] == "--tools" && args[1].is_empty())
    {
        return Err("tools enabled");
    }
    Ok((invocation, model))
}

fn execute(
    adapter: &mut Registered<'_>,
    invocation: Invocation,
    model: Option<&ModelSelection>,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Outcome {
    let mut usage = Usage::default();
    let mut limit = None;
    let result = supervisor::execute_observed(
        adapter,
        invocation,
        timeout,
        cancel,
        model.map(supervisor::Diagnostic::AccountCheck),
        &mut false,
        |event| {
            if let Some(report) = event.usage {
                usage.clone_from(report);
            }
            if let Some(reset) = event.reset {
                limit = Some((event.at_least, reset));
            }
            if matches!(event.name, "reading" | "editing" | "running_command") {
                return Err(ProviderError::ReviewOperation.into());
            }
            Ok(())
        },
    );
    let code = match result {
        Ok(_) => "passed",
        Err(ExecutionError::Cancelled) => "cancelled",
        Err(ExecutionError::TimedOut) => "timed out",
        Err(_) if limit.is_some() => "limited",
        Err(ExecutionError::Protocol(ProviderError::ReviewOperation)) => "tool use refused",
        Err(ExecutionError::Protocol(
            ProviderError::Compatibility {
                reason: "sign-in required",
                ..
            }
            | ProviderError::AuthenticationUnavailable,
        )) => "sign-in required",
        Err(_) => match adapter.outage() {
            Some(crate::outage::Outage::SignedOut) => "sign-in required",
            Some(crate::outage::Outage::Unavailable) => "unavailable",
            _ => "failed",
        },
    };
    Outcome { code, usage, limit }
}
