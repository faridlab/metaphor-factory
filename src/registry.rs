//! Operator-owned provider identities. Policy files can name an entry but cannot supply a command.

mod generic;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::claude::Claude;
use crate::codex::Codex;
use crate::limits::Limits;
use crate::model_policy::{ModelSelection, Provider, ProviderPolicy, safe_identifier, valid_id};
use crate::provider::{Adapter, Capabilities, Event, Invocation, ProviderError, Request, Role};
use crate::secret_scan::Scanner;
use crate::spaces::Account;
use crate::workflow::WorkflowError;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub adapter: Provider,
    executable: Option<String>,
    model: Option<String>,
    roles: Vec<Role>,
    #[serde(default)]
    pub limits: Limits,
    #[serde(skip_serializing_if = "Option::is_none")]
    cli: Option<Box<generic::Definition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt: Option<String>,
}

impl Entry {
    fn builtin(adapter: Provider) -> Self {
        Self {
            id: adapter.as_str().to_owned(),
            adapter,
            executable: None,
            model: None,
            roles: vec![adapter.roles()[0]],
            limits: Limits::new(),
            cli: None,
            receipt: None,
        }
    }

    fn valid(&self) -> bool {
        let configured = match (&self.cli, self.adapter) {
            (Some(cli), Provider::Generic) => cli.valid(self),
            (None, Provider::Codex | Provider::Claude) => self.receipt.is_none(),
            _ => false,
        };
        configured
            && valid_id(&self.id)
            && (!matches!(self.id.as_str(), "codex" | "claude") || self.id == self.adapter.as_str())
            && self.executable.as_deref().is_none_or(|path| {
                Path::new(path).is_absolute()
                    && !path.chars().any(char::is_control)
                    && Scanner::default()
                        .check("provider executable", path)
                        .is_ok()
            })
            && self
                .model
                .as_deref()
                .is_none_or(|model| model != "unknown" && safe_identifier(model).is_some())
    }

    pub(crate) fn resolve_model(
        &self,
        selection: &mut ModelSelection,
    ) -> Result<(), WorkflowError> {
        if selection.model.is_empty() {
            selection.model = self.model.clone().ok_or(WorkflowError::ProviderPolicy)?;
        }
        if self.cli.as_ref().is_some_and(|cli| !cli.accepts(selection)) {
            return Err(WorkflowError::ProviderPolicy);
        }
        Ok(())
    }

    #[must_use]
    pub fn install(&self, account: &Account) -> Registered<'_> {
        self.install_for_run(account, None)
    }

    #[must_use]
    pub fn install_for_report<'a>(
        &'a self,
        account: &Account,
        checker: &'a crate::limits::wait::Checker<'a>,
    ) -> Registered<'a> {
        let mut adapter = self.install(account);
        adapter.report_checks = Some(checker);
        adapter
    }

    #[must_use]
    pub fn install_for_run(
        &self,
        account: &Account,
        worker: Option<&crate::isolation::Worker>,
    ) -> Registered<'_> {
        let inner = match self.adapter {
            Provider::Codex => {
                let mut adapter = Codex::new(self.executable.clone(), self.assigned_role());
                adapter.account = account.clone();
                Installed::Codex(adapter)
            }
            Provider::Claude => {
                let mut adapter = Claude::new(self.executable.clone(), self.assigned_role());
                adapter.account = account.clone();
                Installed::Claude(adapter)
            }
            Provider::Generic => {
                let Some(cli) = &self.cli else {
                    unreachable!("registry requires a CLI definition");
                };
                let mut adapter = generic::Generic::new(self, cli);
                adapter.bind_worker(worker);
                Installed::Generic(Box::new(adapter))
            }
        };
        Registered {
            entry: self,
            refused: account.folder().is_some()
                && self.adapter == Provider::Generic
                && (worker.is_none() || self.unknown_isolation()),
            inner,
            observation: crate::outage::Observation::default(),
            report_checks: None,
        }
    }
}

pub struct Registry {
    pub(crate) extensions: crate::extensions::Registrations,
    entries: Vec<Entry>,
    explicit: bool,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            entries: vec![
                Entry::builtin(Provider::Codex),
                Entry::builtin(Provider::Claude),
            ],
            explicit: false,
            extensions: crate::extensions::Registrations::default(),
        }
    }
}

impl<'de> Deserialize<'de> for Registry {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        // Deserializer diagnostics can include untrusted values, even for a failed credential check.
        let invalid = || <D::Error as serde::de::Error>::custom("invalid provider registry");
        let entries = Vec::<Entry>::deserialize(input).map_err(|_| invalid())?;
        let mut ids = BTreeSet::new();
        if entries.is_empty()
            || entries
                .iter()
                .any(|entry| !entry.valid() || !ids.insert(&entry.id))
        {
            return Err(invalid());
        }
        Ok(Self {
            entries,
            explicit: true,
            extensions: crate::extensions::Registrations::default(),
        })
    }
}

impl Registry {
    /// Each registered tool server's name and how many tools it may pass on.
    pub fn tool_servers(&self) -> impl Iterator<Item = (&str, usize)> {
        self.extensions.tool_servers()
    }

    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    #[must_use]
    pub fn is_explicit(&self) -> bool {
        self.explicit
    }

    /// Resolve the built-in role assignments when a policy omits provider profiles.
    ///
    /// # Errors
    /// Returns an error if an entry is absent or cannot perform its default role.
    pub fn default_pair(&self) -> Result<[&Entry; 2], WorkflowError> {
        self.resolve(None)
    }

    pub(crate) fn lookup(&self, id: &str) -> Result<&Entry, WorkflowError> {
        self.entries
            .iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| WorkflowError::UnknownProvider(id.to_owned()))
    }

    pub(crate) fn resolve(
        &self,
        policy: Option<&mut ProviderPolicy>,
    ) -> Result<[&Entry; 2], WorkflowError> {
        let entries = if let Some(policy) = policy {
            let current = &mut policy.current;
            let implement = self.lookup(&current.implement.provider)?;
            let review = self.lookup(&current.review.provider)?;
            implement.resolve_model(&mut current.implement)?;
            review.resolve_model(&mut current.review)?;
            policy.check_independence(implement.adapter, review.adapter)?;
            [implement, review]
        } else {
            [self.lookup("codex")?, self.lookup("claude")?]
        };
        for (entry, role) in entries.into_iter().zip([Role::Implement, Role::Review]) {
            if !entry.allows(role) {
                return Err(WorkflowError::ProviderRole(entry.id.clone(), role));
            }
        }
        Ok(entries)
    }
}

impl Entry {
    // Only an exact single-role listing opts a built-in into its second profile.
    pub(crate) fn assigned_role(&self) -> Role {
        match self.roles.as_slice() {
            [only] => *only,
            _ => self.adapter.roles()[0],
        }
    }

    pub(crate) fn allows(&self, role: Role) -> bool {
        self.roles.contains(&role)
            && (self.adapter == Provider::Generic || self.assigned_role() == role)
    }
}

enum Installed<'a> {
    Generic(Box<generic::Generic<'a>>),
    Codex(Codex),
    Claude(Claude),
}

pub struct Registered<'a> {
    refused: bool,
    entry: &'a Entry,
    inner: Installed<'a>,
    observation: crate::outage::Observation,
    report_checks: Option<&'a crate::limits::wait::Checker<'a>>,
}

impl Registered<'_> {
    /// Exclude only this checkout from the private read probes.
    pub fn probe_root(&mut self, root: &Path) {
        if let Installed::Codex(adapter) = &mut self.inner {
            adapter.probe_root = Some(root.to_owned());
        }
    }

    pub(crate) fn disable_tools(&mut self) {
        match &mut self.inner {
            Installed::Codex(adapter) => {
                // The reviewer already disables the shell and enforces its review schema.
                if adapter.supports_role(Role::Implement) {
                    adapter.require_report(true);
                }
            }
            Installed::Claude(adapter) => adapter.deny_tools = true,
            Installed::Generic(adapter) => adapter.deny_tools = true,
        }
    }

    #[must_use]
    pub fn unknown_events(&self) -> u64 {
        match &self.inner {
            Installed::Generic(adapter) => adapter.unknown(),
            _ => 0,
        }
    }

    fn adapter(&self) -> &dyn Adapter {
        match &self.inner {
            Installed::Generic(adapter) => adapter.as_ref(),
            Installed::Codex(adapter) => adapter,
            Installed::Claude(adapter) => adapter,
        }
    }

    fn adapter_mut(&mut self) -> &mut dyn Adapter {
        match &mut self.inner {
            Installed::Generic(adapter) => adapter.as_mut(),
            Installed::Codex(adapter) => adapter,
            Installed::Claude(adapter) => adapter,
        }
    }

    fn require(&self, role: Role) -> Result<(), ProviderError> {
        if self.refused {
            return Err(ProviderError::AuthenticationUnavailable);
        }
        if self.entry.allows(role) {
            Ok(())
        } else {
            Err(ProviderError::UnsupportedRole(role))
        }
    }
}

impl Adapter for Registered<'_> {
    fn check_report_limit(
        &self,
        store: &crate::store::Store,
        run: crate::run::RunId,
        selection: Option<&ModelSelection>,
        role: Role,
    ) -> std::io::Result<()> {
        if let Some(checker) = self.report_checks {
            checker
                .inline(store, run, self.entry, selection, role)
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    fn outage(&self) -> Option<crate::outage::Outage> {
        self.observation.reason.get()
    }

    fn clear_outage(&self) {
        self.observation.clear();
    }

    fn begin_call(&mut self) -> Result<crate::provider::AttemptFiles, ProviderError> {
        self.observation.clear();
        self.adapter_mut().begin_call()
    }
    fn local_model(&self) -> bool {
        self.adapter().local_model()
    }
    fn final_output(&self) -> bool {
        self.adapter().final_output()
    }

    fn supports_broker(&self) -> bool {
        self.adapter().supports_broker()
    }

    fn provider(&self) -> Option<Provider> {
        Some(self.entry.adapter)
    }

    fn supports_role(&self, role: Role) -> bool {
        self.entry.allows(role)
    }

    fn account(&self) -> &str {
        self.adapter().account()
    }
    fn adapter_name(&self) -> &'static str {
        self.adapter().adapter_name()
    }

    fn provider_id(&self) -> &str {
        &self.entry.id
    }

    fn permission_profile(&self, preflight: bool) -> &'static str {
        self.adapter().permission_profile(preflight)
    }

    fn extra_limits(&self) -> Option<&Limits> {
        (!self.entry.limits.is_empty()).then_some(&self.entry.limits)
    }

    fn review_decoder(&self) -> Option<Box<dyn Adapter + Send>> {
        self.adapter().review_decoder()
    }

    fn context_reviewer(&self) -> Result<Self, ProviderError> {
        self.require(Role::Review)?;
        let inner = match &self.inner {
            Installed::Generic(_) => return Err(ProviderError::ReviewContext),
            Installed::Codex(adapter) => Installed::Codex(adapter.context_reviewer()?),
            Installed::Claude(adapter) => Installed::Claude(adapter.context_reviewer()?),
        };
        Ok(Self {
            entry: self.entry,
            refused: self.refused,
            observation: crate::outage::Observation::default(),
            report_checks: None,
            inner,
        })
    }

    fn take_review_reads(&mut self) -> Vec<String> {
        self.adapter_mut().take_review_reads()
    }

    fn require_report(&mut self, enabled: bool) {
        self.adapter_mut().require_report(enabled);
    }

    fn require_plan(&mut self, enabled: bool) {
        self.adapter_mut().require_plan(enabled);
    }

    fn require_plan_topics(&mut self, enabled: bool) {
        self.adapter_mut().require_plan_topics(enabled);
    }

    fn require_criteria(&mut self, enabled: bool) {
        self.adapter_mut().require_criteria(enabled);
    }

    fn require_resolutions(&mut self, enabled: bool) {
        self.adapter_mut().require_resolutions(enabled);
    }

    fn require_verdicts(&mut self, enabled: bool) {
        self.adapter_mut().require_verdicts(enabled);
    }

    fn verify_worker_host(
        &mut self,
        state: &Path,
        tracker: &crate::dit::Tracker<'_>,
        cancel: &AtomicBool,
        approval: Option<&crate::presence::Settings>,
    ) -> Result<(), crate::isolation::IsolationError> {
        self.adapter_mut()
            .verify_worker_host(state, tracker, cancel, approval)
    }

    fn verify_hidden(
        &mut self,
        state: &Path,
        tracker: &crate::dit::Tracker<'_>,
        cancel: &AtomicBool,
        file: &Path,
        approval: Option<&crate::presence::Settings>,
    ) -> Result<(), crate::isolation::IsolationError> {
        self.adapter_mut()
            .verify_hidden(state, tracker, cancel, file, approval)
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        self.probe_with_limits(Duration::from_secs(30), &AtomicBool::new(false))
    }

    fn probe_with_limits(
        &self,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Capabilities, ProviderError> {
        self.observation.clear();
        if self.refused {
            return Err(ProviderError::AuthenticationUnavailable);
        }
        let result = self.adapter().probe_with_limits(timeout, cancel);
        self.observation.probe(&result);
        let mut caps = result?;
        caps.roles.retain(|role| self.entry.roles.contains(role));
        Ok(caps)
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        self.require(request.role)?;
        self.adapter().prepare(request)
    }

    fn prepare_model(
        &self,
        request: &Request<'_>,
        selection: &ModelSelection,
        preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        self.require(request.role)?;
        self.adapter().prepare_model(request, selection, preflight)
    }

    fn prepare_probed(
        &self,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
        preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        self.require(request.role)?;
        self.adapter().prepare_probed(request, selection, preflight)
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        let decoded = self.adapter_mut().decode(line)?;
        self.observation
            .observe(self.entry.adapter, line, decoded.as_ref());
        Ok(decoded)
    }
}
