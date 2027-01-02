//! Forward-only changes to the approved provider pair within one run.

use super::{
    Adapter, ExecutionError, Inputs, ModelSelection, Policy, ProviderError, ProviderPolicy, Role,
    RunId, Store, StoreError, Worker, WorkflowError, resume, safety,
};
use crate::model_policy::Provider;
use crate::outage::Outage;
use crate::registry::{Entry, Registry};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const NOT_INSTALLED: &str = "not_installed";
const SIGNED_OUT: &str = "signed_out";
const UNAVAILABLE: &str = "unavailable";
const RATE_LIMITED: &str = "rate_limited";
const REVIEW_INDEPENDENCE: &str = "review_independence";

#[derive(serde::Serialize)]
pub struct Switch {
    pub role: String,
    pub from_provider: String,
    pub to_provider: String,
    pub reason: String,
    pub wait_seconds: Option<i64>,
    pub revision: Option<String>,
    pub attempt_id: Option<i64>,
    pub started_attempt: Option<i64>,
    pub recorded_at: String,
}

impl Switch {
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "{}: {} -> {} ({})",
            self.role, self.from_provider, self.to_provider, self.reason
        )
    }
}

pub(crate) fn audit(db: &Connection, version: u32, run: RunId) -> rusqlite::Result<Vec<Switch>> {
    if version < crate::store::SWITCH_VERSION {
        return Ok(Vec::new());
    }
    switches(db, run)
}

pub(crate) fn switches(db: &Connection, run: RunId) -> rusqlite::Result<Vec<Switch>> {
    db.prepare(
        "SELECT role,from_provider,to_provider,reason,wait_seconds,revision,attempt_id,
        started_attempt,recorded_at FROM provider_switches WHERE run_id=?1 ORDER BY id",
    )?
    .query_map([run.get()], |row| {
        Ok(Switch {
            role: row.get(0)?,
            from_provider: row.get(1)?,
            to_provider: row.get(2)?,
            reason: row.get(3)?,
            wait_seconds: row.get(4)?,
            revision: row.get(5)?,
            attempt_id: row.get(6)?,
            started_attempt: row.get(7)?,
            recorded_at: row.get(8)?,
        })
    })?
    .collect()
}

pub(crate) fn mark_started(
    db: &Connection,
    run: RunId,
    role: &str,
    provider: &str,
    attempt: i64,
) -> rusqlite::Result<bool> {
    let changed: Option<(String, String)> = db
        .query_row(
            "UPDATE provider_switches SET started_attempt=?4 WHERE run_id=?1 AND role=?2
         AND to_provider=?3 AND started_attempt IS NULL
         RETURNING from_provider, reason",
            params![run.get(), role, provider, attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((from, reason)) = changed {
        // Consume the scope reset with the first admitted call. A limit can
        // still refuse the substitute before it spends this switch.
        if role == "implement" {
            db.execute(
                "UPDATE run_checkpoints SET progress=json_remove(progress,'$[0].named_paths')
                 WHERE run_id=?1 AND json_type(progress,'$[0].named_paths') IS NOT NULL",
                [run.get()],
            )?;
        }
        // Event details have a 256-byte limit. Keep the complete IDs in the audit.
        let mut text = format!("{role}: {from} -> {provider} ({reason})");
        if text.len() > 256 {
            text = format!("{role}: {from:.100}... -> {provider:.100}... ({reason})");
        }
        crate::store::append_event(db, attempt, "substitute_started", Some(&text))?;
        return Ok(true);
    }
    Ok(false)
}

struct Candidate {
    model: ModelSelection,
    adapter: Provider,
}

impl Candidate {
    fn id(&self) -> &str {
        &self.model.provider
    }
    fn pair(&self) -> (&ModelSelection, Provider) {
        (&self.model, self.adapter)
    }
}

pub(super) struct Choices {
    implement: Vec<Candidate>,
    review: Vec<Candidate>,
    live: AtomicBool,
}

impl Choices {
    pub(super) fn primary_review_provider(&self) -> &str {
        self.review[0].id()
    }

    fn list(&self, role: Role) -> &[Candidate] {
        match role {
            Role::Implement => &self.implement,
            Role::Review => &self.review,
        }
    }

    fn remaining(&self, role: Role, id: &str) -> Result<&[Candidate], WorkflowError> {
        let list = self.list(role);
        let start = list.iter().position(|c| c.id() == id).ok_or_else(|| {
            WorkflowError::Resume(format!(
                "recorded {} provider {id} is absent from the policy list",
                role.as_str()
            ))
        })?;
        Ok(&list[start..])
    }
}

impl Policy {
    #[must_use]
    pub fn has_fallback(&self) -> bool {
        self.document
            .providers
            .as_ref()
            .is_some_and(|p| p.fallback.is_some())
    }

    #[must_use]
    pub fn substitute_model(&self, role: Role, id: &str) -> Option<&str> {
        self.choices
            .as_ref()?
            .list(role)
            .iter()
            .find(|choice| choice.id() == id)
            .map(|choice| choice.model.model.as_str())
    }

    #[must_use]
    pub fn substitute_plan(&self) -> Option<serde_json::Value> {
        use serde_json::json;

        let lists = self.document.providers.as_ref()?.fallback.as_ref()?;
        let mut plan = json!({
            "order": "Factory moves only forward through each list.",
            "reasons": [NOT_INSTALLED, SIGNED_OUT, UNAVAILABLE, RATE_LIMITED, REVIEW_INDEPENDENCE],
            "rate_limit_wait_seconds": lists.rate_limit_wait_seconds,
        });
        for (role, choices) in [("implement", &lists.implement), ("review", &lists.review)] {
            if choices.is_empty() {
                continue;
            }
            plan[role] = serde_json::Value::Array(
                choices
                    .iter()
                    .map(|choice| {
                        let mut item = json!({
                            "provider": choice.provider,
                            "accepted_tool_version": choice.accepted_tool_version,
                        });
                        if !choice.model.is_empty() {
                            item["model"] = json!(choice.model);
                        }
                        if let Some(effort) = &choice.effort {
                            item["effort"] = json!(effort);
                        }
                        item
                    })
                    .collect(),
            );
        }
        Some(plan)
    }

    pub(super) fn resolve_fallback(
        &mut self,
        registry: &Registry,
        pair: [&Entry; 2],
    ) -> Result<(), WorkflowError> {
        let Some(providers) = &self.document.providers else {
            return Ok(());
        };
        let Some(lists) = &providers.fallback else {
            return Ok(());
        };
        let resolve = |role, first: &Entry, list: &[ModelSelection]| {
            let mut choices = vec![Candidate {
                model: providers.current.selection(role).clone(),
                adapter: first.adapter,
            }];
            for selection in list {
                let mut model = selection.clone();
                let entry = registry.lookup(&model.provider)?;
                entry.resolve_model(&mut model)?;
                if !entry.allows(role) {
                    return Err(WorkflowError::ProviderRole(entry.id.clone(), role));
                }
                if self.needs_verified_cli() && entry.unknown_isolation() {
                    return Err(WorkflowError::ProviderIsolation);
                }
                choices.push(Candidate {
                    model,
                    adapter: entry.adapter,
                });
            }
            Ok(choices)
        };
        self.choices = Some(Choices {
            implement: resolve(Role::Implement, pair[0], &lists.implement)?,
            review: resolve(Role::Review, pair[1], &lists.review)?,
            live: AtomicBool::new(false),
        });
        Ok(())
    }

    /// Return the additional registry entries in policy order.
    ///
    /// # Errors
    /// Rejects entries missing from the operator registry.
    pub fn fallback_entries<'a>(
        &self,
        registry: &'a Registry,
    ) -> Result<Vec<&'a Entry>, WorkflowError> {
        let Some(choices) = &self.choices else {
            return Ok(Vec::new());
        };
        choices.implement[1..]
            .iter()
            .chain(&choices.review[1..])
            .map(|c| registry.lookup(c.id()))
            .collect()
    }

    /// Restore the recorded pair without changing the approved policy digest.
    ///
    /// # Errors
    /// Rejects missing or reordered choices.
    pub fn select_providers<'a>(
        &mut self,
        store: &Store,
        id: RunId,
        registry: &'a Registry,
    ) -> Result<Option<[&'a Entry; 2]>, WorkflowError> {
        let version = crate::store::schema_version(&store.connection).map_err(StoreError::from)?;
        let history = audit(&store.connection, version, id).map_err(StoreError::from)?;
        let Some(choices) = &self.choices else {
            if !history.is_empty() {
                return Err(WorkflowError::Resume(
                    "recorded provider switch requires providers.fallback".into(),
                ));
            }
            return Ok(None);
        };
        let current = |role: Role| {
            let mut list = choices.list(role);
            for change in history.iter().filter(|s| s.role == role.as_str()) {
                let next = choices.remaining(role, &change.to_provider)?;
                if list[0].id() != change.from_provider || next.len() >= list.len() {
                    return Err(WorkflowError::Resume(
                        "recorded provider order differs from policy".into(),
                    ));
                }
                list = next;
            }
            Ok(&list[0])
        };
        let writer = current(Role::Implement)?;
        let reader = current(Role::Review)?;
        let policy = self
            .document
            .providers
            .as_mut()
            .ok_or(WorkflowError::ProviderPolicy)?;
        policy.current.implement.clone_from(&writer.model);
        policy.current.review.clone_from(&reader.model);
        policy.check_independence(writer.adapter, reader.adapter)?;
        Ok(Some([
            registry.lookup(writer.id())?,
            registry.lookup(reader.id())?,
        ]))
    }

    pub(super) fn continuing(&self) -> bool {
        self.choices
            .as_ref()
            .is_some_and(|c| c.live.swap(false, Ordering::Relaxed))
    }
}

pub(crate) const NO_REVIEWER: &str = "no independent reviewer for ";

struct Failure {
    role: Role,
    reason: &'static str,
    wait: Option<i64>,
}

fn eligible(
    error: &WorkflowError,
    adapters: [&dyn Adapter; 2],
    now: i64,
    threshold: u32,
) -> Option<Failure> {
    let roles = [(Role::Implement, adapters[0]), (Role::Review, adapters[1])];
    let (role, outage, deadline) = match error {
        WorkflowError::Store(StoreError::Paused {
            provider, until, ..
        }) => {
            let (role, adapter) = roles
                .into_iter()
                .find(|(_, a)| a.outage().is_some() && a.account() == provider)
                .or_else(|| roles.into_iter().find(|(_, a)| a.account() == provider))?;
            (
                role,
                adapter
                    .outage()
                    .unwrap_or(Outage::RateLimited { resets_at: None }),
                Some(*until),
            )
        }
        WorkflowError::ProviderCompatibility(e)
        | WorkflowError::Store(StoreError::Execution(e))
        | WorkflowError::Exhausted(StoreError::Execution(e)) => {
            let ExecutionError::Protocol(protocol) = e else {
                return None;
            };
            let observed = || {
                roles
                    .into_iter()
                    .find_map(|(role, adapter)| adapter.outage().map(|reason| (role, reason)))
            };
            let (role, outage) = match protocol {
                ProviderError::Failed
                | ProviderError::ConnectionLost
                | ProviderError::AuthenticationUnavailable => observed()?,
                ProviderError::Unavailable { source, .. }
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    observed()?
                }
                ProviderError::Compatibility {
                    provider, reason, ..
                } => {
                    let (role, adapter) = roles
                        .into_iter()
                        .find(|(_, a)| a.provider_id() == provider)?;
                    let why = adapter.outage().or(match *reason {
                        "sign-in required" => Some(Outage::SignedOut),
                        "connection lost" => Some(Outage::Unavailable),
                        _ => None,
                    })?;
                    (role, why)
                }
                _ => return None,
            };
            (role, outage, None)
        }
        _ => return None,
    };
    let mut wait = None;
    let reason = match outage {
        Outage::Other => return None,
        Outage::NotInstalled => NOT_INSTALLED,
        Outage::SignedOut => SIGNED_OUT,
        Outage::Unavailable => UNAVAILABLE,
        Outage::RateLimited { resets_at } => {
            wait = resets_at
                .max(deadline)
                .map(|t| t.saturating_sub(now).max(0));
            if threshold > 0 && wait.is_none_or(|seconds| seconds <= i64::from(threshold)) {
                return None;
            }
            RATE_LIMITED
        }
    };
    Some(Failure { role, reason, wait })
}

struct Change<'a> {
    role: Role,
    from: &'a str,
    to: &'a str,
    reason: &'static str,
    wait: Option<i64>,
}

fn authors<'a>(
    store: &Store,
    run: RunId,
    choices: &'a Choices,
) -> Result<Vec<&'a Candidate>, WorkflowError> {
    let mut stmt = store
        .connection
        .prepare(
            "SELECT DISTINCT m.provider FROM attempts a
        JOIN attempt_models m ON m.attempt_id=a.id WHERE a.run_id=?1 AND a.role='implement'
        AND a.status='completed'",
        )
        .map_err(StoreError::from)?;
    let ids = stmt
        .query_map([run.get()], |r| r.get::<_, String>(0))
        .map_err(StoreError::from)?;
    ids.map(|id| Ok(&choices.remaining(Role::Implement, &id.map_err(StoreError::from)?)?[0]))
        .collect()
}

impl Choices {
    fn choose<'a>(
        &'a self,
        providers: &ProviderPolicy,
        failure: &Failure,
        previous: &[&Candidate],
    ) -> Result<Vec<Change<'a>>, WorkflowError> {
        let writers = self.remaining(Role::Implement, &providers.current.implement.provider)?;
        let readers = self.remaining(Role::Review, &providers.current.review.provider)?;
        let (options, reviews) = match failure.role {
            Role::Implement => (&writers[1..], readers),
            Role::Review => (&writers[..1], &readers[1..]),
        };
        if options.is_empty() || reviews.is_empty() {
            return Ok(Vec::new());
        }
        for writer in options {
            let Some(reader) = reviews.iter().find(|r| {
                providers.independent(writer.pair(), r.pair())
                    && previous
                        .iter()
                        .all(|w| providers.independent(w.pair(), r.pair()))
            }) else {
                continue;
            };
            let mut changes = Vec::new();
            for (role, from, to) in [
                (Role::Implement, &writers[0], writer),
                (Role::Review, &readers[0], reader),
            ] {
                if from.id() != to.id() {
                    let direct = role == failure.role;
                    changes.push(Change {
                        role,
                        from: from.id(),
                        to: to.id(),
                        reason: if direct {
                            failure.reason
                        } else {
                            REVIEW_INDEPENDENCE
                        },
                        wait: if direct { failure.wait } else { None },
                    });
                }
            }
            return Ok(changes);
        }
        Err(WorkflowError::ReviewHeld(format!(
            "{NO_REVIEWER}{} with {}. Approve another reviewer and register a new run",
            options[0].id(),
            reviews[0].id()
        )))
    }
}

impl Store {
    pub(super) fn pending_switches(&self, run: RunId) -> Result<(bool, bool), StoreError> {
        if crate::store::schema_version(&self.connection)? < crate::store::SWITCH_VERSION {
            return Ok((false, false));
        }
        Ok(self.connection.query_row(
            "SELECT COALESCE((SELECT started_attempt IS NULL FROM provider_switches
             WHERE run_id=?1 ORDER BY id DESC LIMIT 1),0),
             COALESCE((SELECT started_attempt IS NULL FROM provider_switches
             WHERE run_id=?1 AND role='implement' ORDER BY id DESC LIMIT 1),0)",
            [run.get()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    fn record_switches(
        &self,
        input: &Inputs<'_>,
        changes: &[Change<'_>],
        claimed: bool,
        cancel: &AtomicBool,
    ) -> Result<bool, WorkflowError> {
        let tx = self
            .connection
            .unchecked_transaction()
            .map_err(StoreError::from)?;
        let id = input.run.get();
        let mut revision = input.expected_base.clone();
        if claimed {
            let saved: Option<String> = tx
                .query_row(
                    "SELECT progress FROM run_checkpoints WHERE run_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)?;
            if let Some(saved) = saved {
                let (step, _): resume::Saved = serde_json::from_str(&saved)?;
                revision.clone_from(step.revision());
            }
        }
        for change in changes {
            tx.execute("INSERT INTO provider_switches
                (run_id,role,from_provider,to_provider,reason,wait_seconds,revision,attempt_id)
                VALUES (?1,?2,?3,?4,?5,?6,?7,
                 (SELECT a.id FROM attempts a JOIN attempt_models m ON a.id=m.attempt_id
                  WHERE a.id=(SELECT max(id) FROM attempts WHERE run_id=?1) AND ?8
                  AND a.status IN ('failed','not_started') AND m.provider=?3 AND a.role IN (?2,'compatibility')))",
                params![id,change.role.as_str(),change.from,change.to,change.reason,change.wait,
                    revision.as_str(),claimed && change.reason!=REVIEW_INDEPENDENCE]).map_err(StoreError::from)?;
            crate::history::switch(
                &tx,
                input.run,
                revision.as_str(),
                &input.policy.digest,
                [change.role.as_str(), change.from, change.to, change.reason],
            )
            .map_err(StoreError::from)?;
        }
        // A pre-claim attempt may have stopped while the run was still registered.
        tx.execute("DELETE FROM run_stops WHERE run_id=?1", [id])
            .map_err(StoreError::from)?;
        tx.execute("DELETE FROM provider_checks", [])
            .map_err(StoreError::from)?;
        if cancel.load(Ordering::Relaxed)
            || safety::check().is_err()
            || self.cancel_requested(input.run)?
        {
            return Ok(false);
        }
        tx.commit().map_err(StoreError::from)?;
        for change in changes {
            crate::commands::diagnostic(format!(
                "{}: {} -> {} ({})",
                change.role.as_str(),
                change.from,
                change.to,
                change.reason
            ));
        }
        Ok(true)
    }
}

impl Inputs<'_> {
    pub(crate) fn switched(&self, store: &Store) -> Result<bool, StoreError> {
        Ok(self.policy.has_fallback()
            && store.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_switches WHERE run_id=?1)",
                [self.run.get()],
                |r| r.get::<_, bool>(0),
            )?)
    }

    pub(super) fn after_failure(
        &self,
        store: &Store,
        error: WorkflowError,
        adapters: [&dyn Adapter; 2],
        cancel: &AtomicBool,
        pending: &mut Option<(&Worker, PathBuf)>,
    ) -> WorkflowError {
        match self.substitute(store, &error, adapters, cancel, Some(pending)) {
            Ok(true) => WorkflowError::ProviderSwitched,
            Ok(false) => error,
            Err(held) => held,
        }
    }

    fn substitute(
        &self,
        store: &Store,
        error: &WorkflowError,
        adapters: [&dyn Adapter; 2],
        cancel: &AtomicBool,
        pending: Option<&mut Option<(&Worker, PathBuf)>>,
    ) -> Result<bool, WorkflowError> {
        let Some(choices) = &self.policy.choices else {
            return Ok(false);
        };
        let providers = self
            .policy
            .document
            .providers
            .as_ref()
            .ok_or(WorkflowError::ProviderPolicy)?;
        let settings = providers
            .fallback
            .as_ref()
            .ok_or(WorkflowError::ProviderPolicy)?;
        let now = crate::limits::clock(&store.connection).map_err(StoreError::from)?;
        let Some(failure) = eligible(error, adapters, now, settings.rate_limit_wait_seconds) else {
            return Ok(false);
        };
        if cancel.load(Ordering::Relaxed)
            || safety::check().is_err()
            || store.cancel_requested(self.run)?
        {
            return Ok(false);
        }
        let claimed = pending.is_some();
        let _lease = if claimed {
            None
        } else {
            let lease = store.lock_workflow(self.run)?;
            if store.run(self.run)?.status != super::RunStatus::Registered {
                return Ok(false);
            }
            Some(lease)
        };
        let previous = authors(store, self.run, choices)?;
        let changes = match choices.choose(providers, &failure, &previous) {
            Err(WorkflowError::ReviewHeld(_))
                if matches!(error, WorkflowError::Store(StoreError::Paused { .. })) =>
            {
                return Ok(false);
            }
            other => other?,
        };
        if changes.is_empty() {
            return Ok(false);
        }
        if let Some(slot) = pending
            && let Some((worker, path)) = slot.as_ref()
        {
            if worker.finish_recorded(path).is_err() {
                return Ok(false);
            }
            *slot = None;
        }
        if !store.record_switches(self, &changes, claimed, cancel)? {
            return Ok(false);
        }
        choices.live.store(claimed, Ordering::Relaxed);
        Ok(true)
    }

    /// Check account pauses before opening a worker or taking the claim.
    ///
    /// # Errors
    /// Preserves the original pause when no switch is possible.
    pub fn available(
        &self,
        store: &Store,
        entries: [&Entry; 2],
        cancel: &AtomicBool,
    ) -> anyhow::Result<bool> {
        let sign_in = crate::spaces::Account::for_root(store, self.source)?;
        match store.check_account_limits(
            entries.map(|e| (Some(e.adapter), sign_in.key(e.adapter.as_str()))),
            &store.project_limits(self.source)?,
        ) {
            Ok(()) => Ok(true),
            Err(error @ StoreError::Paused { .. }) if self.policy.has_fallback() => {
                let adapters = entries.map(|entry| entry.install(&sign_in));
                let failure = WorkflowError::Store(error);
                if self.substitute(store, &failure, [&adapters[0], &adapters[1]], cancel, None)? {
                    return Ok(false);
                }
                match failure {
                    WorkflowError::Store(original) => Err(original.into()),
                    other => Err(other.into()),
                }
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn probe_writer(
        &self,
        writer: &dyn Adapter,
        cancel: &AtomicBool,
    ) -> Result<(), WorkflowError> {
        if self.policy.has_fallback() {
            crate::provider::probe_for_run(
                writer,
                self.policy.agent_timeout(Role::Implement),
                cancel,
            )
            .map_err(WorkflowError::ProviderCompatibility)?;
            // This probe checks installation only. A resumed review may never call the writer.
            writer.clear_outage();
        }
        Ok(())
    }

    /// Identify a missing executable before the host sandbox proof.
    ///
    /// # Errors
    /// Returns a probe failure if there is no approved replacement.
    pub fn worker_available(
        &self,
        store: &Store,
        adapters: [&dyn Adapter; 2],
        cancel: &AtomicBool,
    ) -> Result<bool, WorkflowError> {
        if let Err(error) = self.probe_writer(adapters[0], cancel) {
            if self.substitute(store, &error, adapters, cancel, None)? {
                return Ok(false);
            }
            return Err(error);
        }
        Ok(true)
    }
}

impl Inputs<'_> {
    /// A resumed claim can switch only from inside the workflow, after ownership
    /// is verified. Leave that path alone when an approved replacement exists.
    ///
    /// # Errors
    /// Returns the pause when the account still cannot answer.
    pub fn check_resume_wait(
        &self,
        store: &Store,
        entries: [&Entry; 2],
        checker: &crate::limits::wait::Checker<'_>,
    ) -> anyhow::Result<()> {
        let (Some(choices), Some(providers)) =
            (&self.policy.choices, &self.policy.document.providers)
        else {
            return Ok(());
        };
        let Some(settings) = &providers.fallback else {
            return Ok(());
        };
        let now = crate::limits::clock(&store.connection)?;
        for (entry, role) in entries.into_iter().zip([Role::Implement, Role::Review]) {
            let sign_in = crate::spaces::Account::for_root(store, self.source)?;
            let account = sign_in.key(entry.adapter.as_str());
            if !store.check_due(account, Some(self.run))? {
                continue;
            }
            if let Err(error @ StoreError::Paused { .. }) = store.check_pause(account, now) {
                let adapters = entries.map(|entry| entry.install(&sign_in));
                let failure = WorkflowError::Store(error);
                if let Some(reason) = eligible(
                    &failure,
                    [&adapters[0], &adapters[1]],
                    now,
                    settings.rate_limit_wait_seconds,
                ) && choices
                    .choose(providers, &reason, &authors(store, self.run, choices)?)
                    .is_ok_and(|changes| !changes.is_empty())
                {
                    continue;
                }
                checker.inline(store, self.run, entry, self.policy.model(role), role)?;
                store.check_pause(account, crate::limits::clock(&store.connection)?)?;
            }
        }
        Ok(())
    }
}
