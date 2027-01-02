//! A final independent pass can remove a small blocker with verified citations.
//! It never supplies criteria, resolutions or approval.
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::PathBuf;

use super::review_copy::ReviewCopy;
use super::{
    Adapter, Findings, Inputs, MAX_INPUT_BYTES, RecordedAttempt, ReviewInput, Round, StoreError,
    WorkflowError, prompts, review_team, write_record,
};
use crate::check_changes::Assessment;
use crate::context::InstructionSource;
use crate::outcomes::{Ledger, identity};
use crate::review::{
    Dismissal, Finding, Judgment, RecordedFinding, ReportedFinding, ResolutionStatus, ReviewOutput,
    Severity, Verdict,
};
use evidence::Code;

mod evidence;
mod topic;

const REPORTED_AGAIN: &str = "Reported again after a dismissal.";

impl super::Remediation {
    pub(super) fn validate(&self) -> Result<(), WorkflowError> {
        if self.gate_attempts > 5 {
            return Err(WorkflowError::RepairLimit);
        }
        if self.settle_calls > 3 {
            return Err(WorkflowError::Catalogue(
                "remediation.settle_calls must be between zero and three",
            ));
        }
        if self.review_rounds > 3 {
            return Err(WorkflowError::ReviewLimit);
        }
        Ok(())
    }
}

pub(crate) fn classify(
    input: &ReviewInput<'_>,
    review: &mut Findings,
    paths: &[PathBuf],
    ledger: &mut Ledger,
) {
    let mut code = Code::new(input, paths);
    code.classify(review, ledger);
    code.recheck(review, ledger);
}

pub(super) fn with_dismissals(
    input: &Inputs<'_>,
    ledger: &Ledger,
    mut body: String,
) -> Result<String, WorkflowError> {
    if !ledger.dismissed.is_empty() {
        let notes = input.policy.document.prompts.render(
            prompts::DISMISSED,
            &[(
                "data",
                &prompts::data(&serde_json::to_string(&ledger.dismissed)?),
            )],
        )?;
        body.insert_str(0, &notes);
    }
    Ok(body)
}

// Unnamed file groups append their findings to the assessment. Claims and
// other runner checks can be added both before and after those groups.
pub(super) fn providers(
    checks: &Assessment,
    groups: &Range<usize>,
    report: &ReviewOutput,
) -> BTreeSet<String> {
    let id = |item: &ReportedFinding| RecordedFinding::from_report(item.clone(), |_| false).id;
    let mut ids: BTreeSet<_> = checks.findings[groups.clone()]
        .iter()
        .chain(&report.findings)
        .map(id)
        .collect();
    for item in checks.findings[..groups.start]
        .iter()
        .chain(&checks.findings[groups.end..])
        .chain(&checks.interface)
        .chain(&checks.reuse)
    {
        ids.remove(&id(item));
    }
    ids
}

impl Round<'_> {
    pub(super) fn complete_review(
        &self,
        reviewer: &mut impl Adapter,
        plan: &super::review_passes::Plan<'_>,
        (context, offset): (&crate::context::Context, usize),
        (mut checks, factory_count, mut outcomes): (Assessment, usize, Ledger),
        reports: super::review_passes::Reports,
        reading: Option<&crate::explanation::Reading>,
    ) -> Result<(super::ReviewReady, bool), WorkflowError> {
        let input = self.input;
        let directory = input.state_dir.join(self.review_directory());
        let group_end = checks.findings.len();
        self.check_owner()?;
        let receipt = ReviewInput {
            checkout: self.checkout.path(),
            policy: &input.policy.digest,
            handoff: plan.handoff,
            gates: plan.gates,
            result: &reports.attempt,
            blocking_severity: input.policy.document.review.blocking_severity,
            reviewed_context: &context.snapshot.instructions,
        };
        if let Some(record) = reading {
            record.check_paths(&receipt, &mut checks.findings)?;
        }
        let providers = if input.policy.document.remediation.settle_calls == 0 {
            BTreeSet::new()
        } else {
            providers(&checks, &(factory_count..group_end), &reports.report)
        };
        if !reports.report.variants.is_empty() {
            let mut code = Code::new(&receipt, self.sensitive_paths());
            for alternative in &reports.report.variants {
                code.mark(alternative, &mut outcomes);
            }
        }
        let evaluated = self.store.evaluate_review(
            input.run,
            &receipt,
            checks,
            input.scanner(),
            reports.groups,
            reports.report,
        );
        if let Err(crate::approval::ApprovalError::Secret(error)) = &evaluated {
            error.incident(&directory, plan.handoff.details().tested.as_str())?;
        }
        let (findings, unique) = self.attribute(evaluated?, reports.sources)?;
        let mut discussion = reports.discussion;
        // Reuse the filtered base rules, without carrying over the handoff,
        // decisions or the list of omitted files.
        let guidance = &context.prompt[offset..][..context.snapshot.layer_bytes["guidance"]];
        let (findings, judge) = self.settle(
            reviewer,
            &receipt,
            (plan.patch, guidance),
            (findings, reports.open, providers),
            &mut outcomes,
            &mut discussion,
        )?;
        let more = self.history.should_repair(&findings, input.policy);
        discussion.finish(
            self,
            plan,
            reports.attempt.id,
            &findings,
            &mut outcomes,
            more,
        )?;
        let receipt = ReviewInput {
            result: judge.as_ref().unwrap_or(receipt.result),
            ..receipt
        };
        if let Some(summary) = unique {
            crate::store::append_event(
                &self.store.connection,
                receipt.result.id,
                "unique_findings",
                Some(&summary),
            )
            .map_err(StoreError::from)?;
        }
        self.finish_review(
            &receipt,
            (findings, more),
            &mut outcomes,
            &directory,
            reading,
        )
    }

    pub(super) fn sensitive_paths(&self) -> &[PathBuf] {
        self.input
            .policy
            .document
            .routing
            .as_ref()
            .map_or(&[], |settings| settings.sensitive_paths.as_slice())
    }

    fn budget(&self) -> Result<(u32, BTreeSet<String>), StoreError> {
        let mut query = self.store.connection.prepare(
            "SELECT e.name,d.summary FROM attempts a JOIN attempt_events e ON e.attempt_id=a.id
             JOIN event_details d ON d.event_id=e.id WHERE a.run_id=?1
             AND ((e.name='review_pass' AND d.summary='settle') OR e.name='settle_ids')",
        )?;
        let mut rows = query.query([self.input.run.get()])?;
        let mut calls = 0_u32;
        let mut judged = BTreeSet::new();
        while let Some(row) = rows.next()? {
            if row.get::<_, String>(0)? == "review_pass" {
                calls += 1;
            } else {
                judged.extend(
                    row.get::<_, String>(1)?
                        .split_whitespace()
                        .map(str::to_owned),
                );
            }
        }
        Ok((calls, judged))
    }

    fn reconcile_review(
        &self,
        review: &mut Findings,
        mut open: BTreeSet<String>,
        code: &mut Code<'_>,
        ledger: &mut Ledger,
    ) -> Result<(), WorkflowError> {
        if let Some(previous) = &self.history.previous {
            review.owner_choices.clone_from(&previous.owner_choices);
            for row in previous.structured() {
                code.mark(row, ledger);
                if previous.owner_choices.contains_key(&row.id) {
                    open.insert(row.id.clone());
                } else if ledger.sensitive.contains(identity(&row.id))
                    && let Some(file) = &row.details.file
                    && !open.contains(&row.id)
                    && !review.structured().any(|current| current.id == row.id)
                    && !code.changed_since(ledger.revisions.get(&row.id).map(String::as_str), file)
                {
                    open.insert(row.id.clone());
                    ledger.reasons.insert(
                        row.id.clone(),
                        "The reviewer reported a fix, but the file did not change.".into(),
                    );
                }
            }
            let rows = self.history.reconcile(
                review,
                &open,
                self.input.policy.document.review.blocking_severity,
            )?;
            for (resolution, finding) in rows.iter().zip(previous.structured()) {
                if resolution.status == ResolutionStatus::Fixed {
                    ledger.fixed.push(finding.clone());
                }
            }
            if !rows.is_empty() {
                write_record(
                    &self
                        .input
                        .state_dir
                        .join(self.review_directory())
                        .join("resolutions.json"),
                    &rows,
                )?;
            }
        }
        code.classify(review, ledger);
        code.recheck(review, ledger);
        Ok(())
    }

    fn settle(
        &self,
        reviewer: &mut impl Adapter,
        receipt: &ReviewInput<'_>,
        (patch, guidance): (&str, &str),
        (mut review, open, providers): (Findings, BTreeSet<String>, BTreeSet<String>),
        ledger: &mut Ledger,
        discussion: &mut super::team::Discussion,
    ) -> Result<(Findings, Option<RecordedAttempt>), WorkflowError> {
        let mut code = Code::new(receipt, self.sensitive_paths());
        self.reconcile_review(&mut review, open, &mut code, ledger)?;
        let threshold = receipt.blocking_severity;
        review.count_blocking(threshold)?;
        let policy = &self.input.policy.document;
        let limit = policy.remediation.settle_calls;
        if limit == 0
            || review.same_adapter_review.is_some()
            || (providers.is_empty() && policy.team.is_none())
        {
            return Ok((review, None));
        }
        let (used, mut judged) = self.budget()?;
        if used >= u32::from(limit) {
            return Ok((review, None));
        }
        let eligible: Vec<_> = review
            .structured()
            .filter(|row| {
                let base = identity(&row.id);
                (providers.contains(base)
                    || (discussion.carried(&row.id) && !row.reviewers.is_empty()))
                    && row.blocks(threshold)
                    && row.details.severity <= Severity::Minor
                    && !ledger.sensitive.contains(base)
                    && !review.owner_choices.contains_key(&row.id)
                    && code.anchored(row)
                    && judged.insert(base.to_owned())
            })
            .collect();
        if eligible.is_empty() {
            return Ok((review, None));
        }
        let prompt = self.judge_prompt(
            patch,
            guidance,
            &prompts::data(&serde_json::to_string(&eligible)?),
        )?;
        if prompt.len() > MAX_INPUT_BYTES {
            return Ok((review, None));
        }
        let ids: BTreeSet<_> = eligible.into_iter().map(|row| row.id.clone()).collect();
        let (attempt, opened) = self.ask_judge(
            reviewer,
            &prompt,
            &ids,
            &receipt.handoff.details().tested,
            false,
        )?;
        self.check_owner()?;
        let input = ReviewInput {
            result: &attempt,
            reviewed_context: &opened,
            ..*receipt
        };
        let reply = self.judge_reply(&input)?;
        let verdicts = collect_reply(reply, &ids, &mut review, &input, ledger);
        code.classify(&review, ledger);
        discussion.critic(self, &review, attempt.id, &verdicts);
        apply(&mut review, verdicts, &input, patch, &mut code, ledger);
        let owner = if used + 1 < u32::from(limit) && policy.team.is_some() {
            self.topic_review(
                reviewer,
                receipt,
                (patch, guidance),
                &mut review,
                ledger,
                discussion,
            )?
        } else {
            None
        };
        review.count_blocking(threshold)?;
        Ok((review, Some(owner.unwrap_or(attempt))))
    }

    fn judge_prompt(
        &self,
        patch: &str,
        guidance: &str,
        findings: &str,
    ) -> Result<String, WorkflowError> {
        let policy = self.input.policy;
        let mut agent = policy
            .bound_agent(super::Role::Review)?
            .map(crate::agent::Agent::prompt)
            .unwrap_or_default();
        if policy.review_with_files() {
            agent.push_str(prompts::REVIEW_FILE_ACCESS);
        }
        let mut prompt = policy.document.prompts.render(
            prompts::SETTLE,
            &[
                ("agent", &agent),
                ("task", &prompts::data(self.input.task)),
                ("findings", findings),
                ("patch", &prompts::data(patch)),
            ],
        )?;
        prompt.push_str(guidance);
        Ok(prompt)
    }

    fn judge_reply(&self, input: &ReviewInput<'_>) -> Result<Option<ReviewOutput>, WorkflowError> {
        let reply = decode(self.input, input.result.output());
        if let Err(WorkflowError::Secret(error)) = &reply {
            error.incident(
                &self.input.state_dir.join(self.review_directory()),
                input.handoff.details().tested.as_str(),
            )?;
        }
        reply
    }

    fn ask_judge(
        &self,
        reviewer: &mut impl Adapter,
        prompt: &str,
        ids: &BTreeSet<String>,
        revision: &super::Revision,
        topic: bool,
    ) -> Result<(RecordedAttempt, Vec<InstructionSource>), WorkflowError> {
        let artifacts = self.input.state_dir.join(self.review_directory());
        let mut isolated;
        let (adapter, copy) = if self.input.policy.review_with_files() {
            isolated = reviewer
                .context_reviewer()
                .map_err(|e| WorkflowError::ReviewHeld(e.to_string()))?;
            (
                &mut isolated,
                Some(ReviewCopy::new(
                    self.checkout.path(),
                    revision,
                    &artifacts,
                    self.cancel,
                )?),
            )
        } else {
            (reviewer, None)
        };
        let directory = copy.as_ref().map_or(self.checkout.path(), ReviewCopy::path);
        adapter.require_verdicts(true);
        let result = self.review_attempt(
            adapter,
            directory,
            prompt,
            Some("settle".into()),
            Some(ids.iter().map(|id| identity(id).to_owned()).collect()),
        );
        adapter.require_verdicts(false);
        let mut files = Vec::new();
        let opened = if let Some(copy) = copy {
            let opened = review_team::opened_files(
                Some(&copy),
                &mut files,
                result.as_ref().ok().map(|a| a.id),
                adapter.take_review_reads(),
            );
            copy.remove()?;
            let name = if topic {
                "topic-files.json"
            } else {
                "settle-files.json"
            };
            write_record(&artifacts.join(name), &files)?;
            opened?
        } else {
            Vec::new()
        };
        Ok((result?, opened))
    }
}

fn decode(input: &Inputs<'_>, text: &str) -> Result<Option<ReviewOutput>, WorkflowError> {
    let scanner = input.scanner();
    scanner.check("settle", text)?;
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Ok(None);
    };
    let mut stack = vec![&value];
    while let Some(item) = stack.pop() {
        match item {
            serde_json::Value::String(s) => scanner.check("settle", s)?,
            serde_json::Value::Object(map) => stack.extend(map.values()),
            serde_json::Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    // Serde also accepts positional arrays for structs. Require the exact
    // object shape and parse the original text to detect duplicate fields.
    if let Ok(report) = serde_json::from_str::<ReviewOutput>(text)
        && report.resolutions.is_none()
        && report.criteria.is_none()
        && serde_json::to_value(&report)? == value
    {
        return Ok(Some(report));
    }
    // Bad verdicts cannot erase independently reported new problems.
    let findings = value["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect();
    Ok(Some(ReviewOutput {
        summary: String::new(),
        findings,
        criteria: None,
        resolutions: None,
        verdicts: None,
        variants: Vec::new(),
    }))
}

fn collect_reply(
    reply: Option<ReviewOutput>,
    ids: &BTreeSet<String>,
    review: &mut Findings,
    input: &ReviewInput<'_>,
    ledger: &mut Ledger,
) -> BTreeMap<String, Verdict> {
    let mut verdicts = BTreeMap::new();
    if let Some(report) = reply {
        let mut seen = BTreeMap::new();
        for item in report.findings {
            let mut row = RecordedFinding::from_report(item, |path| {
                input
                    .handoff
                    .details()
                    .changed_files
                    .iter()
                    .any(|f| f == path)
                    || input.reviewed_context.iter().any(|f| f.path == path)
            });
            let base = row.id.clone();
            let before = review.dismissed.len();
            review.dismissed.retain(|d| identity(&d.finding.id) != base);
            loop {
                row.id.clone_from(&base);
                row.distinguish(&mut seen);
                if !review.structured().any(|f| f.id == row.id) {
                    break;
                }
            }
            if review.dismissed.len() != before {
                ledger.reasons.insert(row.id.clone(), REPORTED_AGAIN.into());
            }
            ledger.fixed.retain(|f| f.id != row.id);
            review.findings.push(Finding::Structured(row));
        }
        if let Some(rows) = report.verdicts {
            for row in &rows {
                if row.sensitive && ids.contains(&row.id) {
                    ledger.sensitive.insert(identity(&row.id).to_owned());
                }
            }
            if rows.len() == ids.len() {
                verdicts = rows.into_iter().map(|v| (v.id.clone(), v)).collect();
                if verdicts.keys().eq(ids.iter()) {
                    return verdicts;
                }
                verdicts.clear();
            }
        }
    }
    for id in ids {
        ledger
            .reasons
            .insert(id.clone(), "Invalid or incomplete verdicts.".into());
    }
    verdicts
}

fn apply(
    review: &mut Findings,
    mut verdicts: BTreeMap<String, Verdict>,
    input: &ReviewInput<'_>,
    patch: &str,
    code: &mut Code<'_>,
    ledger: &mut Ledger,
) {
    review.findings.retain(|item| {
        let Finding::Structured(row) = item else {
            return true;
        };
        let Some(verdict) = verdicts.remove(&row.id) else {
            return true;
        };
        let reason = if verdict.reason.trim().is_empty() {
            "Missing reason.".to_owned()
        } else if verdict.judgment == Judgment::OwnerChoice {
            review.owner_choices.insert(row.id.clone(), verdict.reason);
            return true;
        } else if verdict.judgment == Judgment::Defect {
            verdict.reason
        } else if ledger.sensitive.contains(identity(&row.id)) {
            "Sensitive finding.".to_owned()
        } else if let Err(reason) = code.verify(row, &verdict.evidence, input, patch, ledger) {
            reason.to_owned()
        } else {
            review.dismissed.push(Dismissal {
                finding: row.clone(),
                judge_attempt: input.result.id,
                revision: input.handoff.details().tested.as_str().to_owned(),
                reason: verdict.reason,
                evidence: verdict.evidence,
            });
            return false;
        };
        ledger.reasons.insert(row.id.clone(), reason);
        true
    });
}
