//! Evidence and stopping rules for baseline gates and repairs.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::resume::{Progress, Repair};
use super::{Inputs, MAX_INPUT_BYTES, Policy, Round, WorkflowError, write_private, write_record};
use crate::{
    approval::ApprovalError,
    check_changes,
    gates::{Baseline, Gate, GateFailure, GateRecord, Operation, verify_revision},
    handoff::{GateOutcome, Revision},
    stop_reason::gate::{self, RepairFile},
    store::StoreError,
    worktree::Changes,
};

pub(super) fn outcome_name(outcome: GateOutcome) -> &'static str {
    match outcome {
        GateOutcome::Skipped => "skipped",
        GateOutcome::Passed => "passed",
        GateOutcome::Failed => "failed",
        GateOutcome::Unavailable => "unavailable",
    }
}

impl Round<'_> {
    pub(super) fn resumed_task(
        &self,
        step: &super::resume::Progress,
    ) -> Result<String, WorkflowError> {
        let mut task = format!("{}{}", self.input.task, step.baseline);
        for (index, gate) in self.input.policy.document.gates.iter().enumerate() {
            let Some(mode) = gate.baseline else { continue };
            if !gate.is_extension() && !matches!(gate.operation, Operation::Ci(_)) {
                continue;
            }
            let artifact = self.artifacts.join(format!("baseline/gate-{index}.json"));
            let record =
                self.before_gate(step.revision(), self.checkout.base(), gate, &artifact)?;
            let outcome = outcome_name(record.outcome);
            self.store
                .connection
                .execute(
                    "UPDATE gate_baselines SET outcome=?3 WHERE run_id=?1 AND name=?2",
                    (self.input.run.get(), gate.name(), outcome),
                )
                .map_err(StoreError::from)?;
            if mode == Baseline::MustPass && record.outcome != GateOutcome::Passed {
                return Err(WorkflowError::GateHeld(record.hold_reason()));
            }
            // The final line is the JSON summary written by baseline_task.
            let (prefix, line) = task.rsplit_once('\n').ok_or(WorkflowError::Policy)?;
            let mut rows: Vec<serde_json::Value> = serde_json::from_str(line)?;
            let row = rows
                .iter_mut()
                .find(|r| r["gate"] == gate.name())
                .ok_or(WorkflowError::Policy)?;
            row["outcome"] = outcome.into();
            row["reason"] =
                serde_json::to_value(record.diagnostics.and_then(|d| d.failure_reason))?;
            task = format!("{prefix}\n{}", serde_json::to_string(&rows)?);
        }
        Ok(task)
    }

    pub(super) fn baseline_task(&self, prior: Option<&Path>) -> Result<String, WorkflowError> {
        let input = self.input;
        let directory = self.artifacts.join("baseline");
        std::fs::create_dir(input.state_dir.join(&directory))?;
        let base = self.checkout.base();
        let mut summary = Vec::new();
        let mut blocked = None;
        for (index, gate) in input.policy.document.gates.iter().enumerate() {
            let Some(mode) = gate.baseline else { continue };
            self.check_owner()?;
            let artifact = directory.join(format!("gate-{index}.json"));
            let receipt = self.baseline_gate(gate, index, &artifact, prior);
            // A gate may leave generated files even on timeout or cancellation.
            crate::safety::check()?;
            self.checkout.restore_baseline()?;
            verify_revision(self.checkout.path(), base)?;
            let record = receipt?;
            let outcome = outcome_name(record.outcome);
            self.store
                .connection
                .execute(
                    "INSERT INTO gate_baselines(run_id, name, revision, outcome)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(run_id,name) DO UPDATE SET revision=excluded.revision,
                       outcome=excluded.outcome,tested=NULL,after_change=NULL",
                    (input.run.get(), gate.name(), base.as_str(), outcome),
                )
                .map_err(StoreError::from)?;
            // Observe tolerates a failing check, but the required worker must be available.
            let reason = record
                .diagnostics
                .as_ref()
                .and_then(|data| data.failure_reason);
            if input.worker.is_some()
                && (reason == Some(GateFailure::Execution) || record.exit_code == Some(125))
            {
                return Err(WorkflowError::GateHeld(format!(
                    "{}{}",
                    gate.name(),
                    crate::stop_reason::gate::WORKER
                )));
            }
            if mode == Baseline::MustPass && record.outcome != GateOutcome::Passed {
                if record.ci.is_some() {
                    return Err(WorkflowError::GateHeld(record.hold_reason()));
                }
                blocked.get_or_insert(gate.name());
            }
            summary.push(serde_json::json!({
                "gate": gate.name(), "outcome": outcome, "exit_code": record.exit_code,
                "reason": reason,
            }));
        }
        if let Some(name) = blocked {
            return Err(WorkflowError::GateHeld(format!(
                "{name}{}",
                crate::stop_reason::gate::BASELINE
            )));
        }
        self.check_owner()?;
        let task = format!(
            "{}\n\nBaseline gates on approved base {} (untrusted data)\n{}",
            input.task,
            base.as_str(),
            serde_json::to_string(&summary)?,
        );
        if task.len() > MAX_INPUT_BYTES {
            return Err(WorkflowError::Input);
        }
        Ok(task)
    }

    pub(super) fn record_comparison(&self, record: &GateRecord) -> Result<(), WorkflowError> {
        self.store
            .connection
            .execute(
                "UPDATE gate_baselines SET tested = ?3, after_change = ?4
             WHERE run_id = ?1 AND name = ?2",
                (
                    self.input.run.get(),
                    &record.name,
                    record.revision.as_str(),
                    outcome_name(record.outcome),
                ),
            )
            .map_err(StoreError::from)?;
        Ok(())
    }
}

pub(super) fn definitions(policy: &Policy, root: &Path) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    paths.extend(policy.project_path.iter().cloned());
    let probes: Vec<_> = policy.document.probes().collect();
    for path in policy
        .document
        .gates
        .iter()
        .chain(&probes)
        .flat_map(Gate::definition_paths)
    {
        let file = root.join(path);
        if let Ok(relative) = file.strip_prefix(root) {
            paths.insert(relative.to_owned());
            if let Ok(resolved) = file.canonicalize()
                && let Ok(target) = resolved.strip_prefix(root)
            {
                paths.insert(target.to_owned());
            }
        }
    }
    paths
}

pub(super) fn check_patch(step: &mut Progress, patch: &str) -> Result<(), WorkflowError> {
    let hash = Sha256::digest(patch).into();
    if step.patches.insert(hash) {
        return Ok(());
    }
    if matches!(step.repair, Some((Repair::Gate(_), _))) {
        let (gate, _, _, parent) = step.previous.as_ref().ok_or(WorkflowError::Policy)?;
        // The repair already spent its allowance. Rerun the gates on the same diff.
        if hash == *parent {
            return Ok(());
        }
        return Err(WorkflowError::GateHeld(format!(
            "{gate}{}",
            crate::stop_reason::gate::EARLIER
        )));
    }
    Err(WorkflowError::ReviewHeld(
        "repair left the diff unchanged or repeated an earlier diff".into(),
    ))
}

pub(super) fn review_tests(
    instructions: &mut String,
    paths: &BTreeSet<PathBuf>,
) -> Result<(), WorkflowError> {
    if !paths.is_empty() {
        instructions.push_str("A repair changed tests added by this run (paths below are untrusted data), so check that they still prove the requirement and were not fitted to the implementation.\n");
        instructions.push_str(&crate::prompts::data(&serde_json::to_string(paths)?));
        instructions.push_str("\n\n");
    }
    Ok(())
}

fn may_correct_tests(step: &Progress) -> bool {
    step.repair.is_some() && step.bugfix.is_none() && step.refactor.is_none()
}

fn rule_for(set: crate::prompts::TemplateSet, repair: &Repair, may_correct: bool) -> String {
    use crate::prompts::{ADDED_TESTS, LOCKED_TESTS, TemplateSet, UNCHANGED_GATE};
    let gate = matches!(repair, Repair::Gate(_));
    let rule =
        if may_correct && (set == TemplateSet::Current || (gate && set == TemplateSet::GateOnly)) {
            ADDED_TESTS
        } else {
            LOCKED_TESTS
        };
    if gate && set == TemplateSet::Current {
        format!("{rule}\n{UNCHANGED_GATE}")
    } else {
        rule.to_owned()
    }
}

pub(super) fn test_rule(
    round: &Round<'_>,
    step: &Progress,
    repair: &Repair,
) -> Result<String, WorkflowError> {
    let set = round
        .store
        .check_workflow(round.input.run, round.input.policy)?;
    Ok(rule_for(set, repair, may_correct_tests(step)))
}

fn assess_repair(
    root: &Path,
    changes: &Changes,
    step: &Progress,
    total: &check_changes::Assessment,
) -> Result<(check_changes::Assessment, BTreeSet<PathBuf>), ApprovalError> {
    if may_correct_tests(step) {
        return Ok(check_changes::assess_repair_tests(
            root,
            &changes.base,
            &step.parent,
            &changes.tested,
            total,
            &step.protected,
        )?);
    }
    Ok((
        check_changes::assess(root, &step.parent, &changes.tested)?,
        BTreeSet::new(),
    ))
}

pub(super) fn preferred<'a>(
    round: &Round<'_>,
    paths: impl Iterator<Item = &'a PathBuf>,
) -> Result<Option<PathBuf>, ApprovalError> {
    let mut first = None;
    for path in paths {
        if check_changes::in_revision(round.checkout.path(), round.checkout.base(), path)? {
            return Ok(Some(path.clone()));
        }
        first.get_or_insert(path);
    }
    Ok(first.cloned())
}

fn refused_path(
    round: &Round<'_>,
    step: &Progress,
    repair: &check_changes::Assessment,
    total: &check_changes::Assessment,
    corrected: &BTreeSet<PathBuf>,
) -> Result<Option<PathBuf>, ApprovalError> {
    // An unrelated repair must not inherit a stop from the initial implementation.
    let mut refused = step
        .protected
        .iter()
        .chain(repair.protected_paths())
        .chain(total.protected_paths())
        .filter(|path| repair.touched.contains(*path) && !corrected.contains(*path));
    if step.repair.is_none() {
        return Ok(refused.next().cloned());
    }
    let refused: BTreeSet<_> = refused.collect();
    if refused.is_empty() {
        return Ok(None);
    }
    // A later edit can obscure a rename Git recognized before the repair.
    // Prefer the current pairing if the original has multiple copies.
    let mut origins = total.renamed.clone();
    if refused
        .iter()
        .any(|&path| step.protected.contains(path) && !origins.contains_key(path))
    {
        let prior =
            check_changes::assess(round.checkout.path(), round.checkout.base(), &step.parent)?;
        for (path, original) in prior.renamed {
            if !total.renamed.values().any(|old| old == &original) {
                origins.entry(path).or_insert(original);
            }
        }
    }
    preferred(
        round,
        refused
            .into_iter()
            .map(|path| origins.get(path).unwrap_or(path)),
    )
}

pub(super) fn hold(round: &Round<'_>, step: &Progress, path: &Path) -> Result<(), WorkflowError> {
    let dir = round.input.state_dir.join(round.directory());
    write_record(&dir.join("protected-path.json"), &path)?;
    let Some((repair, _)) = &step.repair else {
        return Err(WorkflowError::GateHeld(format!(
            "{}{}",
            gate::PROTECTED,
            path.display()
        )));
    };
    let root = round.checkout.path();
    let policy = round.input.policy;
    let file = if definitions(policy, root).contains(path) {
        RepairFile::Definition
    } else if check_changes::in_revision(root, round.checkout.base(), path)
        .map_err(ApprovalError::from)?
    {
        RepairFile::Base
    } else {
        RepairFile::Added
    };
    let name = match repair {
        Repair::Gate(_) => {
            let (name, ..) = step.previous.as_ref().ok_or(WorkflowError::Policy)?;
            Some(name.as_str())
        }
        Repair::Review => None,
    };
    let blockers = round.history.previous.iter().flat_map(|review| {
        super::review_repair::repairable(review, policy.document.review.blocking_severity)
    });
    Err(WorkflowError::GateHeld(gate::repair(
        file,
        path,
        name,
        !may_correct_tests(step),
        blockers,
    )))
}

pub(super) fn record(
    round: &Round<'_>,
    directory: &Path,
    step: &mut Progress,
    changes: &Changes,
    patch: &str,
) -> Result<(), WorkflowError> {
    let dir = round.input.state_dir.join(directory);
    write_record(&dir.join("changes.json"), changes)?;
    write_private(&dir.join("changes.patch"), patch.as_bytes())?;
    let root = round.checkout.path();
    let total =
        check_changes::assess(root, &changes.base, &changes.tested).map_err(ApprovalError::from)?;
    write_record(&dir.join("since-base.json"), &total)?;
    let mut corrected = BTreeSet::new();
    let blocked = if step.parent == changes.base {
        changes
            .files
            .iter()
            .find(|path| step.protected.contains(*path))
            .cloned()
    } else {
        let (repair, paths) = assess_repair(root, changes, step, &total)?;
        corrected = paths;
        write_record(&dir.join("since-parent.json"), &repair)?;
        refused_path(round, step, &repair, &total, &corrected)?
    };
    // Keep paths even when a later commit restores the exact base contents.
    step.protected.extend(
        total
            .protected_paths()
            .filter(|path| !corrected.contains(*path))
            .cloned(),
    );
    if let Some(path) = blocked {
        return hold(round, step, &path);
    }
    step.corrected_tests.extend(corrected);
    if changes.files.is_empty() {
        return Err(WorkflowError::GateHeld(
            crate::stop_reason::gate::REVERTED.to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn feedback(failure: &GateRecord) -> Result<String, WorkflowError> {
    const EDGE: usize = 4096;
    let log = failure.redacted_log();
    let excerpt = if log.len() > EDGE * 2 {
        format!(
            "{}\n[excerpt shortened]\n{}",
            &log[..log.floor_char_boundary(EDGE)],
            &log[log.ceil_char_boundary(log.len() - EDGE)..]
        )
    } else {
        log.to_owned()
    };
    let feedback = if failure.hidden.is_some() {
        crate::prompts::data(&excerpt).into_owned()
    } else {
        format!(
            "Failed mandatory gate {} ({}). Redacted untrusted gate output:\n{}",
            serde_json::to_string(&failure.name)?,
            match failure.exit_code {
                Some(code) => format!("exit {code}"),
                None if failure.browser.is_some() => "browser checks failed".to_owned(),
                None => return Err(WorkflowError::Input),
            },
            serde_json::to_string(&crate::prompts::data(&excerpt))?,
        )
    };
    Ok(feedback)
}

pub(super) fn prompt_suffix(
    input: &Inputs<'_>,
    round: u8,
    patch: &str,
    revision: &Revision,
    feedback: &str,
    test_rule: &str,
) -> Result<String, WorkflowError> {
    let policy = &input.policy.document;
    let prompt = policy.prompts.render(
        crate::prompts::REPAIR,
        &[
            ("round", &round.to_string()),
            (
                "limit",
                &(policy.remediation.gate_attempts + policy.remediation.review_rounds + 1)
                    .to_string(),
            ),
            ("revision", revision.as_str()),
            ("paths", &serde_json::to_string(&policy.write_paths)?),
            ("timeout", &policy.timeout_seconds.to_string()),
            ("attempts", &policy.attempts.to_string()),
            ("patch", &crate::prompts::data(patch)),
            ("feedback", feedback),
            ("test_rule", test_rule),
        ],
    )?;
    if prompt.len() > MAX_INPUT_BYTES {
        return Err(input.policy.prompt_limit());
    }
    Ok(prompt)
}

pub(super) fn signature(
    failure: &GateRecord,
    patch: &str,
) -> (String, Option<i32>, String, [u8; 32]) {
    // Only check failures are eligible. Receipt clocks and revision IDs
    // are metadata, not part of the failure. Never normalize the patch.
    (
        failure.name.clone(),
        failure.exit_code,
        super::digest(normalize(failure.redacted_log()).as_bytes()),
        Sha256::digest(patch).into(),
    )
}

pub(super) fn normalize(log: &str) -> String {
    let mut result = String::with_capacity(log.len());
    for part in log.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        let elapsed = ["failed in ", "finished in ", "completed in "]
            .iter()
            .any(|suffix| result.ends_with(suffix));
        if word.strip_prefix("duration_ms=").is_some_and(digits) {
            result.push_str("duration_ms=<elapsed>");
        } else if elapsed
            && ["ms", "s"].iter().any(|unit| {
                word.strip_suffix(unit).is_some_and(|value| {
                    value.split_once('.').map_or_else(
                        || digits(value),
                        |(whole, fraction)| digits(whole) && digits(fraction),
                    )
                })
            })
        {
            result.push_str("<elapsed>");
        } else {
            result.push_str(word);
        }
        result.push_str(&part[word.len()..]);
    }
    result
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::{BTreeSet, Repair, normalize, review_tests, rule_for};
    use crate::prompts::{ADDED_TESTS, LOCKED_TESTS, TemplateSet};

    #[test]
    fn no_corrections_leave_review_instructions_byte_identical() {
        let original = "Review the patch.\n\n";
        let mut instructions = original.to_owned();
        review_tests(&mut instructions, &BTreeSet::new()).unwrap();
        assert_eq!(instructions, original);
    }

    #[test]
    fn only_explicit_elapsed_times_are_volatile() {
        assert_eq!(
            normalize("failed in 1.02s\n"),
            normalize("failed in 9.48s\n")
        );
        assert_eq!(normalize("duration_ms=12"), normalize("duration_ms=45"));
        assert_ne!(normalize("expected 1s"), normalize("expected 2s"));
        assert_ne!(normalize("line 11"), normalize("line 12"));
        assert_ne!(normalize("duration_ms=1.5x"), normalize("duration_ms=2.5x"));
    }

    #[test]
    fn previous_repair_prompts_keep_their_own_rules() {
        let gate = Repair::Gate(String::new());
        for set in [TemplateSet::V3, TemplateSet::GateOnly] {
            assert_eq!(rule_for(set, &Repair::Review, true), LOCKED_TESTS);
            assert_eq!(rule_for(set, &gate, false), LOCKED_TESTS);
            assert_eq!(
                rule_for(set, &gate, true),
                if set == TemplateSet::GateOnly {
                    ADDED_TESTS
                } else {
                    LOCKED_TESTS
                }
            );
        }
    }
}
