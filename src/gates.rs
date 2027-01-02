//! Run approved checks and preserve revision-bound evidence without copying raw output.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod ci;
pub mod extension;
pub mod morse;

use crate::{
    gate_diagnostics::{GateCheck, Output, Redactor, StdoutKind},
    gate_environment::{GateEnvironment, forbidden_sensitive_name, valid_name},
    git::{self, GitError},
    handoff::{Evidence, EvidenceSource, GateOutcome, Revision},
    isolation::{GateLimits, IsolationError, MountAccess, Worker},
    secret_scan::{ScanError, Scanner},
    supervisor::ExecutionError,
};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrcargoCommand {
    Check,
    Status,
}

impl OrcargoCommand {
    fn name(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Status => "status",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Ci(ci::Policy),
    Extension(crate::extensions::program::Reference),
    Morse(morse::Policy),
    Native {
        program: String,
        args: Vec<String>,
    },
    Orcargo {
        command: OrcargoCommand,
        config: PathBuf,
        target: String,
        #[serde(default)]
        required: Vec<String>,
    },
}

impl Operation {
    pub(crate) fn cargo_test(&self) -> bool {
        matches!(self, Self::Native {program,args}
            if Path::new(program).file_name().is_some_and(|p| p == "cargo")
            && args.first().is_some_and(|a|a == "test"))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    #[serde(skip)]
    pub(crate) rebuilding: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) inputs: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) reuse: Vec<crate::workflow::affected::Probe>,
    name: String,
    pub(crate) operation: Operation,
    pub(crate) baseline: Option<Baseline>,
    #[serde(default)]
    reuse_on_resume: bool,
    #[serde(default)]
    environment_variables: GateEnvironment,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allow_sensitive: Vec<String>,
    #[serde(default)]
    resources: Vec<String>,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Baseline {
    Observe,
    MustPass,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum OrcargoOutcome {
    Ok,
    Unknown,
    Warn,
    Fail,
}

#[derive(Deserialize)]
struct Report {
    format: u32,
    command: String,
    environment: String,
    outcome: OrcargoOutcome,
    findings: Vec<Finding>,
    #[serde(default)]
    services: Vec<Service>,
}

#[derive(Deserialize)]
struct Finding {
    label: String,
    outcome: OrcargoOutcome,
}

#[derive(Deserialize)]
struct Service {
    service: String,
    outcome: OrcargoOutcome,
}

#[derive(Deserialize, Serialize)]
pub struct Skipped {
    pub reason: String,
    pub files: Vec<PathBuf>,
}

#[derive(Deserialize, Serialize)]
pub struct GateRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Skipped>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_from: Option<PathBuf>,
    pub name: String,
    pub revision: Revision,
    pub environment: String,
    pub outcome: GateOutcome,
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<GateLimits>,
    orcargo: Option<OrcargoOutcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    environment_variables: Vec<String>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<GateDiagnostics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<BrowserEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<HiddenEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<Box<ci::Receipt>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<Box<extension::Receipt>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub morse: Option<Box<morse::Receipt>>,
    #[serde(skip)]
    log: String,
}

#[derive(Deserialize, Serialize)]
pub struct HiddenEvidence {
    pub scenarios: Vec<ScenarioResult>,
    pub details: PathBuf,
}

#[derive(Deserialize, Serialize)]
pub struct ScenarioResult {
    pub criterion: String,
    pub version: u32,
    pub passed: bool,
}

#[derive(Deserialize, Serialize)]
pub struct BrowserEvidence {
    pub screenshots: Vec<Screenshot>,
    pub limits: String,
    pub comparison: Option<String>,
    pub start: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
pub struct Screenshot {
    pub file: String,
    pub width: u32,
    pub page: String,
    pub sha256: String,
    pub difference_ratio: Option<f64>,
}

#[derive(Deserialize, Serialize)]
pub struct GateDiagnostics {
    version: u32,
    pub command: Vec<String>,
    pub started_at: u64,
    pub finished_at: u64,
    pub duration_ms: u64,
    pub failure_reason: Option<GateFailure>,
    pub output_artifact: Option<PathBuf>,
    pub output_truncated: bool,
    policy: Option<String>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GateFailure {
    ExitNonzero,
    MemoryLimit,
    OutputLimit,
    TimedOut,
    Cancelled,
    InvalidReport,
    Migration,
    Browser,
    Hidden,
    Ci,
    Extension,
    Morse,
    RequiredCheckMissing,
    StaleRevision,
    Execution,
}

impl From<&ExecutionError> for GateFailure {
    fn from(error: &ExecutionError) -> Self {
        match error {
            ExecutionError::Cancelled => Self::Cancelled,
            ExecutionError::TimedOut => Self::TimedOut,
            ExecutionError::OutputLimit => Self::OutputLimit,
            _ => Self::Execution,
        }
    }
}

impl GateRecord {
    pub(crate) fn built_in(
        name: &str,
        revision: &Revision,
        environment: &str,
        started_at: u64,
        duration_ms: u64,
        failure_reason: Option<GateFailure>,
        log: String,
    ) -> Self {
        Self {
            skipped: None,
            reused_from: None,
            name: name.into(),
            revision: revision.clone(),
            environment: environment.into(),
            outcome: match failure_reason {
                None => GateOutcome::Passed,
                Some(
                    GateFailure::Migration
                    | GateFailure::Browser
                    | GateFailure::Hidden
                    | GateFailure::Extension
                    | GateFailure::Ci
                    | GateFailure::Morse,
                ) => GateOutcome::Failed,
                Some(_) => GateOutcome::Unavailable,
            },
            exit_code: None,
            image_digest: None,
            limits: None,
            environment_variables: Vec::new(),
            orcargo: None,
            browser: None,
            hidden: None,
            ci: None,
            extension: None,
            morse: None,
            diagnostics: Some(GateDiagnostics {
                version: 2,
                command: vec![name.into()],
                started_at,
                finished_at: started_at.saturating_add(duration_ms),
                duration_ms,
                failure_reason,
                output_artifact: None,
                output_truncated: false,
                policy: None,
            }),
            log,
        }
    }

    pub(crate) fn from_check(
        name: String,
        revision: Revision,
        environment: &str,
        outcome: GateOutcome,
        orcargo: Option<OrcargoOutcome>,
        failure_reason: Option<GateFailure>,
        mut check: GateCheck<'_>,
    ) -> Result<Self, GateError> {
        let exit_code = check
            .status
            .as_ref()
            .ok()
            .and_then(std::process::ExitStatus::code);
        let (log, output_truncated) = check.diagnostics()?;
        Ok(Self {
            skipped: None,
            reused_from: None,
            name,
            revision,
            environment: environment.to_owned(),
            outcome,
            exit_code,
            image_digest: None,
            limits: None,
            environment_variables: Vec::new(),
            orcargo,
            browser: None,
            hidden: None,
            ci: None,
            extension: None,
            morse: None,
            diagnostics: Some(GateDiagnostics {
                version: 2,
                command: check.command,
                started_at: check.started_at,
                finished_at: check.finished_at,
                duration_ms: check.duration_ms,
                failure_reason,
                output_artifact: None,
                output_truncated,
                policy: None,
            }),
            log,
        })
    }

    pub(crate) fn with_environment_variables(mut self, names: Vec<String>) -> Self {
        self.environment_variables = names;
        self
    }

    pub(crate) fn bind_policy(&mut self, policy: &str) {
        if let Some(diagnostics) = &mut self.diagnostics {
            diagnostics.policy = Some(policy.to_owned());
        }
    }

    pub(crate) fn bound_to(&self, policy: &str) -> bool {
        self.diagnostics.as_ref().and_then(|d| d.policy.as_deref()) == Some(policy)
    }

    pub(crate) fn restore_log(&mut self, verified: String) {
        self.log = verified;
    }

    pub(crate) fn redacted_log(&self) -> &str {
        &self.log
    }

    pub(crate) fn hold_reason(self) -> String {
        if let Some(ci) = self.ci {
            format!("{} ({}): {}", self.name, ci.state(), self.log)
        } else if self.extension.is_some() {
            format!("{}: {}", self.name, self.log)
        } else {
            self.name
        }
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.diagnostics
            .as_ref()
            .and_then(|data| data.failure_reason)
            == Some(GateFailure::Cancelled)
    }

    /// Write the redacted log and receipt beside one another with private permissions.
    ///
    /// # Errors
    /// Returns an error if the files cannot be written or the receipt cannot be encoded.
    pub fn persist(&mut self, path: &Path) -> Result<(), GateError> {
        let directory = path.parent().ok_or(GateError::ArtifactPath)?;
        let mut log = None;
        if let Some(diagnostics) = &mut self.diagnostics {
            let stem = path.file_stem().ok_or(GateError::ArtifactPath)?;
            let prefix = format!("{}-", stem.to_string_lossy());
            let mut file = tempfile::Builder::new()
                .prefix(&prefix)
                .suffix(".log")
                .tempfile_in(directory)?;
            file.write_all(self.log.as_bytes())?;
            diagnostics.output_artifact = Some(
                file.path()
                    .file_name()
                    .map(PathBuf::from)
                    .ok_or(GateError::ArtifactPath)?,
            );
            log = Some(file);
        }
        let mut receipt = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(&mut receipt, &self)?;
        receipt.persist(path).map_err(|error| error.error)?;
        if let Some(mut file) = log {
            file.disable_cleanup(true);
        }
        Ok(())
    }

    #[must_use]
    pub fn evidence(&self, artifact: PathBuf) -> Evidence {
        Evidence {
            gate: self.name.clone(),
            revision: self.revision.clone(),
            environment: self.environment.clone(),
            outcome: self.outcome,
            source: EvidenceSource::Runner,
            artifact,
        }
    }
}

#[derive(Debug, Error)]
pub enum GateError {
    #[error(transparent)]
    Secret(#[from] ScanError),
    #[error(transparent)]
    Isolation(#[from] IsolationError),
    #[error("gate, executable, and environment must be explicitly named")]
    MissingName,
    #[error("quality gate contains an invalid executable or argument")]
    InvalidCommand,
    #[error(
        "ci requires github, an owner/repository, a workflow file under .github/workflows, a job, required_conclusion success and a lowercase workflow_sha256"
    )]
    CiPolicy,
    #[error("extension gate requires an approved gate program name and no environment overrides")]
    Extension,
    #[error(
        "Morse requires an approved test environment, local DIT settings and revision-bound scenario inputs"
    )]
    MorsePolicy,
    #[error("gate environment variables must be distinct shell variable names")]
    EnvironmentVariables,
    #[error("gate {gate:?} cannot allow sensitive variable {name:?} because {reason}")]
    SensitiveEnvironmentVariable {
        gate: String,
        name: String,
        reason: &'static str,
    },
    #[error("gate resources must be distinct resource names")]
    Resources,
    #[error("Orcargo configuration is unavailable: {}", .0.display())]
    MissingOrcargoConfig(PathBuf),
    #[error("Orcargo gate does not match the approved configuration and environment")]
    Target,
    #[error("the worktree does not match the clean tested revision")]
    StaleRevision,
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Execution(#[from] ExecutionError),
    #[error("invalid gate artifact path")]
    ArtifactPath,
    #[error("could not write gate artifact: {0}")]
    Artifact(#[from] io::Error),
    #[error("could not encode gate receipt: {0}")]
    Encode(#[from] serde_json::Error),
}

struct PreparedGate<'a> {
    command: Command,
    container: Option<(&'a Worker, String)>,
    environment_variables: Vec<String>,
}

pub(crate) struct PrivateResult {
    pub code: Option<i32>,
    pub stdout: Output<'static>,
    pub stderr: Output<'static>,
    pub failure: Option<GateFailure>,
}

impl Gate {
    pub(crate) fn scenario(program: &str) -> Self {
        Self::auxiliary("hidden", program, &[])
    }

    pub(crate) fn auxiliary(name: &str, program: &str, args: &[String]) -> Self {
        Self {
            inputs: Vec::new(),
            reuse: Vec::new(),
            name: name.into(),
            operation: Operation::Native {
                program: program.to_owned(),
                args: args.to_vec(),
            },
            baseline: None,
            reuse_on_resume: false,
            rebuilding: false,
            environment_variables: GateEnvironment::default(),
            allow_sensitive: Vec::new(),
            resources: Vec::new(),
        }
    }

    // The caller checks the original revision around the disposable copy.
    // Never convert these streams into a GateCheck or a public diagnostic.
    pub(crate) fn run_private(
        &self,
        root: &Path,
        stdin: &str,
        worker: Option<&Worker>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<PrivateResult, GateError> {
        let mut prepared = self.prepare(root, worker, None, &[])?;
        if prepared.container.is_none() {
            for key in [
                "HOME",
                "TMPDIR",
                "TMP",
                "TEMP",
                "XDG_CACHE_HOME",
                "XDG_RUNTIME_DIR",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
            ] {
                prepared.command.env(key, root);
            }
        }
        Self::capture_private(prepared, stdin.as_bytes().to_vec(), timeout, cancel)
    }

    pub(crate) fn run_probe(
        &self,
        root: &Path,
        stdin: Vec<u8>,
        worker: Option<&Worker>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<PrivateResult, GateError> {
        Self::capture_private(
            self.prepare(root, worker, None, &[])?,
            stdin,
            timeout,
            cancel,
        )
    }

    fn capture_private(
        prepared: PreparedGate<'_>,
        stdin: Vec<u8>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<PrivateResult, GateError> {
        let PreparedGate {
            command, container, ..
        } = prepared;
        let mut stdout = Output::private();
        let mut stderr = Output::private();
        let status = crate::supervisor::capture_gate(
            crate::provider::Invocation { command, stdin },
            timeout,
            cancel,
            &Redactor::for_process(),
            &mut stdout,
            &mut stderr,
        );
        let code = status
            .as_ref()
            .ok()
            .and_then(std::process::ExitStatus::code);
        let mut failure = status.as_ref().err().map(GateFailure::from);
        if let Some((worker, name)) = container {
            if status.is_err() {
                worker.finish()?;
            } else {
                match worker.oom_killed(&name) {
                    Ok(true) => failure = Some(GateFailure::MemoryLimit),
                    Ok(false) if !matches!(code, Some(125..=127)) => {}
                    _ => failure = Some(GateFailure::Execution),
                }
            }
        }
        if let Err(error @ ExecutionError::Cleanup { .. }) = status {
            return Err(error.into());
        }
        Ok(PrivateResult {
            code,
            stdout,
            stderr,
            failure,
        })
    }

    pub(crate) fn reusable(&self) -> bool {
        self.reuse_on_resume
            && (matches!(self.operation, Operation::Native { .. })
                || self
                    .program()
                    .is_some_and(crate::extensions::program::Program::reusable))
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn event_name(
        &self,
        result: Option<&Result<GateRecord, GateError>>,
    ) -> std::borrow::Cow<'_, str> {
        if let Some(Ok(record)) = result {
            if record.outcome == GateOutcome::Skipped {
                return format!("{} (skipped)", self.name).into();
            }
            if record.reused_from.is_some() {
                return format!("{} (reused)", self.name).into();
            }
        }
        if !matches!(self.operation, Operation::Ci(_)) {
            return self.name().into();
        }
        let state = match result {
            None => "waiting",
            Some(Ok(record)) => record.ci.as_ref().map_or("unavailable", |ci| ci.state()),
            Some(Err(_)) => "unavailable",
        };
        format!("{} ({state})", self.name).into()
    }

    pub(crate) fn repairable(&self, record: &GateRecord, isolated: bool) -> bool {
        self.failed_test(record, isolated) && self.verify_worker().is_ok()
    }

    pub(crate) fn failed_test(&self, record: &GateRecord, isolated: bool) -> bool {
        // Container engines reserve these exits for a failure to start the check.
        if isolated && matches!(record.exit_code, Some(125..=127)) {
            return false;
        }
        matches!(self.operation, Operation::Native { .. })
            && record.outcome == GateOutcome::Failed
            && record.exit_code.is_some_and(|code| code != 0)
            && record
                .diagnostics
                .as_ref()
                .and_then(|data| data.failure_reason)
                == Some(GateFailure::ExitNonzero)
    }

    pub(crate) fn definition_paths(&self) -> Vec<&Path> {
        match &self.operation {
            Operation::Extension(_) | Operation::Morse(_) => Vec::new(),
            Operation::Ci(policy) => vec![Path::new(&policy.workflow)],
            Operation::Orcargo { config, .. } => vec![config],
            Operation::Native { program, args } => {
                let mut paths = vec![Path::new(program)];
                for pair in args.windows(2) {
                    if pair[0] == "--config" {
                        paths.push(Path::new(&pair[1]));
                    }
                }
                paths.extend(
                    args.iter()
                        .filter_map(|arg| arg.strip_prefix("--config=").map(Path::new)),
                );
                let executable = Path::new(program)
                    .file_name()
                    .and_then(|name| name.to_str());
                if matches!(
                    executable,
                    Some("sh" | "bash" | "zsh" | "python" | "python3" | "node" | "php" | "ruby")
                ) && !args
                    .iter()
                    .any(|arg| matches!(arg.as_str(), "-c" | "-e" | "-m"))
                    && let Some(script) = args.iter().find(|arg| !arg.starts_with('-'))
                {
                    paths.push(Path::new(script));
                }
                paths
            }
        }
    }

    pub(crate) fn step_kind(&self) -> crate::plan::StepKind {
        use crate::plan::StepKind;

        match self.operation {
            Operation::Extension(_) => StepKind::ExtensionGate,
            Operation::Ci(_) => StepKind::CiGate,
            Operation::Morse(_) => StepKind::MorseGate,
            Operation::Native { .. } => StepKind::NativeGate,
            Operation::Orcargo { .. } => StepKind::OrcargoGate,
        }
    }

    pub(crate) fn reserve_build(&mut self) {
        let Operation::Native { program, args } = &self.operation else {
            return;
        };
        let builds = std::iter::once(program).chain(args).any(|word| {
            word.split(|c: char| c.is_ascii_whitespace() || "'\";&|()".contains(c))
                .any(|part| {
                    matches!(
                        Path::new(part).file_name().and_then(|name| name.to_str()),
                        Some("cargo" | "rustc" | "cargo-gate" | "cargo-nextest" | "cargo-clippy")
                    )
                })
        });
        if builds && !self.resources.iter().any(|name| name == "rust-build") {
            self.resources.push("rust-build".into());
        }
    }

    pub(crate) fn resources(&self) -> &[String] {
        &self.resources
    }

    pub(crate) fn environment_variables(&self) -> &GateEnvironment {
        &self.environment_variables
    }

    pub(crate) fn allow_sensitive(&self) -> &[String] {
        &self.allow_sensitive
    }

    fn validate_sensitive(&self) -> Result<(), GateError> {
        let mut seen = std::collections::BTreeSet::new();
        for name in &self.allow_sensitive {
            let reason = if !valid_name(name) {
                "it is not a shell variable name"
            } else if !seen.insert(name) {
                "it appears more than once in allow_sensitive"
            } else if !self.environment_variables.names().contains(name) {
                "it is missing from environment_variables"
            } else if forbidden_sensitive_name(name) {
                "it is a reserved credential or configuration name"
            } else {
                continue;
            };
            return Err(GateError::SensitiveEnvironmentVariable {
                gate: self.name.clone(),
                name: name.clone(),
                reason,
            });
        }
        Ok(())
    }

    pub(crate) fn validate_definition(&self) -> Result<(), GateError> {
        if self.name.trim().is_empty() || self.name.chars().any(char::is_control) {
            return Err(GateError::MissingName);
        }
        let mut seen = std::collections::BTreeSet::new();
        if self
            .resources
            .iter()
            .any(|name| crate::model_policy::safe_identifier(name).is_none() || !seen.insert(name))
        {
            return Err(GateError::Resources);
        }
        self.validate_sensitive()?;
        if !self.environment_variables.valid() {
            return Err(GateError::EnvironmentVariables);
        }
        match &self.operation {
            Operation::Extension(reference) => {
                if !reference.valid() || !self.environment_variables.names().is_empty() {
                    return Err(GateError::Extension);
                }
            }
            Operation::Morse(policy) => {
                if self.baseline.is_some()
                    || self.reuse_on_resume
                    || !self.environment_variables.names().is_empty()
                {
                    return Err(GateError::MorsePolicy);
                }
                policy.validate()?;
            }
            Operation::Ci(policy) => {
                policy.validate()?;
                if !self.environment_variables.names().is_empty() {
                    return Err(GateError::EnvironmentVariables);
                }
            }
            Operation::Native { program, args } => {
                if program.trim().is_empty() {
                    return Err(GateError::MissingName);
                }
                if program.contains('\0') || args.iter().any(|arg| arg.contains('\0')) {
                    return Err(GateError::InvalidCommand);
                }
            }
            Operation::Orcargo { config, target, .. } => {
                if config.as_os_str().is_empty()
                    || target.trim().is_empty()
                    || target.chars().any(char::is_control)
                {
                    return Err(GateError::MissingName);
                }
            }
        }
        Ok(())
    }

    /// Verify that an Orcargo gate uses the configured environment and file.
    ///
    /// # Errors
    /// Returns an error if the declared Orcargo target is missing or differs from the selected target.
    pub fn verify_target(
        &self,
        root: &Path,
        approved: Option<(&Path, &str)>,
    ) -> Result<(), GateError> {
        if let Operation::Orcargo { config, target, .. } = &self.operation {
            let file = root.join(config);
            let actual = file
                .canonicalize()
                .map_err(|_| GateError::MissingOrcargoConfig(file))?;
            if !approved.is_some_and(|(file, name)| file == actual && name == target) {
                return Err(GateError::Target);
            }
        }
        Ok(())
    }

    /// Run the configured check, and verify that it tested the intended clean Git revision.
    ///
    /// # Errors
    /// Returns an error if a check cannot be started, its target is invalid, or its revision changes.
    pub fn run(
        &self,
        root: &Path,
        revision: &Revision,
        environment: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<GateRecord, GateError> {
        self.run_with_worker(
            root,
            revision,
            environment,
            timeout,
            cancel,
            (None, Scanner::default()),
        )
    }

    pub(crate) fn verify_worker(&self) -> Result<(), IsolationError> {
        if self.is_extension() {
            return Err(IsolationError::HostCheck(format!(
                "extension ({})",
                self.name
            )));
        }
        if matches!(self.operation, Operation::Morse(_)) {
            return Err(IsolationError::HostCheck(format!(
                "DIT Morse ({})",
                self.name
            )));
        }
        if matches!(self.operation, Operation::Ci(_)) {
            return Err(IsolationError::HostCheck(format!(
                "GitHub CLI ({})",
                self.name
            )));
        }
        if matches!(self.operation, Operation::Orcargo { .. }) {
            return Err(IsolationError::HostCheck(format!(
                "Orcargo ({})",
                self.name
            )));
        }
        if let Operation::Native { program, args } = &self.operation
            && let Some(tool) = Path::new(program)
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
            && blocked_tool(tool, args)
        {
            return Err(IsolationError::HostCheck(format!(
                "operator-only tool {tool} ({})",
                self.name
            )));
        }
        let names = self.environment_variables.names();
        if !names.is_empty() {
            return Err(IsolationError::HostCheck(format!(
                "environment variables {}",
                names.join(", ")
            )));
        }
        Ok(())
    }

    pub(crate) fn run_with_worker(
        &self,
        root: &Path,
        revision: &Revision,
        environment: &str,
        timeout: Duration,
        cancel: &AtomicBool,
        (worker, scanner): (Option<&Worker>, Scanner<'_>),
    ) -> Result<GateRecord, GateError> {
        self.run_in_slot(
            root,
            revision,
            environment,
            timeout,
            cancel,
            (worker, scanner, None),
        )
    }

    fn verify_checkout(&self, root: &Path, revision: &Revision) -> Result<(), GateError> {
        if !self.rebuilding {
            return verify_revision(root, revision);
        }
        let head = git::text(root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        if head.trim() != revision.as_str() {
            return Err(GateError::StaleRevision);
        }
        Ok(())
    }

    pub(crate) fn run_in_slot(
        &self,
        root: &Path,
        revision: &Revision,
        environment: &str,
        timeout: Duration,
        cancel: &AtomicBool,
        (worker, scanner, slot): (
            Option<&Worker>,
            Scanner<'_>,
            Option<&crate::workflow::slots::Slot>,
        ),
    ) -> Result<GateRecord, GateError> {
        if self.name.trim().is_empty() || environment.trim().is_empty() {
            return Err(GateError::MissingName);
        }
        scanner.check("gate name", &self.name)?;
        scanner.check("gate environment", environment)?;
        self.verify_checkout(root, revision)?;
        let stdout = match &self.operation {
            Operation::Extension(_) => {
                if worker.is_some() {
                    self.verify_worker()?;
                }
                return self.run_extension(root, revision, environment, timeout, cancel);
            }
            // Morse needs the workflow base as well as the tested revision.
            Operation::Morse(_) => return Err(GateError::MorsePolicy),
            Operation::Ci(policy) => {
                if worker.is_some() {
                    self.verify_worker()?;
                }
                policy.scan(scanner)?;
                return policy.run(self, root, revision, environment, timeout, cancel);
            }
            Operation::Native { .. } => StdoutKind::Diagnostic,
            Operation::Orcargo { .. } => StdoutKind::OrcargoReport,
        };
        self.validate_sensitive()?;
        let PreparedGate {
            command,
            container,
            environment_variables,
        } = self.prepare(root, worker, slot, &self.allow_sensitive)?;
        let check = self.capture_check(command, stdout, timeout, cancel, scanner)?;
        if let Err(error @ ExecutionError::Cleanup { .. }) = check.status {
            return Err(error.into());
        }
        let (mut outcome, orcargo, mut failure) = self.check_result(&check);
        if let Some((worker, name)) = container
            && failure != Some(GateFailure::Cancelled)
        {
            if check.status.is_err() {
                // Killing the client does not stop a gate from writing during baseline reset.
                worker.finish()?;
            } else {
                match worker.oom_killed(&name) {
                    Ok(true) => {
                        outcome = GateOutcome::Failed;
                        failure = Some(GateFailure::MemoryLimit);
                    }
                    Ok(false) => {}
                    Err(_) => {
                        outcome = GateOutcome::Unavailable;
                        failure = Some(GateFailure::Execution);
                    }
                }
            }
        }
        // Cancellation and memory kills can leave partial files. Neither can pass or trigger a repair.
        if !matches!(
            failure,
            Some(GateFailure::Cancelled | GateFailure::MemoryLimit)
        ) {
            match self.verify_checkout(root, revision) {
                Err(GateError::StaleRevision) => {
                    outcome = GateOutcome::Unavailable;
                    failure = Some(GateFailure::StaleRevision);
                }
                result => result?,
            }
        }
        let mut record = GateRecord::from_check(
            self.name.clone(),
            revision.clone(),
            environment,
            outcome,
            orcargo,
            failure,
            check,
        )?
        .with_environment_variables(environment_variables);
        if let Some(worker) = worker {
            record.image_digest = Some(worker.image_digest().to_owned());
            record.limits = Some(worker.limits());
        }
        Ok(record)
    }

    fn capture_check<'a>(
        &self,
        command: Command,
        stdout: StdoutKind,
        timeout: Duration,
        cancel: &AtomicBool,
        scanner: Scanner<'a>,
    ) -> Result<GateCheck<'a>, GateError> {
        for argument in std::iter::once(command.get_program()).chain(command.get_args()) {
            scanner.check("gate command", &argument.to_string_lossy())?;
        }
        Ok(GateCheck::run_with_sensitive(
            command,
            stdout,
            timeout,
            cancel,
            scanner,
            &self.allow_sensitive,
        ))
    }

    fn check_result(
        &self,
        check: &GateCheck<'_>,
    ) -> (GateOutcome, Option<OrcargoOutcome>, Option<GateFailure>) {
        match &check.status {
            Err(error) => (
                GateOutcome::Unavailable,
                None,
                Some(GateFailure::from(error)),
            ),
            Ok(status) => match &self.operation {
                Operation::Ci(_) | Operation::Extension(_) | Operation::Morse(_) => (
                    GateOutcome::Unavailable,
                    None,
                    Some(GateFailure::InvalidReport),
                ),
                Operation::Native { .. } if status.success() => (GateOutcome::Passed, None, None),
                Operation::Native { .. } => {
                    (GateOutcome::Failed, None, Some(GateFailure::ExitNonzero))
                }
                Operation::Orcargo {
                    command,
                    target,
                    required,
                    ..
                } => {
                    let (outcome, report) = orcargo_result(
                        status.code(),
                        check.stdout.complete(),
                        *command,
                        target,
                        required,
                    );
                    let failure = match outcome {
                        GateOutcome::Passed => None,
                        GateOutcome::Failed => Some(GateFailure::ExitNonzero),
                        GateOutcome::Unavailable if report.is_some() => {
                            Some(GateFailure::RequiredCheckMissing)
                        }
                        GateOutcome::Unavailable | GateOutcome::Skipped => {
                            Some(GateFailure::InvalidReport)
                        }
                    };
                    (outcome, report, failure)
                }
            },
        }
    }

    pub(crate) fn matches_environment(
        &self,
        root: &Path,
        slot: Option<&crate::workflow::slots::Slot>,
        record: &GateRecord,
    ) -> bool {
        if record.image_digest.is_some() {
            // Container gates receive no host variables.
            return record.environment_variables.is_empty();
        }
        self.prepare(root, None, slot, &self.allow_sensitive)
            .is_ok_and(|prepared| prepared.environment_variables == record.environment_variables)
    }

    fn prepare<'a>(
        &self,
        root: &Path,
        worker: Option<&'a Worker>,
        slot: Option<&crate::workflow::slots::Slot>,
        allow_sensitive: &[String],
    ) -> Result<PreparedGate<'a>, GateError> {
        let mut command = self.command(root)?;
        let container = worker
            .map(|worker| Worker::gate_name().map(|name| (worker, name)))
            .transpose()?;
        let environment_variables = if let Some((worker, name)) = &container {
            self.verify_worker()?;
            command = worker.command(&command, Some(root), MountAccess::Gate(name))?;
            Vec::new()
        } else {
            self.environment_variables
                .apply_host(&mut command, slot, allow_sensitive)
        };
        Ok(PreparedGate {
            command,
            container,
            environment_variables,
        })
    }

    fn command(&self, root: &Path) -> Result<Command, GateError> {
        let mut command = match &self.operation {
            Operation::Ci(_) | Operation::Extension(_) | Operation::Morse(_) => {
                return Err(GateError::InvalidCommand);
            }
            Operation::Native { program, args } => {
                if program.trim().is_empty() {
                    return Err(GateError::MissingName);
                }
                let mut command = Command::new(program);
                command.args(args);
                command
            }
            Operation::Orcargo {
                command,
                config,
                target,
                ..
            } => {
                if target.trim().is_empty() {
                    return Err(GateError::MissingName);
                }
                let path = root.join(config);
                if !path.is_file() {
                    return Err(GateError::MissingOrcargoConfig(path));
                }
                let mut child = Command::new("orcargo");
                child
                    .arg(command.name())
                    .arg("--json")
                    .arg("--file")
                    .arg(path)
                    .arg("--env")
                    .arg(target);
                child
            }
        };
        command.current_dir(root);
        Ok(command)
    }
}

// This is a second barrier for direct commands. The worker must remain confined
// even if a project invokes an equivalent operation using another executable.
fn blocked_tool(name: &str, args: &[String]) -> bool {
    match name {
        "docker" | "podman" | "psql" | "aws" | "gcloud" | "az" | "kubectl" => true,
        "git" => args.iter().any(|arg| arg == "push"),
        "rm" => args.iter().filter(|arg| arg.starts_with('-')).any(|arg| {
            arg == "--recursive" || (!arg.starts_with("--") && arg[1..].contains(['r', 'R']))
        }),
        _ => false,
    }
}

fn orcargo_result(
    exit: Option<i32>,
    stdout: &[u8],
    command: OrcargoCommand,
    target: &str,
    required: &[String],
) -> (GateOutcome, Option<OrcargoOutcome>) {
    if !matches!(exit, Some(0 | 1)) {
        return (GateOutcome::Unavailable, None);
    }
    let Ok(report) = serde_json::from_slice::<Report>(stdout) else {
        return (GateOutcome::Unavailable, None);
    };
    if report.format != 1 || report.command != command.name() || report.environment != target {
        return (GateOutcome::Unavailable, None);
    }
    let required_confirmed = if required.is_empty() {
        report.outcome == OrcargoOutcome::Ok
    } else {
        required.iter().all(|name| {
            let mut matching = report
                .findings
                .iter()
                .filter(|item| &item.label == name)
                .map(|item| item.outcome)
                .chain(
                    report
                        .services
                        .iter()
                        .filter(|item| &item.service == name)
                        .map(|item| item.outcome),
                );
            matching.next() == Some(OrcargoOutcome::Ok) && matching.next().is_none()
        })
    };
    let outcome = if exit == Some(1) || report.outcome == OrcargoOutcome::Fail {
        GateOutcome::Failed
    } else if required_confirmed {
        GateOutcome::Passed
    } else {
        GateOutcome::Unavailable
    };
    (outcome, Some(report.outcome))
}

pub(crate) fn verify_revision(root: &Path, revision: &Revision) -> Result<(), GateError> {
    let head = git::text(root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    if head.trim() != revision.as_str() || !git::is_clean(root, &[revision.as_str()])? {
        return Err(GateError::StaleRevision);
    }
    Ok(())
}

#[cfg(test)]
#[path = "gates_tests.rs"]
mod tests;
