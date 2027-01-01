//! Compare complete libtest output or deterministic interface command output.
use super::{
    Gate, GateOutcome, Inputs, Path, PathBuf, ReportedFinding, Revision, Round, Settings,
    WorkflowError, finding,
};
use crate::{gates::GateRecord, workflow::proof::Proof};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Pair {
    pub(super) base: Option<Sample>,
    #[serde(rename = "final")]
    candidate: Option<Sample>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Sample {
    #[serde(flatten)]
    receipt: Proof,
    duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cargo: Option<Tests>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signatures: Option<BTreeSet<String>>,
}

#[derive(Default, Serialize, Deserialize)]
struct Tests {
    passed: Vec<String>,
    ignored: Vec<String>,
}

#[derive(Clone, Copy, Default)]
struct Counts {
    passed: usize,
    ignored: usize,
}

// Keep the original names in the audit. Only the source line in a rustdoc
// test name can move without changing the item or its test mode.
fn comparison_name(name: &str) -> String {
    if let Some((item, location)) = name.rsplit_once(" (line ")
        && let Some((line, mode)) = location.split_once(')')
        && !line.is_empty()
        && line.bytes().all(|byte| byte.is_ascii_digit())
        && (mode.is_empty() || mode.starts_with(" - "))
    {
        return format!("{item}{mode}");
    }
    name.to_owned()
}

impl Tests {
    fn parse(stdout: &str) -> Option<Self> {
        let mut tests = Self::default();
        let mut summaries = 0;
        let mut groups = 0;
        let mut expected = 0_usize;
        let mut found = 0;
        for line in stdout.lines() {
            if let Some(count) = line.strip_prefix("running ") {
                groups += 1;
                expected = expected
                    .checked_add(count.split_whitespace().next()?.parse::<usize>().ok()?)?;
            } else if line.starts_with("test result: ok.") {
                summaries += 1;
            } else if let Some(row) = line.strip_prefix("test ") {
                let (name, status) = row.rsplit_once(" ... ")?;
                let name = name.trim();
                if name.is_empty() || name.chars().any(char::is_control) {
                    return None;
                }
                if status == "ok" {
                    tests.passed.push(name.into());
                } else if status == "ignored" || status.starts_with("ignored,") {
                    tests.ignored.push(name.into());
                } else {
                    return None;
                }
                found += 1;
            }
        }
        tests.passed.sort_unstable();
        tests.ignored.sort_unstable();
        (summaries > 0 && summaries == groups && expected == found).then_some(tests)
    }

    fn counts(&self) -> BTreeMap<String, Counts> {
        let mut counts = BTreeMap::<String, Counts>::new();
        for name in &self.passed {
            counts.entry(comparison_name(name)).or_default().passed += 1;
        }
        for name in &self.ignored {
            counts.entry(comparison_name(name)).or_default().ignored += 1;
        }
        counts
    }

    fn compare(&self, other: &Self, gate: &str, findings: &mut Vec<ReportedFinding>) {
        let remaining = other.counts();
        for (name, before) in self.counts() {
            let after = remaining.get(&name).copied().unwrap_or_default();
            if after.passed + after.ignored < before.passed + before.ignored {
                findings.push(finding(
                    "test-inventory",
                    format!("Test {name} is missing in {gate}"),
                ));
            }
            if after.passed < before.passed && after.ignored > before.ignored {
                findings.push(finding(
                    "test-inventory",
                    format!("Test {name} is newly ignored in {gate}"),
                ));
            }
        }
    }
}

impl Sample {
    pub(super) fn empty_selection(&self) -> bool {
        self.cargo
            .as_ref()
            .is_some_and(|tests| tests.passed.is_empty())
    }

    pub(super) fn capture(
        round: &Round<'_>,
        gate: &Gate,
        record: &GateRecord,
        artifact: PathBuf,
        settings: &Settings,
    ) -> Result<Self, WorkflowError> {
        let data = record
            .diagnostics
            .as_ref()
            .ok_or(WorkflowError::ReviewMismatch)?;
        let mut cargo = None;
        let mut signatures = None;
        let interface = settings.interface_gates.contains(&record.name);
        let tests = gate.operation.cargo_test();
        if record.outcome == GateOutcome::Passed && (tests || interface) {
            let incomplete = || {
                WorkflowError::GateHeld(format!("{} has incomplete comparison output", gate.name()))
            };
            let (stdout, stderr) = record
                .redacted_log()
                .strip_prefix("[stdout]\n")
                .and_then(|log| log.split_once("\n[stderr]\n"))
                .ok_or_else(incomplete)?;
            if data.output_truncated
                || stdout.contains("[redacted]")
                || stderr.contains("\n[stderr]\n")
            {
                return Err(incomplete());
            }
            if tests {
                cargo = Some(Tests::parse(stdout).ok_or_else(incomplete)?);
            }
            if interface {
                let lines = stdout.lines().filter(|line| !line.is_empty());
                if lines.clone().any(|line| line.chars().any(char::is_control)) {
                    return Err(incomplete());
                }
                signatures = Some(lines.map(str::to_owned).collect());
            }
        }
        let matched = (record.outcome == GateOutcome::Passed).then(|| "passed".into());
        Ok(Self {
            receipt: Proof::new(round, record, artifact, matched)?,
            duration_ms: data.duration_ms,
            cargo,
            signatures,
        })
    }
}

impl Pair {
    pub(super) fn compare(
        &mut self,
        gate: &str,
        result: Sample,
        interface: &mut Vec<ReportedFinding>,
        tests: &mut Vec<ReportedFinding>,
    ) -> Result<(), WorkflowError> {
        let base = self.base.as_ref().ok_or(WorkflowError::ReviewMismatch)?;
        if result.receipt.matched.is_some() {
            if let Some(original) = &base.signatures {
                let after = result
                    .signatures
                    .as_ref()
                    .ok_or(WorkflowError::ReviewMismatch)?;
                for signature in original.difference(after) {
                    interface.push(finding(
                        "public-interface",
                        format!("Public signature removed or changed in {gate} for {signature}"),
                    ));
                }
                for signature in after.difference(original) {
                    interface.push(finding(
                        "public-addition",
                        format!("New public signature in {gate} for {signature}"),
                    ));
                }
            }
            if let Some(previous) = &base.cargo {
                previous.compare(
                    result.cargo.as_ref().ok_or(WorkflowError::ReviewMismatch)?,
                    gate,
                    tests,
                );
            }
        }
        self.candidate = Some(result);
        Ok(())
    }

    pub(super) fn before(
        &self,
        round: &Round<'_>,
        gate: &Gate,
        revision: &Revision,
    ) -> Option<GateRecord> {
        self.base.as_ref()?.receipt.reusable(
            round.input,
            round.slot,
            gate,
            revision,
            GateOutcome::Passed,
        )
    }

    pub(super) fn after(
        &self,
        round: &Round<'_>,
        gate: &Gate,
        revision: &Revision,
    ) -> Option<GateRecord> {
        self.candidate.as_ref()?.receipt.reusable(
            round.input,
            round.slot,
            gate,
            revision,
            GateOutcome::Passed,
        )
    }

    pub(super) fn cached(
        &self,
        input: &Inputs<'_>,
        gate: &Gate,
        base: &Revision,
        tested: &Revision,
    ) -> bool {
        [(&self.base, base), (&self.candidate, tested)]
            .into_iter()
            .all(|(sample, revision)| {
                sample.as_ref().is_some_and(|sample| {
                    sample
                        .receipt
                        .reusable(input, None, gate, revision, GateOutcome::Passed)
                        .is_some()
                })
            })
    }

    pub(super) fn verify(
        &self,
        state: &Path,
        policy: &str,
        gate: &str,
        base: &Revision,
        tested: &Revision,
    ) -> Option<()> {
        let left = &self.base.as_ref()?.receipt;
        let right = &self.candidate.as_ref()?.receipt;
        left.verify_pair(
            right,
            state,
            policy,
            gate,
            (base, GateOutcome::Passed),
            tested,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_doctests_preserves_their_identity() {
        let output = "running 2 tests\n\
            test src/lib.rs - parse (line 12) ... ok\n\
            test src/lib.rs - parse (line 19) - compile ... ok\n\
            test result: ok. 2 passed; 0 failed; 0 ignored;";
        let moved = output
            .replace("line 12", "line 42")
            .replace("line 19", "line 103");
        let mut findings = Vec::new();
        Tests::parse(output).unwrap().compare(
            &Tests::parse(&moved).unwrap(),
            "docs",
            &mut findings,
        );
        assert_eq!(findings.len(), 0);
    }

    #[test]
    fn removing_one_of_two_doctests_for_the_same_item_is_a_finding() {
        let before = "running 2 tests\n\
            test src/lib.rs - parse (line 12) ... ok\n\
            test src/lib.rs - parse (line 19) ... ok\n\
            test result: ok. 2 passed; 0 failed; 0 ignored;";
        let after = "running 1 test\n\
            test src/lib.rs - parse (line 36) ... ok\n\
            test result: ok. 1 passed; 0 failed; 0 ignored;";
        let mut findings = Vec::new();
        Tests::parse(before)
            .unwrap()
            .compare(&Tests::parse(after).unwrap(), "docs", &mut findings);
        assert_eq!(findings.len(), 1);
        assert_eq!(
            findings[0].summary,
            "Test src/lib.rs - parse is missing in docs"
        );
    }

    #[test]
    fn ignoring_one_of_two_identically_named_tests_is_a_finding() {
        let before = "running 2 tests\n\
            test parse ... ok\n\
            test parse ... ok\n\
            test result: ok. 2 passed; 0 failed; 0 ignored;";
        let after = "running 2 tests\n\
            test parse ... ok\n\
            test parse ... ignored\n\
            test result: ok. 1 passed; 0 failed; 1 ignored;";
        let mut findings = Vec::new();
        Tests::parse(before).unwrap().compare(
            &Tests::parse(after).unwrap(),
            "examples",
            &mut findings,
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(
            findings[0].summary,
            "Test parse is newly ignored in examples"
        );
    }

    #[test]
    fn cargo_keeps_ignored_names_and_rejects_partial_or_quiet_output() {
        let output = "running 2 tests\ntest a ... ok\ntest group::b ... ignored, slow\ntest result: ok. 1 passed; 0 failed; 1 ignored;";
        let tests = Tests::parse(output).unwrap();
        assert_eq!(tests.passed, ["a"]);
        assert_eq!(tests.ignored, ["group::b"]);
        assert!(Tests::parse(&output.replace("test a ... ok", ".")).is_none());
        assert!(Tests::parse("running 2 tests\ntest a ... ok").is_none());
    }
}
