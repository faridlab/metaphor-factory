use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use super::{Kind, Program};
use crate::{
    gate_diagnostics::Redactor,
    handoff::Revision,
    provider::Invocation,
    secret_scan::{Scanner, sensitive_path},
    supervisor::{self, Capture, ExecutionError},
};

#[derive(Debug, Error)]
pub(crate) enum Problem {
    #[error("extension executable unavailable or digest changed")]
    Digest,
    #[error("unsupported extension interface (expected version 1)")]
    Version,
    #[error("extension requested permissions outside its grant")]
    Permission,
    #[error("invalid extension response")]
    Invalid,
    #[error("extension failed to reject an unsupported interface or empty input")]
    Probe,
    #[error("extension failed its synthetic run")]
    Test,
    #[error("extension exited unsuccessfully")]
    Exit,
    #[error("could not prepare private extension input")]
    Input,
    #[error("extension process failed: {0}")]
    Process(#[from] ExecutionError),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    #[serde(rename = "interface")]
    _interface: u32,
    name: String,
    kind: Kind,
    interfaces: Vec<u32>,
    permissions: Vec<String>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Passed,
    Failed,
    Unavailable,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finding {
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<u32>,
}

impl Finding {
    fn sanitize(&mut self, redactor: &Redactor) -> Result<(), Problem> {
        if self.text.trim().is_empty()
            || self.text.len() > 256
            || self.text.chars().any(char::is_control)
            || self.line == Some(0)
            || (self.line.is_some() && self.path.is_none())
            || self.path.as_ref().is_some_and(|path| {
                path.len() > 256
                    || path.contains(['\\', ':'])
                    || path.split('/').any(|s| matches!(s, "" | "." | ".."))
                    || sensitive_path(Path::new(path))
                    || redactor.text(path) != *path
            })
        {
            return Err(Problem::Invalid);
        }
        if redactor.text(&self.text) != self.text
            || Scanner::default()
                .check("extension finding", &self.text)
                .is_err()
        {
            "[redacted]".clone_into(&mut self.text);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reply {
    #[serde(rename = "interface")]
    _interface: u32,
    pub(crate) status: Status,
    pub(crate) findings: Vec<Finding>,
}

#[derive(Clone, Copy)]
pub(crate) enum Task<'a> {
    Gate(&'a Path, &'a Revision),
    Notification(&'a str),
    Check,
}

struct Session<'a> {
    program: &'a Program,
    deadline: Instant,
    cancel: &'a AtomicBool,
}

fn private_dir() -> Result<tempfile::TempDir, Problem> {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|_| Problem::Input)
}

impl Session<'_> {
    fn exchange(
        &self,
        cwd: &Path,
        permissions: &[String],
        stdin: Vec<u8>,
    ) -> Result<Capture, Problem> {
        let program = self.program;
        let mut command = Command::new(&program.command);
        command
            .current_dir(cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin");
        for key in permissions.iter().filter_map(|p| p.strip_prefix("env:")) {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        if !program.pinned() {
            return Err(Problem::Digest);
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ExecutionError::TimedOut.into());
        }
        Ok(supervisor::exchange(
            Invocation { command, stdin },
            remaining,
            self.cancel,
            program.output_bytes,
        )?)
    }

    fn request<T: serde::de::DeserializeOwned>(
        &self,
        cwd: &Path,
        permissions: &[String],
        input: &Value,
    ) -> Result<T, Problem> {
        let capture = self.exchange(cwd, permissions, input.to_string().into_bytes())?;
        if !capture.status.success() {
            return Err(Problem::Exit);
        }
        // Serde also accepts positional arrays for structs. Require objects,
        // then decode the original bytes so duplicate fields are rejected.
        let shape: Value = serde_json::from_slice(&capture.stdout).map_err(|_| Problem::Invalid)?;
        if shape["interface"] != 1 {
            return Err(Problem::Version);
        }
        if ["kind", "status"]
            .iter()
            .any(|field| shape.get(*field).is_some_and(|v| !v.is_string()))
            || shape["findings"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| !item.is_object()))
        {
            return Err(Problem::Invalid);
        }
        serde_json::from_slice(&capture.stdout).map_err(|_| Problem::Invalid)
    }

    fn describe(&self) -> Result<Vec<String>, Problem> {
        let dir = private_dir()?;
        let info: Description =
            self.request(dir.path(), &[], &json!({"interface":1,"method":"describe"}))?;
        if !info.interfaces.contains(&1) {
            return Err(Problem::Version);
        }
        if info.name != self.program.name || info.kind != self.program.kind {
            return Err(Problem::Invalid);
        }
        let mut seen = std::collections::BTreeSet::new();
        if !info
            .permissions
            .iter()
            .all(|p| self.program.permissions.contains(p) && seen.insert(p))
        {
            return Err(Problem::Permission);
        }
        Ok(info.permissions)
    }

    fn execute(&self, task: Task<'_>) -> Result<Reply, Problem> {
        if self.program.interface != 1 {
            return Err(Problem::Version);
        }
        let permissions = self.describe()?;
        let cwd = private_dir()?;
        let output = permissions
            .iter()
            .any(|p| p == "output")
            .then(private_dir)
            .transpose()?;
        let mut input = json!({"interface":1,"method":"run","check":matches!(task,Task::Check)});
        if let Some(folder) = &output {
            input["output"] = json!(folder.path());
        }
        let checkout = permissions.iter().any(|p| p == "checkout");
        match task {
            Task::Gate(source, tested) => {
                input["revision"] = json!(tested);
                if checkout
                    && crate::workflow::copy_revision(source, tested, cwd.path(), self.cancel)
                        .is_err()
                {
                    supervisor::check_cancel(self.cancel)?;
                    return Err(Problem::Input);
                }
            }
            Task::Notification(message) => input["message"] = json!(message),
            Task::Check if self.program.kind == Kind::Notification => {
                input["message"] = json!("Factory notification test.");
            }
            Task::Check => {
                input["revision"] = json!("0".repeat(40));
                if checkout {
                    fs::write(cwd.path().join("index.html"), "<p>Ready</p>")
                        .map_err(|_| Problem::Input)?;
                    fs::write(
                        cwd.path().join("composer.json"),
                        r#"{"name":"example/fixture","description":"Fixture"}"#,
                    )
                    .map_err(|_| Problem::Input)?;
                }
            }
        }
        let mut reply: Reply = self.request(cwd.path(), &permissions, &input)?;
        if reply.findings.len() > 16 {
            return Err(Problem::Invalid);
        }
        let redactor = Redactor::for_process();
        for finding in &mut reply.findings {
            finding.sanitize(&redactor)?;
        }
        Ok(reply)
    }
}

impl Program {
    pub(crate) fn run(
        &self,
        task: Task<'_>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Reply, Problem> {
        let deadline = Instant::now() + timeout.min(Duration::from_millis(self.timeout_ms));
        Session {
            program: self,
            deadline,
            cancel,
        }
        .execute(task)
    }

    pub(super) fn check(&self) -> Result<(), Problem> {
        let cancel = AtomicBool::new(false);
        let timeout = Duration::from_millis(self.timeout_ms);
        if self.run(Task::Check, timeout, &cancel)?.status != Status::Passed {
            return Err(Problem::Test);
        }
        for stdin in [
            br#"{"interface":0,"method":"describe"}"#.to_vec(),
            Vec::new(),
        ] {
            let cwd = private_dir()?;
            let session = Session {
                program: self,
                deadline: Instant::now() + timeout,
                cancel: &cancel,
            };
            let result = session.exchange(cwd.path(), &[], stdin)?;
            if result.status.code() != Some(2) || !result.stdout.is_empty() {
                return Err(Problem::Probe);
            }
        }
        Ok(())
    }
}
