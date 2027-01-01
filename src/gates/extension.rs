//! Translate a validated reply into runner-owned evidence.
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{Gate, GateError, GateFailure, GateRecord, Operation, Revision, verify_revision};
use crate::{
    extensions::program::{Finding, Kind, Problem, Program, Status, Task},
    registry::Registry,
    supervisor::ExecutionError,
};

#[derive(Deserialize, Serialize)]
pub struct Receipt {
    name: String,
    sha256: String,
    interface: u32,
    findings: Vec<Finding>,
}

impl Gate {
    pub(crate) fn is_extension(&self) -> bool {
        matches!(self.operation, Operation::Extension(_))
    }

    /// Bind an extension gate before dispatch. Other gates need no registration.
    ///
    /// # Errors
    /// Refuses a missing registration or a program for a different purpose.
    pub fn bind_extension(&mut self, registry: &Registry) -> Result<(), GateError> {
        if let Operation::Extension(reference) = &mut self.operation
            && !reference.bind(registry, Kind::Gate)
        {
            return Err(GateError::Extension);
        }
        Ok(())
    }

    pub(crate) fn program(&self) -> Option<&Program> {
        match &self.operation {
            Operation::Extension(reference) => reference.bound.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn matches_extension(&self, record: &GateRecord) -> bool {
        if !self.is_extension() {
            return record.extension.is_none();
        }
        self.program()
            .zip(record.extension.as_ref())
            .is_some_and(|(program, receipt)| {
                receipt.name == program.name
                    && receipt.sha256 == program.sha256
                    && receipt.interface == program.interface
                    && program.pinned()
            })
    }

    pub(super) fn run_extension(
        &self,
        root: &Path,
        revision: &Revision,
        environment: &str,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<GateRecord, GateError> {
        self.validate_definition()?;
        let program = self.program().ok_or(GateError::Extension)?;
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let started = millis(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        );
        let clock = Instant::now();
        let mut receipt = Receipt {
            name: program.name.clone(),
            sha256: program.sha256.clone(),
            interface: program.interface,
            findings: Vec::new(),
        };
        let (mut failure, mut message) =
            match program.run(Task::Gate(root, revision), timeout, cancel) {
                Ok(reply) => {
                    receipt.findings = reply.findings;
                    match reply.status {
                        Status::Passed => (None, "Extension passed.".into()),
                        Status::Failed => {
                            (Some(GateFailure::Extension), "Extension failed.".into())
                        }
                        Status::Unavailable => (
                            Some(GateFailure::Execution),
                            "Extension unavailable.".into(),
                        ),
                    }
                }
                Err(Problem::Process(error @ ExecutionError::Cleanup { .. })) => {
                    return Err(error.into());
                }
                Err(Problem::Process(error)) => (
                    Some(GateFailure::from(&error)),
                    "Extension process failed.".into(),
                ),
                Err(error) => (Some(GateFailure::InvalidReport), error.to_string()),
            };
        if failure != Some(GateFailure::Cancelled) {
            match verify_revision(root, revision) {
                Err(GateError::StaleRevision) => {
                    failure = Some(GateFailure::StaleRevision);
                    "The tested revision changed.".clone_into(&mut message);
                }
                result => result?,
            }
        }
        let mut record = GateRecord::built_in(
            self.name(),
            revision,
            environment,
            started,
            millis(clock.elapsed()),
            failure,
            message,
        );
        record.extension = Some(Box::new(receipt));
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::Registrations;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn resume_requires_both_the_approved_and_installed_digest() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let config = dir.path().join("factory.json");
        let file = dir.path().join("fixture");
        let script = b"#!/bin/sh\nexit 1\n";
        let pin = crate::workflow::digest(script);
        fs::write(&config, "{}")?;
        fs::write(&file, script)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700))?;
        let mut registry = Registry::default();
        let registrations: Registrations = serde_json::from_value(json!({"programs":[{
            "name":"fixture","command":file,"sha256":pin,"interface":1,"kind":"gate",
            "permissions":["checkout"],"timeout_ms":500,"output_bytes":1024
        }]}))?;
        registrations.bind(&config, &mut registry)?;
        let mut gate: Gate = serde_json::from_value(json!({
            "name":"lint","operation":{"kind":"extension","name":"fixture"},"reuse_on_resume":true
        }))?;
        gate.bind_extension(&registry)?;
        assert!(gate.reusable());
        let mut record = GateRecord::built_in(
            "lint",
            &"a".repeat(40).try_into()?,
            "local",
            0,
            0,
            None,
            String::new(),
        );
        assert!(!gate.matches_extension(&record));
        record.extension = Some(Box::new(Receipt {
            name: "fixture".into(),
            sha256: pin,
            interface: 1,
            findings: Vec::new(),
        }));
        assert!(gate.matches_extension(&record));
        fs::write(&file, b"changed")?;
        assert!(!gate.matches_extension(&record));
        fs::write(&file, script)?;
        record.extension.as_mut().unwrap().sha256 = "0".repeat(64);
        assert!(!gate.matches_extension(&record));
        Ok(())
    }
}
