use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use metaphor_factory::{
    context,
    dit::Tracker,
    handoff::Revision,
    isolation::{IsolationError, Worker},
    provider::Adapter,
    registry::Entry,
    run::RunId,
    spaces::Account,
    store::Store,
    workflow::{self, Inputs, Policy, ReviewReady},
};
use sha2::{Digest, Sha256};

use crate::{Config, ExecutionSpec, read_input, workspace::Selection};

// Only a fresh binding can hold an undispatched entry. A later gate failure
// belongs to the started run and must keep its own stop reason.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub(crate) struct WorkspaceRefusal(workflow::WorkflowError);

pub(crate) struct Prepared<'a> {
    config: &'a Config,
    spec: &'a ExecutionSpec,
    selected: Selection,
    policy: Policy,
    providers: [&'a Entry; 2],
    policy_digest: [u8; 32],
    task: String,
    base: Revision,
}

impl<'a> Prepared<'a> {
    pub(crate) fn read(spec: &'a ExecutionSpec, config: &'a Config) -> anyhow::Result<Self> {
        Self::read_saved(spec, config, None)
    }

    pub(crate) fn read_saved(
        spec: &'a ExecutionSpec,
        config: &'a Config,
        saved: Option<&serde_json::Value>,
    ) -> anyhow::Result<Self> {
        Self::read_with(spec, config, saved, read_input)
    }

    pub(crate) fn read_with(
        spec: &'a ExecutionSpec,
        config: &'a Config,
        saved: Option<&serde_json::Value>,
        read_input: impl Fn(&std::path::Path) -> anyhow::Result<Vec<u8>>,
    ) -> anyhow::Result<Self> {
        let selected = spec.target.resolve(config)?;
        let policy = read_input(&spec.policy)?;
        let mut decoded = Policy::decode_for_execution(
            &policy,
            &config.workflows,
            &config.providers,
            &selected.project_root,
            &spec.base,
            saved,
            config.approval.as_ref(),
        )?;
        if spec.full {
            decoded.force_full();
        }
        decoded.set_resource_limits(&config.resource_limits)?;
        decoded.bind_decision_sources(&config.decision_sources)?;
        decoded.bind_path(&selected.project_root, &spec.policy)?;
        if decoded.is_report() {
            anyhow::ensure!(
                !spec.with_metaphor_brief,
                "reports use only their named files and task"
            );
            let state = config
                .state_dir()
                .ancestors()
                .find(|path| path.exists())
                .ok_or_else(|| anyhow::anyhow!("cannot locate state directory"))?;
            anyhow::ensure!(
                !state
                    .canonicalize()?
                    .starts_with(selected.project_root.canonicalize()?),
                "reports require a state directory outside the repository"
            );
        }
        let task = read_input(&spec.task)?;
        if decoded
            .scenario_digest()
            .is_some_and(|digest| digest == digest_hex(&Sha256::digest(&task)))
        {
            return Err(workflow::WorkflowError::HiddenPolicy.into());
        }
        crate::spaces_cli::check_generic(config, &selected.project_root, &decoded)?;
        let providers = decoded.resolve_with_agents(&config.providers, &config.agents)?;
        let limits = config.selected_limits(&selected.project_root)?;
        for entry in providers
            .into_iter()
            .chain(decoded.fallback_entries(&config.providers)?)
        {
            entry.check_requirements(
                selected.require_provider_isolation || config.unattended_worker.is_some(),
                &limits,
            )?;
        }
        decoded.verify_extensions(&selected.project_root)?;
        Ok(Self {
            config,
            spec,
            selected,
            providers,
            policy: decoded,
            policy_digest: Sha256::digest(&policy).into(),
            task: String::from_utf8(task)?,
            base: spec.base.clone().try_into()?,
        })
    }

    pub(crate) fn bind_rules(
        &mut self,
        store: &Store,
        run: Option<RunId>,
        warn: bool,
    ) -> anyhow::Result<()> {
        use metaphor_factory::workspace_rules::Checkpoint;
        let config = self.config;
        let current = || {
            store.project_rules(
                &self.selected.project_root,
                &config.workspace_rules,
                &config.source_path,
            )
        };
        let checkpoint = run
            .map(|id| store.checkpoint_rules(id))
            .transpose()?
            .unwrap_or(Checkpoint::New);
        let rules = match checkpoint {
            Checkpoint::New => {
                return self
                    .policy
                    .bind_workspace(current()?)
                    .map_err(|error| WorkspaceRefusal(error).into());
            }
            Checkpoint::Started(saved) => {
                if warn && current().ok().as_ref() != Some(&saved) {
                    metaphor_factory::commands::diagnostic(serde_json::json!({
                        "event":"workspace_rules_warning","run_id":run,
                        "warning":"Workspace rules have changed or are unreadable. This run keeps the version it started with."
                    }).to_string());
                }
                saved
            }
        };
        self.policy.bind_workspace(rules)?;
        Ok(())
    }

    pub(crate) fn guard(&self, store: &Store, tracker: &str) -> Result<(), IsolationError> {
        crate::spaces_cli::guard(
            store,
            self.config,
            self.spec,
            &self.selected.project_root,
            &self.policy,
            tracker,
        )
        .map_err(|error| IsolationError::Space(error.to_string()))
    }

    pub(crate) fn monitor(
        &self,
        store: &Store,
        id: RunId,
        console: bool,
    ) -> Option<crate::console::progress::Monitor> {
        if !console && self.policy.is_report() {
            return None;
        }
        crate::console::progress::Monitor::start(store, self.config, id, console)
    }

    pub(crate) fn fingerprint(&self) -> anyhow::Result<[u8; 32]> {
        let orcargo = self
            .selected
            .orcargo_target()
            .map(|(path, _)| read_input(path))
            .transpose()?;
        let target = serde_json::to_vec(&self.selected)?;
        let mut digest = Sha256::new();
        digest.update(self.policy_digest);
        if let Some(route) = self.policy.route() {
            digest.update(serde_json::to_vec(route)?);
        }
        if self.spec.full {
            digest.update(b"full");
        }
        if let Some(workflow) = self.policy.workflow_digest() {
            digest.update(workflow);
        }
        if let Some(scenarios) = self.policy.scenario_digest() {
            digest.update(scenarios);
        }
        if self.config.providers.is_explicit() {
            digest.update(Sha256::digest(serde_json::to_vec(&self.providers)?));
            let extra = self.policy.fallback_entries(&self.config.providers)?;
            if !extra.is_empty() {
                digest.update(Sha256::digest(serde_json::to_vec(&extra)?));
            }
        }
        if self.policy.uses_agents() {
            digest.update(Sha256::digest(serde_json::to_vec(
                &self.policy.agent_identities(),
            )?));
        }
        if let Some(pin) = self.policy.extension_digest()? {
            digest.update(pin);
        }
        digest.update(Sha256::digest(&self.task));
        digest.update(Sha256::digest(target));
        digest.update(Sha256::digest(orcargo.as_deref().unwrap_or_default()));
        for name in self.policy.decision_sources() {
            digest.update(Sha256::digest(serde_json::to_vec(
                &self.config.decision_sources[name],
            )?));
        }
        Ok(digest.finalize().into())
    }

    pub(crate) fn approved_checksums(&self) -> (String, String) {
        (
            digest_hex(&self.policy_digest),
            digest_hex(&Sha256::digest(&self.task)),
        )
    }

    pub(crate) fn preview_limit(
        mut self,
        store: &Store,
        id: RunId,
        fingerprint: [u8; 32],
    ) -> anyhow::Result<(workflow::LimitPlan, metaphor_factory::estimate::Target)> {
        self.bind_rules(store, Some(id), false)?;
        self.policy.bind_execution(String::new(), fingerprint);
        self.policy
            .select_providers(store, id, &self.config.providers)?;
        let brief = self.brief(&store.run(id)?)?;
        let inputs = self.inputs(id, brief.as_deref(), None);
        Ok((
            inputs.limit_plan(store, self.config.unattended_worker.as_ref())?,
            inputs.limit_target(),
        ))
    }

    fn brief(&self, record: &metaphor_factory::run::Run) -> anyhow::Result<Option<String>> {
        if !self.spec.with_metaphor_brief {
            return Ok(None);
        }
        Ok(Some(context::metaphor_brief(
            &self.selected.workspace_root,
            &self.spec.target.project,
            record.task.tracker(),
            record.task.issue(),
        )?))
    }

    pub(crate) fn review_access_warning(&self) -> Option<String> {
        self.policy.review_access_warning()
    }

    fn bind_execution(&mut self, store: &Store, direct: bool) -> anyhow::Result<()> {
        let checksum = digest_hex(&self.policy_digest);
        crate::history_cli::observe(store, self.config, &self.spec.target, &checksum)?;
        let request = if direct {
            let mut request = serde_json::to_value(self.spec)?;
            request["task"] = serde_json::to_value(std::path::absolute(&self.spec.task)?)?;
            request["policy"] = serde_json::to_value(std::path::absolute(&self.spec.policy)?)?;
            serde_json::to_string(&request)?
        } else {
            String::new()
        };
        if let Some(route) = self.policy.route() {
            metaphor_factory::commands::diagnostic(format!("Factory route {route}"));
        }
        let fingerprint = self.fingerprint()?;
        self.policy.bind_execution(request, fingerprint);
        Ok(())
    }

    pub(crate) fn execute(
        mut self,
        store: &Store,
        id: RunId,
        cancel: &AtomicBool,
        queued_tracker: Option<&Tracker<'_>>,
        resume: Option<bool>,
    ) -> anyhow::Result<ReviewReady> {
        self.bind_rules(store, Some(id), true)?;
        let record = store.run(id)?;
        self.guard(store, record.task.tracker())?;
        self.bind_execution(store, queued_tracker.is_none())?;
        // A repeated execute must not probe a provider while waiting for an answer.
        if matches!(
            record.status,
            metaphor_factory::run::RunStatus::NeedsInput
                | metaphor_factory::run::RunStatus::GateHeld
        ) && {
            let audit = self.config.audit(store, id)?;
            audit
                .questions
                .last()
                .is_some_and(|q| q.answered_at.is_none())
                || audit
                    .instruction_conflicts
                    .is_some_and(|report| report.pending())
        } {
            anyhow::bail!("run is waiting for the owner. Inspect it with run questions");
        }
        if self.policy.requires_container() && self.config.unattended_worker.is_none() {
            return Err(IsolationError::Required.into());
        }
        if let Some(warning) = self.review_access_warning() {
            crate::workflow_cli::review_access_warning(&warning, Some(id));
        }
        let account = Account::for_root(store, &self.selected.project_root)?;
        self.policy.bind_account(&account)?;
        let mut mode = resume;
        loop {
            let pair = self
                .policy
                .select_providers(store, id, &self.config.providers)?
                .unwrap_or(self.providers);
            account.check_pair(pair, self.config.unattended_worker.is_some(), cancel)?;
            if mode.is_none() || !self.policy.has_fallback() {
                match self.inputs(id, None, None).available(store, pair, cancel) {
                    Ok(true) => (),
                    Ok(false) => continue,
                    Err(error) => {
                        self.config.checker(cancel).blocked(
                            store,
                            id,
                            &self.policy,
                            pair,
                            error,
                            queued_tracker.is_some(),
                        )?;
                        continue;
                    }
                }
            } else if queued_tracker.is_none() {
                self.inputs(id, None, None).check_resume_wait(
                    store,
                    pair,
                    &self.config.checker(cancel),
                )?;
            }
            match self.dispatch(
                store,
                &record,
                cancel,
                queued_tracker,
                mode,
                (pair, &account),
            ) {
                Ok(Some(ready)) => return Ok(ready),
                Ok(None) => (),
                Err(error)
                    if matches!(
                        error.downcast_ref::<workflow::WorkflowError>(),
                        Some(workflow::WorkflowError::ProviderSwitched)
                    ) =>
                {
                    mode = Some(false);
                }
                Err(error) => {
                    // A concurrent rejection at reservation still permits a pre-claim switch.
                    if mode.is_none()
                        && matches!(
                            error.downcast_ref::<workflow::WorkflowError>(),
                            Some(workflow::WorkflowError::Store(
                                metaphor_factory::store::StoreError::Paused { .. }
                            ))
                        )
                        && store.run(id)?.status == metaphor_factory::run::RunStatus::Registered
                    {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    fn dispatch(
        &self,
        store: &Store,
        record: &metaphor_factory::run::Run,
        cancel: &AtomicBool,
        queued_tracker: Option<&Tracker<'_>>,
        resume: Option<bool>,
        (pair, account): ([&Entry; 2], &Account),
    ) -> anyhow::Result<Option<ReviewReady>> {
        let id = record.id;
        let worker = self
            .config
            .unattended_worker
            .as_ref()
            .map(|config| {
                self.policy.verify_worker()?;
                if self.spec.with_metaphor_brief {
                    return Err(IsolationError::HostCheck("Metaphor brief".to_owned()));
                }
                config.open_with_cancel(cancel)
            })
            .transpose()?;
        let registered = Tracker::Registered(record.task.tracker());
        let tracker = queued_tracker.unwrap_or(&registered);
        let brief = self.brief(record)?;
        let inputs = self.inputs(id, brief.as_deref(), worker.as_ref());
        let execute = if queued_tracker.is_some() {
            workflow::execute_queued
        } else {
            workflow::execute
        };
        // The sandbox probe starts Codex. Defer it until required criteria
        // and instruction checks have run under the claim.
        let [mut implementation, mut reviewer] =
            pair.map(|entry| entry.install_for_run(account, worker.as_ref()));
        implementation.probe_root(&self.selected.project_root);
        if resume.is_none()
            && worker.is_some()
            && !self.policy.is_report()
            && !self.policy.requires_criteria()
            && !self.policy.checks_instructions()
        {
            if !inputs.worker_available(store, [&implementation, &reviewer], cancel)? {
                return Ok(None);
            }
            let approval = self.config.approval.as_ref();
            implementation.verify_worker_host(inputs.state_dir, tracker, cancel, approval)?;
        }
        if let Some(confirmed) = resume {
            return Ok(Some(workflow::resume(
                store,
                tracker,
                &inputs,
                &mut implementation,
                &mut reviewer,
                cancel,
                confirmed,
            )?));
        }
        Ok(Some(execute(
            store,
            tracker,
            &inputs,
            &mut implementation,
            &mut reviewer,
            cancel,
        )?))
    }

    pub(crate) fn resume_review(
        mut self,
        store: &Store,
        run: RunId,
        tracker: &Tracker<'_>,
        cancel: &AtomicBool,
    ) -> anyhow::Result<Revision> {
        self.bind_rules(store, Some(run), true)?;
        self.guard(store, store.run(run)?.task.tracker())?;
        if self.config.unattended_worker.is_some() || self.policy.requires_container() {
            self.policy.verify_worker()?;
        }
        Ok(workflow::resume_review(
            store,
            tracker,
            &self.inputs(run, None, None),
            cancel,
        )?)
    }

    fn inputs<'b>(
        &'b self,
        run: RunId,
        brief: Option<&'b str>,
        worker: Option<&'b Worker>,
    ) -> Inputs<'b> {
        Inputs {
            run,
            source: &self.selected.project_root,
            workspace_root: &self.selected.workspace_root,
            expected_base: &self.base,
            scope: &self.spec.scope,
            state_dir: self.config.state_dir(),
            environment: &self.spec.target.environment,
            task: &self.task,
            brief,
            policy: &self.policy,
            orcargo: self.selected.orcargo_target(),
            worker,
        }
    }
}

pub(crate) fn check_providers(
    bytes: &[u8],
    path: &std::path::Path,
    space: Option<&str>,
) -> anyhow::Result<()> {
    let mut config = path.try_exists()?.then(|| Config::load(path)).transpose()?;
    let defaults = metaphor_factory::registry::Registry::default();
    let mut policy = Policy::decode_scoped(
        bytes,
        config.as_ref().map_or(&[], |c| c.workflows.as_slice()),
        config.as_ref().map_or(&defaults, |c| &c.providers),
        std::path::Path::new("."),
        "HEAD",
        None,
    )?;
    if policy.requires_container() && config.is_none() {
        config = Some(Config::load(path)?);
    }
    let _scope = config.as_ref().map(Config::monitor);
    metaphor_factory::safety::check()?;
    let cancel = cancellation(false)?;
    let entries = match &config {
        Some(cfg) => policy.resolve_with_agents(&cfg.providers, &cfg.agents)?,
        None => policy.resolve_providers(&defaults)?,
    };
    let generic = entries
        .iter()
        .any(|entry| entry.adapter == metaphor_factory::model_policy::Provider::Generic);
    if let Some(cfg) = &config {
        let mut limits = cfg.provider_limits.clone();
        if !cfg.workspace_limits.is_empty() || !cfg.workspace_rules.is_empty() {
            let store = cfg.read_limit_store()?;
            if let Some(key) = space {
                let selected = metaphor_factory::spaces::registrations(Some(&store))?
                    .into_iter()
                    .find(|entry| entry.key() == key)
                    .ok_or_else(|| anyhow::anyhow!("unknown space"))?;
                limits = store.project_limits(&selected.root)?;
            }
        }
        for entry in entries
            .into_iter()
            .chain(policy.fallback_entries(&cfg.providers)?)
        {
            entry.check_requirements(cfg.unattended_worker.is_some(), &limits)?;
        }
    }
    let account = if let Some(key) = space {
        let cfg = config
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing registry"))?;
        Account::for_space(&Store::open_for_read(&cfg.database_path())?, key)?
    } else {
        Account::default()
    };
    account.check_pair(
        entries,
        config
            .as_ref()
            .is_some_and(|cfg| cfg.unattended_worker.is_some()),
        &cancel,
    )?;
    let worker = if policy.requires_container() || generic {
        config
            .as_ref()
            .and_then(|config| config.unattended_worker.as_ref())
            .map(|cfg| cfg.open_with_cancel(&cancel))
            .transpose()?
    } else {
        None
    };
    let [mut implementation, mut reviewer] =
        entries.map(|entry| entry.install_for_run(&account, worker.as_ref()));
    let result = policy.check_providers_with_worker(
        &mut implementation,
        &mut reviewer,
        &cancel,
        worker.as_ref(),
    );
    if generic && let Some(worker) = worker {
        worker.finish()?;
    }
    result?;
    Ok(())
}

fn digest_hex(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    digest
        .iter()
        .flat_map(|byte| {
            [
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 0x0f)]),
            ]
        })
        .collect()
}

pub(crate) fn cancellation(terminal: bool) -> anyhow::Result<Arc<AtomicBool>> {
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&cancel);
    ctrlc::set_handler(move || {
        if !signal.swap(true, Ordering::Relaxed) && terminal {
            metaphor_factory::commands::diagnostic(
                "Cancellation requested. Waiting for the runner to stop.".into(),
            );
        }
    })?;
    Ok(cancel)
}
