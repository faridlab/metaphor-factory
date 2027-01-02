use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

use crate::workspace::WorkspaceConfig;

const VERSION: u32 = 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) version: u32,
    state_dir: PathBuf,
    // A per-call restriction supplied by the server, never by the file.
    #[cfg(unix)]
    #[serde(skip)]
    pub(crate) read_projects: Option<Vec<(String, String)>>,
    #[cfg(unix)]
    #[serde(skip)]
    pub(crate) source_path: PathBuf,
    #[cfg(unix)]
    pub(crate) approval: Option<metaphor_factory::presence::Settings>,
    #[cfg(unix)]
    #[serde(default)]
    allowed_git_filters: std::collections::BTreeSet<String>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) fault_sources: BTreeMap<String, metaphor_factory::faults::Source>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) preview: Option<metaphor_factory::preview::Settings>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) watch: Option<metaphor_factory::watch::Settings>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) notifications: Option<metaphor_factory::notify::Settings>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) watchdog: metaphor_factory::safety::Watchdog,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) providers: metaphor_factory::registry::Registry,
    #[cfg(unix)]
    #[serde(default)]
    extensions: metaphor_factory::extensions::Registrations,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) agents: Vec<metaphor_factory::agent::Import>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) workflows: Vec<metaphor_factory::workflow::definition::Import>,
    #[cfg(unix)]
    #[serde(default, alias = "limits")]
    pub(crate) provider_limits: metaphor_factory::limits::Limits,
    #[cfg(unix)]
    #[serde(skip)]
    pub(crate) limits_key: &'static str,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) workspace_rules: metaphor_factory::workspace_rules::Settings,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) workspace_limits: metaphor_factory::limits::WorkspaceLimits,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) limit_checks: metaphor_factory::limits::wait::Checks,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) health_limits: Vec<crate::health_cli::Limit>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) decision_limits: crate::queue_cli::DecisionLimits,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) overlap: metaphor_factory::overlap::Settings,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) decision_sources: BTreeMap<String, metaphor_factory::workflow::DecisionSource>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) resource_limits: metaphor_factory::workflow::ResourceLimits,
    #[cfg(unix)]
    pub(crate) retention_days: Option<u32>,
    #[cfg(unix)]
    pub(crate) history: Option<metaphor_factory::history::Retention>,
    #[cfg(unix)]
    #[serde(skip)]
    pub(crate) history_input: metaphor_factory::history::Configuration,
    #[cfg(unix)]
    pub(crate) weekly: Option<metaphor_factory::workflow::weekly::Settings>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) deployments: BTreeMap<String, metaphor_factory::workflow::weekly::deploy::Target>,
    #[cfg(unix)]
    #[serde(default)]
    pub(crate) releases: BTreeMap<String, metaphor_factory::workflow::weekly::release::Settings>,
    #[cfg(unix)]
    pub(crate) shared_dit: Option<metaphor_factory::shared_dit::SharedConfig>,
    #[cfg(unix)]
    pub(crate) unattended_worker: Option<metaphor_factory::isolation::WorkerConfig>,
    #[serde(default)]
    pub(crate) workspaces: BTreeMap<String, WorkspaceConfig>,
}

#[derive(Debug, Error)]
pub(crate) enum ConfigError {
    #[error("could not resolve the configuration path: {0}")]
    Resolve(#[source] std::io::Error),
    #[error("could not read configuration {}: {source}", .path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid configuration {}: {source}", .path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported configuration version {0}; expected {VERSION}")]
    Version(u32),
    #[cfg(unix)]
    #[error(
        "notifications require valid operator settings and configuration outside Git repositories"
    )]
    Notifications,
    #[cfg(unix)]
    #[error("invalid configuration for workspace_rules: {0}")]
    Rules(#[source] anyhow::Error),
    #[cfg(unix)]
    #[error("invalid CLI configuration: {0}")]
    Cli(#[source] anyhow::Error),
    #[cfg(unix)]
    #[error("invalid fault source or configuration inside Git")]
    FaultSource,
    #[cfg(unix)]
    #[error("invalid operator preview configuration: {0}")]
    Preview(#[source] anyhow::Error),
    #[cfg(unix)]
    #[error(transparent)]
    Extensions(#[from] metaphor_factory::agent::AgentError),
    #[error("state_dir must be a nonempty path")]
    EmptyStateDir,
    #[error("configuration file must have a parent directory")]
    MissingParent,
    #[cfg(unix)]
    #[error("health limits need unique project targets, a repair label and at least one measure")]
    HealthLimits,
}

impl Config {
    #[cfg(unix)]
    pub(crate) fn load_monitored(
        path: &Path,
        scope: &std::cell::OnceCell<metaphor_factory::safety::Scope>,
    ) -> Result<Self, ConfigError> {
        let config = Self::load(path)?;
        scope.get_or_init(|| config.monitor());
        Ok(config)
    }

    pub(crate) fn load(path: &Path) -> Result<Self, ConfigError> {
        let path = std::path::absolute(path).map_err(ConfigError::Resolve)?;
        let contents = fs::read(&path).map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;
        let mut config: Self =
            serde_json::from_slice(&contents).map_err(|source| ConfigError::Parse {
                path: path.clone(),
                source,
            })?;
        #[cfg(unix)]
        {
            config.source_path.clone_from(&path);
            config.history_input = metaphor_factory::history::Configuration::new(&path, &contents);
        }
        if config.version != VERSION {
            return Err(ConfigError::Version(config.version));
        }
        if config.state_dir.as_os_str().is_empty() {
            return Err(ConfigError::EmptyStateDir);
        }
        #[cfg(unix)]
        if config
            .fault_sources
            .iter()
            .any(|(name, source)| !source.valid(&path, name))
        {
            return Err(ConfigError::FaultSource);
        }
        #[cfg(unix)]
        config.validate_services(&path, &contents)?;
        #[cfg(unix)]
        if let Some(settings) = &config.notifications {
            use std::os::unix::fs::MetadataExt;
            let actual = path.canonicalize().map_err(ConfigError::Resolve)?;
            if !settings.valid()
                || actual.metadata().map_err(ConfigError::Resolve)?.nlink() != 1
                || actual
                    .ancestors()
                    .skip(1)
                    .any(|dir| dir.join(".git").try_exists().unwrap_or(true))
            {
                return Err(ConfigError::Notifications);
            }
        }
        #[cfg(unix)]
        {
            let mut seen = std::collections::BTreeSet::new();
            for rule in &config.health_limits {
                if rule.workspace.trim().is_empty()
                    || rule.project.trim().is_empty()
                    || rule.repair_label.trim().is_empty()
                    || rule.repair_label.chars().any(char::is_control)
                    || rule.limits.is_empty()
                    || !seen.insert((&rule.workspace, &rule.project))
                {
                    return Err(ConfigError::HealthLimits);
                }
            }
        }
        let parent = path.parent().ok_or(ConfigError::MissingParent)?;
        config.state_dir = parent.join(config.state_dir);
        #[cfg(unix)]
        if let Some(watch) = &mut config.watch {
            watch.bind_hotfixes(parent);
        }
        #[cfg(unix)]
        metaphor_factory::presence::configure(&mut config.approval, &path, &config.state_dir)
            .map_err(ConfigError::Cli)?;
        #[cfg(unix)]
        config
            .providers
            .bind_cli(&path, &config.state_dir, config.unattended_worker.as_ref())
            .map_err(ConfigError::Cli)?;
        #[cfg(unix)]
        std::mem::take(&mut config.extensions).bind(&path, &mut config.providers)?;
        #[cfg(unix)]
        if let Some(settings) = &mut config.notifications
            && !settings.bind_extension(&config.providers)
        {
            return Err(ConfigError::Notifications);
        }
        #[cfg(unix)]
        for workflow in &mut config.workflows {
            workflow.path = parent.join(&workflow.path);
        }
        #[cfg(unix)]
        for agent in &mut config.agents {
            agent.path = parent.join(&agent.path);
        }
        #[cfg(unix)]
        for source in config.decision_sources.values_mut() {
            source.root = parent.join(&source.root);
        }
        for workspace in config.workspaces.values_mut() {
            workspace.root = parent.join(&workspace.root);
        }
        Ok(config)
    }

    #[cfg(unix)]
    fn validate_services(&mut self, path: &Path, contents: &[u8]) -> Result<(), ConfigError> {
        #[derive(Deserialize)]
        struct Keys {
            limits: Option<serde::de::IgnoredAny>,
            workspace_rules: Option<serde::de::IgnoredAny>,
        }
        let keys = serde_json::from_slice::<Keys>(contents).ok();
        if keys
            .as_ref()
            .is_some_and(|keys| keys.workspace_rules.is_some())
        {
            metaphor_factory::workspace_rules::validate(&self.workspace_rules, path)
                .map_err(ConfigError::Rules)?;
        }
        self.limits_key = if keys.is_some_and(|keys| keys.limits.is_some()) {
            "limits"
        } else {
            "provider_limits"
        };
        for (name, target) in &mut self.deployments {
            target
                .configure_recovery(path, contents, name, self.watch.as_ref())
                .map_err(ConfigError::Cli)?;
        }
        if let Some(settings) = &self.preview {
            settings.validate(path).map_err(ConfigError::Preview)?;
        }
        if let Some(settings) = &self.watch {
            settings
                .validate(path, &self.deployments)
                .map_err(ConfigError::Cli)?;
        }
        Ok(())
    }

    pub(crate) fn audit(
        &self,
        store: &metaphor_factory::store::Store,
        id: metaphor_factory::run::RunId,
    ) -> Result<metaphor_factory::audit::RunAudit, metaphor_factory::store::StoreError> {
        store.audit_with_presence(
            id,
            #[cfg(unix)]
            self.approval.as_ref(),
        )
    }

    pub(crate) fn database_path(&self) -> PathBuf {
        self.state_dir.join("factory.sqlite3")
    }

    #[cfg(unix)]
    pub(crate) fn monitor(&self) -> metaphor_factory::safety::Scope {
        metaphor_factory::safety::enter(
            &self.state_dir,
            &self.watchdog,
            self.unattended_worker.as_ref(),
        )
        .with_git_filters(&self.allowed_git_filters)
    }

    #[cfg(unix)]
    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }
}

#[cfg(not(unix))]
impl Config {
    pub(crate) fn write_run_audit(
        &self,
        store: &metaphor_factory::store::Store,
        id: metaphor_factory::run::RunId,
        out: impl std::io::Write,
    ) -> anyhow::Result<()> {
        crate::write_json(out, &self.audit(store, id)?)
    }
}
