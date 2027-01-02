//! Prove the same checks on the original implementation and its replacement.
use super::{
    Adapter, ApprovalError, Candidate, Gate, GateOutcome, Inputs, PolicyDocument, Revision, Round,
    WorkflowError, check_changes, context,
    proof::{self, Evidence},
    resume::Progress,
    verify_revision, write_record,
};
use crate::{
    gates::Operation,
    review::{ReportedFinding, Severity},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

mod comparison;
use comparison::{Pair, Sample};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    test_paths: Vec<PathBuf>,
    gates: Vec<String>,
    #[serde(default)]
    interface_gates: Vec<String>,
    coverage_gate: Option<String>,
    #[serde(default)]
    pub(super) tests_first: bool,
}

impl Settings {
    pub(super) fn description(
        &self,
        policy: &super::Policy,
        project: &context::Context,
    ) -> Result<context::Context, WorkflowError> {
        Ok(policy.document.prompts.extend(
            project,
            crate::prompts::DESCRIBE,
            &[
                ("paths", &serde_json::to_string(&self.test_paths)?),
                ("gates", &serde_json::to_string(&self.gates)?),
            ],
        )?)
    }

    fn names(&self) -> impl Iterator<Item = &String> {
        self.gates
            .iter()
            .chain(&self.interface_gates)
            .chain(&self.coverage_gate)
    }

    pub(super) fn indices(&self, policy: &PolicyDocument) -> Vec<usize> {
        policy
            .gates
            .iter()
            .enumerate()
            .filter_map(|(i, g)| self.includes(g).then_some(i))
            .collect()
    }

    pub(super) fn includes(&self, gate: &Gate) -> bool {
        self.names().any(|name| name == gate.name())
    }

    pub(super) fn validate(
        &self,
        policy: &PolicyDocument,
        named: &BTreeSet<&String>,
    ) -> Result<(), &'static str> {
        let allowed = if self.tests_first {
            &policy.write_paths
        } else {
            &self.test_paths
        };
        if !proof::valid_paths(&self.test_paths, allowed) {
            return Err(
                "refactor.test_paths must be relative and writable when tests_first is set",
            );
        }
        let mut seen = BTreeSet::new();
        if self.gates.is_empty()
            || self.names().any(|name| {
                !seen.insert(name)
                    || named.contains(name)
                    || !policy.gates.iter().any(|g| g.name() == name)
            })
        {
            return Err("refactor requires distinct known gates used only by the comparison");
        }
        if policy.gates.iter().any(|g| {
            self.interface_gates.iter().any(|name| name == g.name())
                && !matches!(g.operation, Operation::Native { .. })
        }) {
            return Err("interface_gates must be native commands");
        }
        Ok(())
    }

    pub(super) fn check_staged(
        &self,
        round: &Round<'_>,
        on_base: bool,
        repair: Option<&Progress>,
    ) -> Result<(), WorkflowError> {
        if let Some(path) =
            proof::allowed_staging(round, &self.test_paths, self.tests_first && on_base)?
        {
            if let Some(step) = repair {
                return super::repair::hold(round, step, &path);
            }
            return Err(WorkflowError::GateHeld("only the description step may add new regular tests. Existing tests must stay unchanged".into()));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Report {
    base: Revision,
    baseline: Revision,
    added_tests: Vec<PathBuf>,
    gates: BTreeMap<String, Pair>,
    interface: Vec<ReportedFinding>,
    tests: Vec<ReportedFinding>,
}

fn finding(category: &str, summary: String) -> ReportedFinding {
    ReportedFinding {
        severity: Severity::Critical,
        category: category.into(),
        file: None,
        line: None,
        summary,
        failure_scenario:
            "Clients may see different behaviour even though the remaining checks pass.".into(),
        suggested_fix: "Restore the original contract and the tests that exercise it.".into(),
    }
}

impl Report {
    fn checkpoint(&self, round: &Round<'_>) -> Result<(), WorkflowError> {
        let evidence = serde_json::to_string(self)?;
        if evidence.len() > super::MAX_INPUT_BYTES {
            return Err(WorkflowError::Input);
        }
        round
            .input
            .scanner()
            .check("refactor evidence", &evidence)?;
        self.save(round)
    }

    pub(super) fn review(&self, checks: &mut check_changes::Assessment) {
        checks.interface.clone_from(&self.interface);
        checks.findings.extend_from_slice(&self.tests);
    }

    fn check_change(
        &mut self,
        round: &Round<'_>,
        tested: &Revision,
        settings: &Settings,
    ) -> Result<(), WorkflowError> {
        self.interface.clear();
        self.tests.clear();
        if !proof::production_change(
            round.checkout.path(),
            &self.baseline,
            tested,
            &settings.test_paths,
            |old, new, before, after| {
                if Path::new(old).extension().is_none_or(|ext| ext != "rs") {
                    return;
                }
                let replacement = if old == new { after } else { "" };
                for (name, line) in check_changes::changed_signatures(before, replacement) {
                    let mut row = finding(
                        "public-interface",
                        format!("Public signature removed or changed for {name} in {old}"),
                    );
                    row.file = Some(old.into());
                    row.line = Some(line);
                    self.interface.push(row);
                }
            },
            true,
        )? {
            return Err(WorkflowError::GateHeld(
                "refactor must change production code and preserve tests and checks".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn cached_pair(&self, input: &Inputs<'_>, gate: &Gate, tested: &Revision) -> bool {
        self.base == *input.expected_base
            && self
                .gates
                .get(gate.name())
                .is_some_and(|pair| pair.cached(input, gate, &self.baseline, tested))
    }
}

impl Evidence for Report {
    const KEY: &'static str = "refactor";
    const STEP: &'static str = "compare";
    const INVALID: ApprovalError = ApprovalError::Evidence;

    fn base(&self) -> &Revision {
        &self.base
    }

    fn verify(
        &self,
        state: &Path,
        policy: &str,
        tested: &Revision,
    ) -> Result<Option<String>, ApprovalError> {
        if self.gates.is_empty() || self.baseline == *tested {
            return Err(Self::INVALID);
        }
        for (name, pair) in &self.gates {
            pair.verify(state, policy, name, &self.baseline, tested)
                .ok_or(Self::INVALID)?;
        }
        Ok(None)
    }
}

impl Round<'_> {
    fn refactor_settings(&self) -> Result<&Settings, WorkflowError> {
        self.input
            .policy
            .document
            .refactor
            .as_ref()
            .ok_or(WorkflowError::Policy)
    }

    pub(super) fn refactor_context(
        &self,
        project: &context::Context,
    ) -> Result<context::Context, WorkflowError> {
        let context =
            self.input
                .policy
                .document
                .prompts
                .extend(project, crate::prompts::REFACTOR, &[])?;
        write_record(
            &self
                .input
                .state_dir
                .join(self.artifacts)
                .join("refactor-context.json"),
            &context.snapshot,
        )?;
        Ok(context)
    }

    fn describe_tests(
        &self,
        step: &mut Progress,
        project: &context::Context,
        adapter: &mut impl Adapter,
    ) -> Result<Vec<PathBuf>, WorkflowError> {
        let settings = self.refactor_settings()?;
        if !settings.tests_first {
            return Ok(Vec::new());
        }
        let prompt = settings.description(self.input.policy, project)?;
        self.input
            .scanner()
            .check("description prompt", &prompt.prompt)?;
        write_record(
            &self
                .input
                .state_dir
                .join(self.artifacts)
                .join("test-context.json"),
            &prompt.snapshot,
        )?;
        self.check_owner()?;
        self.invoke(adapter, &prompt, step, Some(&settings.test_paths))?;
        self.check_owner()?;
        let changes = self.commit_change(
            &settings.test_paths,
            "Describe current behaviour",
            self.checkout.base(),
        )?;
        step.parent = changes.tested;
        Ok(changes.files)
    }

    pub(super) fn describe(
        &self,
        step: &mut Progress,
        project: &context::Context,
        adapter: &mut impl Adapter,
        indices: &[usize],
    ) -> Result<(), WorkflowError> {
        let settings = self.refactor_settings()?;
        let base = self.checkout.base();
        if step.refactor.is_none() {
            if step.revision() != base {
                return Err(WorkflowError::ReviewMismatch);
            }
            let added_tests = self.describe_tests(step, project, adapter)?;
            let files = serde_json::to_string(&added_tests)?;
            if files.len() > super::MAX_INPUT_BYTES {
                return Err(WorkflowError::Input);
            }
            self.input.scanner().check("test files", &files)?;
            step.refactor = Some(Report {
                base: base.clone(),
                baseline: step.parent.clone(),
                added_tests,
                gates: BTreeMap::new(),
                interface: Vec::new(),
                tests: Vec::new(),
            });
            step.save(self)?;
        }
        let current = step.revision().clone();
        let report = step
            .refactor
            .as_ref()
            .ok_or(WorkflowError::ReviewMismatch)?;
        if report.base != *base
            || (step.repair.is_none() && report.baseline != step.parent)
            || (settings.tests_first
                && !proof::valid_tests(
                    self,
                    step,
                    &report.baseline,
                    &report.added_tests,
                    &settings.test_paths,
                )?)
            || (!settings.tests_first
                && (report.baseline != *base || !report.added_tests.is_empty()))
        {
            return Err(WorkflowError::ReviewMismatch);
        }
        let report = step
            .refactor
            .as_mut()
            .ok_or(WorkflowError::ReviewMismatch)?;
        for &index in indices {
            let gate = &self.input.policy.document.gates[index];
            self.check_owner()?;
            let artifact = self.artifacts.join(format!("gate-before-{index}.json"));
            let pair = report.gates.entry(gate.name().into()).or_default();
            let record = if let Some(cached) = pair.before(self, gate, &report.baseline) {
                cached
            } else {
                self.before_gate(&current, &report.baseline, gate, &artifact)?
            };
            let sample = Sample::capture(self, gate, &record, artifact, settings)?;
            let empty = settings.tests_first && sample.empty_selection();
            pair.base = Some(sample);
            report.checkpoint(self)?;
            if empty {
                return Err(WorkflowError::GateHeld(format!(
                    "{} ran no active tests on the base",
                    gate.name()
                )));
            }
            if record.outcome != GateOutcome::Passed {
                return Err(WorkflowError::GateHeld(format!(
                    "{} must pass on the base",
                    record.hold_reason()
                )));
            }
        }
        Ok(())
    }

    pub(super) fn compare(
        &self,
        step: &mut Progress,
        current: &mut Candidate,
        indices: &[usize],
    ) -> Result<(), WorkflowError> {
        let settings = self.refactor_settings()?;
        let report = step
            .refactor
            .as_mut()
            .ok_or(WorkflowError::ReviewMismatch)?;
        let tested = &current.changes.tested;
        report.check_change(self, tested, settings)?;
        for &index in indices {
            let gate = &self.input.policy.document.gates[index];
            gate.verify_target(self.checkout.path(), self.input.orcargo)?;
            let artifact = current.directory.join(format!("gate-{index}.json"));
            self.check_owner()?;
            let pair = report
                .gates
                .get_mut(gate.name())
                .ok_or(WorkflowError::ReviewMismatch)?;
            let record = if let Some(cached) = pair.after(self, gate, tested) {
                cached
            } else {
                verify_revision(self.checkout.path(), tested)?;
                self.checkout.restore(tested)?;
                self.run_gate(gate, tested, &artifact, None)?
            };
            if gate.baseline.is_some() {
                self.record_comparison(&record)?;
            }
            let result = Sample::capture(self, gate, &record, artifact.clone(), settings)?;
            pair.compare(
                gate.name(),
                result,
                &mut report.interface,
                &mut report.tests,
            )?;
            report.checkpoint(self)?;
            if record.outcome != GateOutcome::Passed {
                if gate.failed_test(&record, self.input.worker.is_some()) {
                    self.diagnose(&record, current, 0)?;
                }
                return Err(WorkflowError::GateHeld(record.hold_reason()));
            }
            current.evidence.push(record.evidence(artifact));
            current.records.push(record);
        }
        Ok(())
    }
}
