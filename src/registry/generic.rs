//! Operator-defined CLIs. Never interpret a command line or interpolate prompt text.
mod events;
mod isolation;

use std::cell::Cell;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::Entry;
use crate::gate_environment::{GateEnvironment, unsafe_key};
use crate::model_policy::{ModelSelection, Provider, safe_identifier};
use crate::provider::{
    Adapter, AttemptFiles, AuthStatus, Capabilities, Event, Features, Invocation, ProviderError,
    ProviderExecution, Request, Role, Support,
};
use crate::secret_scan::Scanner;
use crate::workflow::slots;
use events::{Decoder, Mapping};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Input {
    Stdin,
    File,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Output {
    JsonLines,
    Final,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Isolation {
    Unknown,
    Container,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    implement: Option<Vec<String>>,
    review: Option<Vec<String>>,
}

impl Arguments {
    fn get(&self, role: Role) -> Option<&[String]> {
        match role {
            Role::Implement => self.implement.as_deref(),
            Role::Review => self.review.as_deref(),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    version_args: Vec<String>,
    versions: Vec<String>,
    arguments: Arguments,
    input: Input,
    output: Output,
    events: Option<Mapping>,
    environment: GateEnvironment,
    models: Vec<String>,
    isolation: Isolation,
    endpoint: Option<String>,
    min_free_memory_bytes: Option<u64>,
    #[serde(skip)]
    state: Option<PathBuf>,
    #[serde(skip)]
    verified: Option<String>,
}

fn loopback(url: &str) -> bool {
    let Some(address) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    address.parse::<std::net::SocketAddr>().is_ok_and(|addr| {
        addr.ip().is_loopback() && addr.port() != 0 && addr.to_string() == address
    })
}

fn literal(text: &str) -> bool {
    !text.contains(['{', '}'])
        && !text.chars().any(char::is_control)
        && Scanner::default().check("provider argument", text).is_ok()
}

impl Definition {
    fn valid_arguments(&self, role: Role, args: &[String]) -> bool {
        let count = |key: &str| args.iter().filter(|arg| *arg == key).count();
        count("{model}") == 1
            && count("{prompt_file}") == usize::from(self.input == Input::File)
            && count("{endpoint}") == usize::from(self.endpoint.is_some())
            && args.iter().all(|arg| match arg.as_str() {
                "{model}" | "{prompt_file}" | "{endpoint}" => true,
                "{review_schema}" => role == Role::Review,
                _ => literal(arg),
            })
    }

    pub(super) fn valid(&self, entry: &Entry) -> bool {
        let identifiers = |names: &[String]| {
            !names.is_empty()
                && names
                    .iter()
                    .all(|s| s != "unknown" && safe_identifier(s).is_some())
        };
        let Some(path) = entry.executable.as_deref().map(Path::new) else {
            return false;
        };
        !entry.roles.is_empty()
            && entry.roles.len() <= 2
            && entry.roles.windows(2).all(|pair| pair[0] != pair[1])
            && path.components().all(|part| {
                matches!(part, Component::Normal(_) | Component::RootDir)
                    && part.as_os_str() != ".git"
            })
            && (self.isolation != Isolation::Container || !path.starts_with("/work"))
            && !matches!(
                path.file_name().and_then(std::ffi::OsStr::to_str),
                Some("sh" | "bash" | "dash" | "zsh" | "ksh" | "fish" | "env")
            )
            && !self.version_args.is_empty()
            && self.version_args.iter().all(|s| literal(s))
            && identifiers(&self.versions)
            && identifiers(&self.models)
            && entry.model.as_ref().is_none_or(|s| self.models.contains(s))
            && [Role::Implement, Role::Review].into_iter().all(|role| {
                let args = self.arguments.get(role);
                entry.roles.contains(&role) == args.is_some()
                    && args.is_none_or(|a| self.valid_arguments(role, a))
            })
            && self.environment.valid()
            && self.environment.names().iter().all(|key| {
                !unsafe_key(key)
                    && ![
                        "AUTH",
                        "KEY",
                        "COOKIE",
                        "PASS",
                        "BEARER",
                        "PROXY",
                        "SESSION",
                        "LD_",
                        "DYLD_",
                        "BASH_ENV",
                        "NODE_OPTIONS",
                    ]
                    .iter()
                    .any(|bad| key.to_ascii_uppercase().contains(bad))
            })
            && (self.output == Output::JsonLines) == self.events.is_some()
            && self.events.as_ref().is_none_or(Mapping::valid)
            && self
                .endpoint
                .as_deref()
                .is_none_or(|url| loopback(url) && self.local())
            && self.min_free_memory_bytes != Some(0)
            && (self.isolation != Isolation::Container
                || (self.input == Input::Stdin && self.environment.names().is_empty()))
            && (entry.receipt.is_none() || self.isolation == Isolation::Container)
            && !crate::limits::needs_usage(&entry.limits)
    }

    pub(super) fn accepts(&self, selection: &ModelSelection) -> bool {
        self.models.contains(&selection.model)
            && self.versions.contains(&selection.accepted_tool_version)
            && selection.effort.is_none()
    }

    fn local(&self) -> bool {
        self.min_free_memory_bytes.is_some()
    }

    fn check_local(&self) -> Result<(), ProviderError> {
        if self.endpoint.as_deref().is_some_and(|url| !loopback(url)) {
            return Err(ProviderError::InvalidField("loopback endpoint"));
        }
        if let Some(minimum) = self.min_free_memory_bytes
            && slots::free_memory().is_none_or(|free| free < minimum)
        {
            return Err(ProviderError::InvalidField(
                "minimum free memory for local model",
            ));
        }
        Ok(())
    }
}

pub(super) struct Generic<'a> {
    pub(super) deny_tools: bool,
    entry: &'a Entry,
    config: &'a Definition,
    execution: ProviderExecution,
    decoder: Decoder,
    pending: Cell<Option<tempfile::NamedTempFile>>,
    review_dir: Cell<Option<tempfile::TempDir>>,
    role: Cell<Option<Role>>,
    required: crate::claude::Required,
}

impl<'a> Generic<'a> {
    pub(super) fn new(entry: &'a Entry, config: &'a Definition) -> Self {
        Self {
            entry,
            config,
            execution: ProviderExecution::Host,
            deny_tools: false,
            decoder: Decoder::default(),
            pending: Cell::default(),
            review_dir: Cell::default(),
            role: Cell::default(),
            required: crate::claude::Required::default(),
        }
    }

    pub(super) fn unknown(&self) -> u64 {
        self.decoder.unknown
    }

    fn command(&self) -> Result<Command, ProviderError> {
        let executable = self
            .entry
            .executable
            .as_deref()
            .ok_or(ProviderError::ProbeFailed("generic"))?;
        self.check_execution(Path::new(executable))?;
        let mut cmd = Command::new(executable);
        cmd.env_clear();
        for key in self.config.environment.names() {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        Ok(cmd)
    }
}

impl Adapter for Generic<'_> {
    fn provider(&self) -> Option<Provider> {
        Some(Provider::Generic)
    }
    fn provider_id(&self) -> &str {
        &self.entry.id
    }
    fn permission_profile(&self, _: bool) -> &'static str {
        match self.execution {
            ProviderExecution::Host => "unknown",
            ProviderExecution::Isolated(_) => "offline-container",
        }
    }
    fn local_model(&self) -> bool {
        self.config.local()
    }
    fn final_output(&self) -> bool {
        self.config.output == Output::Final
    }
    fn require_criteria(&mut self, enabled: bool) {
        self.required.criteria = enabled;
    }
    fn require_resolutions(&mut self, enabled: bool) {
        self.required.resolutions = enabled;
    }

    fn require_verdicts(&mut self, enabled: bool) {
        self.required.verdicts = enabled;
    }

    fn probe(&self) -> Result<Capabilities, ProviderError> {
        self.probe_with_limits(Duration::from_secs(30), &AtomicBool::new(false))
    }

    fn probe_with_limits(
        &self,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Capabilities, ProviderError> {
        let mut command = self.command()?;
        command.args(&self.config.version_args);
        if matches!(self.execution, ProviderExecution::Host) {
            command.current_dir("/");
        }
        let result =
            self.execution
                .probe(command, &[], Role::Review, "generic", timeout, cancel)?;
        let version = std::str::from_utf8(&result.stdout)
            .ok()
            .map(str::trim)
            .filter(|s| {
                result.status.success() && self.config.versions.iter().any(|v| v.as_str() == *s)
            })
            .ok_or(ProviderError::ProbeFailed("generic"))?;
        Ok(Capabilities {
            version: version.to_owned(),
            roles: self.entry.roles.clone(),
            authentication: AuthStatus::Unknown,
            features: Features {
                model_selection: Support::Supported,
                ..Features::default()
            },
        })
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        self.probe()?.require(request.role)?;
        self.prepare_probed(request, None, false)
    }

    fn prepare_model(
        &self,
        request: &Request<'_>,
        selection: &ModelSelection,
        preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        let caps = self.probe()?;
        caps.require(request.role)?;
        selection.check_version(&caps.version)?;
        self.prepare_probed(request, Some(selection), preflight)
    }

    fn prepare_probed(
        &self,
        request: &Request<'_>,
        selection: Option<&ModelSelection>,
        preflight: bool,
    ) -> Result<Invocation, ProviderError> {
        let args = self
            .config
            .arguments
            .get(request.role)
            .ok_or(ProviderError::UnsupportedRole(request.role))?;
        if selection.is_some_and(|s| s.provider != self.entry.id || !self.config.accepts(s)) {
            return Err(ProviderError::ModelSelection);
        }
        let model = selection
            .map(|s| &s.model)
            .or(self.entry.model.as_ref())
            .ok_or(ProviderError::ModelSelection)?;
        let mut cmd = self.command()?;
        let review_dir = (request.role == Role::Review)
            .then(tempfile::tempdir)
            .transpose()
            .map_err(private_file)?;
        cmd.current_dir(
            review_dir
                .as_ref()
                .map_or(request.checkout, tempfile::TempDir::path),
        );
        let mut file = None;
        for arg in args {
            match arg.as_str() {
                "{model}" => cmd.arg(model),
                "{endpoint}" => cmd.arg(
                    self.config
                        .endpoint
                        .as_deref()
                        .ok_or(ProviderError::InvalidField("endpoint"))?,
                ),
                "{review_schema}" => cmd.arg(crate::claude::review_schema(
                    self.required.criteria,
                    self.required.resolutions,
                    self.required.verdicts,
                )?),
                "{prompt_file}" => {
                    let mut prompt = tempfile::NamedTempFile::new().map_err(private_file)?;
                    if !crate::extensions::operator_file(prompt.path()) {
                        return Err(ProviderError::InvalidField("private prompt file"));
                    }
                    prompt
                        .write_all(request.prompt.as_bytes())
                        .map_err(private_file)?;
                    cmd.arg(prompt.path());
                    file = Some(prompt);
                    &mut cmd
                }
                _ => cmd.arg(arg),
            };
        }
        let stdin = if file.is_some() {
            Vec::new()
        } else {
            request.prompt.as_bytes().to_vec()
        };
        self.review_dir.set(review_dir);
        self.pending.set(file);
        self.role.set(Some(request.role));
        let access = if preflight {
            Role::Review
        } else {
            request.role
        };
        Ok(Invocation {
            command: self.execution.command(cmd, access)?,
            stdin,
        })
    }

    fn begin_call(&mut self) -> Result<AttemptFiles, ProviderError> {
        let prompt = self.pending.take();
        let review_dir = self.review_dir.take();
        self.decoder = Decoder::default();
        let lock = if self.local_model() {
            Some(slots::lock_model(self.config.state.as_deref())?)
        } else {
            None
        };
        self.check_execution(Path::new(
            self.entry
                .executable
                .as_deref()
                .ok_or(ProviderError::ProbeFailed("generic"))?,
        ))?;
        self.config.check_local()?;
        Ok(AttemptFiles {
            _prompt: prompt,
            _review_dir: review_dir,
            _lock: lock,
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        let event = match &self.config.events {
            Some(mapping) => mapping.decode(&mut self.decoder, line, self.deny_tools)?,
            None => Some(Event::Completed {
                output: line.to_owned(),
                usage: None,
            }),
        };
        if let Some(Event::Completed { output, .. }) = &event {
            if output.trim().is_empty() {
                return Err(ProviderError::InvalidField("output"));
            }
            if self.role.get() == Some(Role::Review) && !self.required.verdicts {
                let review: crate::review::ReviewOutput = serde_json::from_str(output)
                    .map_err(|_| ProviderError::InvalidField("review"))?;
                if review.verdicts.is_some()
                    || review.criteria.is_some() != self.required.criteria
                    || review.resolutions.is_some() != self.required.resolutions
                {
                    return Err(ProviderError::InvalidField("review fields"));
                }
            }
        }
        Ok(event)
    }
}

fn private_file(source: std::io::Error) -> ProviderError {
    ProviderError::Unavailable {
        name: "private prompt file",
        source,
    }
}

#[test]
fn completion_clears_a_nonterminal_limit() -> anyhow::Result<()> {
    use crate::outage::Outage;

    let entry: Entry = serde_json::from_str(include_str!("../../docs/opencode.json"))?;
    let mut adapter = entry.install(&crate::spaces::Account::default());
    // The generic JSON mapping only emits terminal limits.
    let notice = Event::RateLimited {
        at_least: 0,
        usage: None,
        terminal: false,
    };
    adapter
        .observation
        .observe(Provider::Generic, "", Some(&notice));
    assert_eq!(
        adapter.outage(),
        Some(Outage::RateLimited { resets_at: None })
    );
    adapter.decode(r#"{"type":"text","part":{"text":"ok"}}"#)?;
    adapter.decode(r#"{"type":"step_finish","part":{"reason":"stop"}}"#)?;
    assert_eq!(adapter.outage(), None);
    Ok(())
}
