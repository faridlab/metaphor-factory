//! Bind the operator file separately from the repository policy.
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    Gate, GateError, GateIsolation, GateRecord, PolicyDocument, Revision, Round, WorkflowError,
};
use crate::gates::{Operation, morse::Run};

impl PolicyDocument {
    pub(super) fn validate_morse(&self) -> Result<(), WorkflowError> {
        for gate in &self.gates {
            if let Operation::Morse(policy) = &gate.operation {
                if self.is_report() || self.gate_isolation == GateIsolation::Container {
                    return Err(GateError::MorsePolicy.into());
                }
                for criterion in policy.criteria() {
                    if !self.review.require_criteria
                        || self
                            .review
                            .criterion_gates
                            .get(criterion)
                            .is_none_or(|names| !names.iter().any(|name| name == gate.name()))
                    {
                        return Err(WorkflowError::CriterionLink);
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn bind_morse(&mut self) -> Result<(), GateError> {
        for gate in &mut self.gates {
            if let Operation::Morse(policy) = &mut gate.operation {
                let file =
                    std::env::var_os("FACTORY_MORSE_CONFIG").ok_or(GateError::MorsePolicy)?;
                policy.bind(&PathBuf::from(file))?;
                if policy.needs_slot() && self.slot.is_none() {
                    return Err(GateError::MorsePolicy);
                }
            }
        }
        Ok(())
    }

    pub(super) fn morse_fingerprint(&self) -> Result<Option<&str>, GateError> {
        self.gates
            .iter()
            .find_map(|g| match &g.operation {
                Operation::Morse(policy) => Some(policy.fingerprint()),
                _ => None,
            })
            .transpose()
    }

    pub(super) fn check_required(
        &self,
        root: &Path,
        changes: &super::Changes,
        records: &[GateRecord],
    ) -> Result<(), WorkflowError> {
        self.check_chaos(&changes.files, Some(records))?;
        for gate in &self.gates {
            if let Operation::Morse(policy) = &gate.operation {
                let receipt = records
                    .iter()
                    .find(|r| r.name == gate.name() && r.outcome == super::GateOutcome::Passed)
                    .and_then(|r| r.morse.as_deref())
                    .ok_or(WorkflowError::ReviewMismatch)?;
                if !policy.matches(receipt, root, &changes.tested)? {
                    return Err(WorkflowError::ReviewMismatch);
                }
            }
        }
        Ok(())
    }
}

impl Round<'_> {
    pub(super) fn execute_gate(
        &self,
        gate: &Gate,
        revision: &Revision,
    ) -> Result<GateRecord, GateError> {
        let input = self.input;
        let timeout = Duration::from_secs(input.policy.document.timeout_seconds);
        let root = self.checkout.path();
        if let Operation::Morse(policy) = &gate.operation {
            if input.worker.is_some() {
                gate.verify_worker()?;
            }
            input.scanner().check("gate name", gate.name())?;
            input
                .scanner()
                .check("gate environment", input.environment)?;
            return policy.run(&Run {
                gate,
                root,
                base: self.checkout.base(),
                tested: revision,
                environment: input.environment,
                timeout,
                cancel: self.cancel,
                port: self.slot.map(super::slots::Slot::port),
                scanner: input.scanner(),
            });
        }
        gate.run_in_slot(
            root,
            revision,
            input.environment,
            timeout,
            self.cancel,
            (input.worker, input.scanner(), self.slot),
        )
    }
}

#[test]
fn rules_must_link_selected_scenarios_to_known_gate_citations() -> anyhow::Result<()> {
    use super::Policy;
    use serde_json::json;

    let id = crate::acceptance::criterion_id("A reader sees the title");
    let mut doc = json!({"version":1,"attempts":1,"timeout_seconds":5,"write_paths":["src"],
    "gates":[{"name":"catalog","operation":{"kind":"morse","environment":"test",
        "scenarios":["read"],"rules":[{"name":"title","scenario":"read","criterion":id}]
    }}]});
    assert!(Policy::decode(&serde_json::to_vec(&doc)?).is_err());
    doc["review"] = json!({"require_criteria":true,"criterion_gates":{(id):["catalog"]}});
    let policy = Policy::decode(&serde_json::to_vec(&doc)?)?;
    let plan = serde_json::to_value(policy.plan())?;
    assert!(
        plan["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["kind"] == "morse_gate")
    );
    doc["gates"][0]["operation"]["rules"][0]["scenario"] = json!("missing");
    assert!(Policy::decode(&serde_json::to_vec(&doc)?).is_err());
    Ok(())
}
