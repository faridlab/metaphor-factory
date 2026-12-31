//! Run approved checks and preserve revision-bound evidence without copying raw output.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    gate_environment::GateEnvironment,
    git::{self, GitError},
    handoff::{Evidence, EvidenceSource, GateOutcome, Revision},
    supervisor::{self, ExecutionError},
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

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    name: String,
    operation: Operation,
    #[serde(default)]
    environment_variables: GateEnvironment,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum OrcargoOutcome {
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
pub struct GateRecord {
    pub name: String,
    pub revision: Revision,
    pub environment: String,
    pub outcome: GateOutcome,
    pub exit_code: Option<i32>,
    orcargo: Option<OrcargoOutcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    environment_variables: Vec<String>,
}

impl GateRecord {
    pub(crate) fn completion(
        revision: Revision,
        environment: &str,
        outcome: GateOutcome,
        exit_code: Option<i32>,
        environment_variables: Vec<String>,
    ) -> Self {
        Self {
            name: "Metaphor completion".to_owned(),
            revision,
            environment: environment.to_owned(),
            outcome,
            exit_code,
            orcargo: None,
            environment_variables,
        }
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
    #[error("gate, executable, and environment must be explicitly named")]
    MissingName,
    #[error("quality gate contains an invalid executable or argument")]
    InvalidCommand,
    #[error("gate environment variables must be distinct shell variable names")]
    EnvironmentVariables,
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
}

impl Gate {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn step_kind(&self) -> crate::plan::StepKind {
        use crate::plan::StepKind;

        match self.operation {
            Operation::Native { .. } => StepKind::NativeGate,
            Operation::Orcargo { .. } => StepKind::OrcargoGate,
        }
    }

    pub(crate) fn environment_variables(&self) -> &GateEnvironment {
        &self.environment_variables
    }

    pub(crate) fn validate_definition(&self) -> Result<(), GateError> {
        if self.name.trim().is_empty() || self.name.chars().any(char::is_control) {
            return Err(GateError::MissingName);
        }
        if !self.environment_variables.valid() {
            return Err(GateError::EnvironmentVariables);
        }
        match &self.operation {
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
        if self.name.trim().is_empty() || environment.trim().is_empty() {
            return Err(GateError::MissingName);
        }
        verify_revision(root, revision)?;
        let mut command = self.command(root)?;
        let environment_variables = self.environment_variables.apply(&mut command);
        let captured = supervisor::capture(command, timeout, cancel)?;
        verify_revision(root, revision)?;
        let exit_code = captured.status.code();
        let (outcome, orcargo) = match &self.operation {
            Operation::Native { .. } => (
                if captured.status.success() {
                    GateOutcome::Passed
                } else {
                    GateOutcome::Failed
                },
                None,
            ),
            Operation::Orcargo {
                command,
                target,
                required,
                ..
            } => orcargo_result(exit_code, &captured.stdout, *command, target, required),
        };
        Ok(GateRecord {
            name: self.name.clone(),
            revision: revision.clone(),
            environment: environment.to_owned(),
            outcome,
            exit_code,
            orcargo,
            environment_variables,
        })
    }

    fn command(&self, root: &Path) -> Result<Command, GateError> {
        let mut command = match &self.operation {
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
    let status = git::output(
        root,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    if head.trim() != revision.as_str() || !status.is_empty() {
        return Err(GateError::StaleRevision);
    }
    Ok(())
}

#[cfg(test)]
#[path = "gates_tests.rs"]
mod tests;
