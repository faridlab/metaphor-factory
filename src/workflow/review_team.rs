//! Independent, named passes using the already authorized review provider.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::review_copy::ReviewCopy;
use super::review_passes::{Pass, Plan};
use super::review_saved::{Key, Saved, prompt_digest};
use super::{
    Adapter, ExecutionError, Findings, MAX_INPUT_BYTES, RecordedAttempt, Request, Role, Round,
    StoreError, WorkflowError,
};
use crate::acceptance::SYNTHESIS;
use crate::approval::checked_review;
use crate::context::{InstructionSource, Snapshot};
use crate::review::{Finding, RecordedFinding, ReportedFinding, ResolutionStatus, ReviewOutput};
use crate::store::reviews::Job;

type Reply = (RecordedAttempt, Vec<String>);

fn focus(name: &str) -> String {
    format!("Review focus: {name}. Check all requirements independently.\n\n")
}

pub(super) fn overhead(names: &[String]) -> usize {
    names
        .iter()
        .map(|name| focus(name).len())
        .max()
        .unwrap_or(0)
}

pub(super) struct Team<'a> {
    pub saved: &'a mut Saved,
    pub advisory: std::ops::Range<usize>,
    pub snapshot: &'a Snapshot,
    pub discussion: &'a mut super::team::Discussion,
    pub plan: &'a Plan<'a>,
    pub directory: &'a Path,
    pub copy: Option<&'a ReviewCopy>,
    pub files: &'a mut Vec<serde_json::Value>,
}

pub(super) fn opened_files(
    copy: Option<&ReviewCopy>,
    files: &mut Vec<serde_json::Value>,
    attempt: Option<i64>,
    reads: Vec<String>,
) -> Result<Vec<InstructionSource>, WorkflowError> {
    let mut sources = Vec::new();
    if let Some(copy) = copy {
        for value in reads {
            sources.push(copy.opened(&value).ok_or_else(|| {
                WorkflowError::ReviewHeld(
                    "reviewer reported a read outside the filtered files".into(),
                )
            })?);
        }
        let opened: Vec<_> = sources.iter().map(|file| &file.path).collect();
        files.push(serde_json::json!({"attempt":attempt,"opened":opened}));
    }
    Ok(sources)
}

impl Team<'_> {
    pub(super) fn checked(
        &mut self,
        round: &Round<'_>,
        (attempt, reads): Reply,
        key: Option<&Key>,
    ) -> Result<Pass, WorkflowError> {
        let opened = opened_files(self.copy, self.files, Some(attempt.id), reads)?;
        let report = checked_review(
            round.input.scanner(),
            attempt.output(),
            self.snapshot.decision_selection(),
        )?;
        if let Some(key) = key {
            self.saved.store(round, key, &attempt, &opened)?;
        }
        Ok(Pass {
            attempt,
            opened,
            report,
            sources: Vec::new(),
        })
    }
}

impl Round<'_> {
    fn independent_reviews(
        &self,
        reviewer: &dyn Adapter,
        team: &mut Team<'_>,
        prompt: &str,
        label: Option<&str>,
    ) -> Result<Vec<Pass>, WorkflowError> {
        let names = &self.input.policy.document.parallel.reviewers;
        let mut calls = Vec::new();
        for name in names {
            let key = Key {
                label: label.map_or_else(|| name.clone(), |pass| format!("{name} {pass}")),
                prompt: prompt_digest(&focus(name), prompt, &team.advisory),
            };
            let reply = if label == Some(SYNTHESIS) {
                None
            } else {
                team.saved.take(self, &key, team.copy)?
            };
            calls.push((key, reply));
        }
        if label.is_none() || label == Some(SYNTHESIS) {
            team.saved.finish_groups(self)?;
        }
        // A later failed judge can leave every name available but none able
        // to serve as the latest receipt required for approval.
        if label.is_none() && calls.iter().all(|(_, reply)| reply.is_some()) {
            let latest: i64 = self
                .store
                .connection
                .query_row(
                    "SELECT max(id) FROM attempts WHERE run_id=?1",
                    [self.input.run.get()],
                    |row| row.get(0),
                )
                .map_err(StoreError::from)?;
            if !calls
                .iter()
                .any(|(_, reply)| reply.as_ref().is_some_and(|(a, _)| a.id == latest))
                && let Some((_, reply)) = calls.last_mut()
                && let Some((attempt, _)) = reply.take()
            {
                team.saved.reject(
                    self,
                    attempt.id,
                    "a newer attempt requires a fresh final receipt",
                )?;
            }
        }
        let mut replies = Vec::new();
        let mut fresh = Vec::new();
        for (index, (key, reply)) in calls.into_iter().enumerate() {
            if let Some(reply) = reply {
                self.reuse_pass(reply.0.id, &format!("{}{prompt}", focus(&names[index])))?;
                replies.push(Some(team.checked(self, reply, None)?));
            } else {
                fresh.push((index, key));
                replies.push(None);
            }
        }
        if !fresh.is_empty() {
            self.fresh_reviews(reviewer, team, prompt, label, &fresh, &mut replies)?;
        }
        replies
            .into_iter()
            .map(|reply| reply.ok_or(WorkflowError::ReviewMismatch))
            .collect()
    }

    fn review_version(&self, reviewer: &dyn Adapter) -> Result<String, StoreError> {
        let timeout = self.input.policy.agent_timeout(Role::Review);
        self.store.check_pause(
            reviewer.account(),
            crate::limits::clock(&self.store.connection)?,
        )?;
        let capabilities = crate::provider::probe_for_run(reviewer, timeout, self.cancel)
            .map_err(StoreError::Execution)?;
        capabilities
            .require(Role::Review)
            .map_err(ExecutionError::from)
            .map_err(StoreError::Execution)?;
        if let Some(selection) = self.input.policy.model(Role::Review) {
            selection
                .check_version(&capabilities.version)
                .map_err(ExecutionError::from)
                .map_err(StoreError::Execution)?;
        }
        Ok(capabilities.version)
    }

    fn fresh_reviews(
        &self,
        reviewer: &dyn Adapter,
        team: &mut Team<'_>,
        prompt: &str,
        label: Option<&str>,
        fresh: &[(usize, Key)],
        replies: &mut [Option<Pass>],
    ) -> Result<(), WorkflowError> {
        let directory = team.directory;
        let policy = self.input.policy;
        let settings = &policy.document.parallel;
        let run = self.input.run;
        let _lock = self.store.lock_attempt(run)?;
        let timeout = policy.agent_timeout(Role::Review);
        let width = self.store.review_width(
            self.input.source,
            reviewer,
            fresh.len(),
            settings.reservation.is_some(),
        )?;
        for batch in fresh.chunks(width) {
            self.check_owner()?;
            let version = self.review_version(reviewer)?;
            let mut jobs = Vec::new();
            let mut reserve = || -> Result<(), WorkflowError> {
                for (index, key) in batch {
                    let name = &settings.reviewers[*index];
                    let prompt = format!("{}{prompt}", focus(name));
                    if prompt.len() > MAX_INPUT_BYTES {
                        return Err(policy.review_limit(WorkflowError::ReviewHeld(
                            "combined findings exceed the 256 KiB review prompt limit".into(),
                        )));
                    }
                    self.input.scanner().check("review prompt", &prompt)?;
                    self.check_owner()?;
                    policy.recheck_skills(Role::Review)?;
                    let mut options = self.review_options(label);
                    options.review_pass = Some(key.label.clone());
                    jobs.push(self.store.reserve_review(
                        run,
                        reviewer,
                        &Request {
                            role: Role::Review,
                            checkout: directory,
                            prompt: &prompt,
                        },
                        timeout,
                        options,
                        (&version, settings.reservation),
                    )?);
                }
                self.check_owner()
            };
            if let Err(error) = reserve() {
                self.store.abandon_reviews(&jobs)?;
                return Err(error);
            }
            let (results, owner) = self.batch(jobs, Job::run);
            let mut failure = None;
            let mut invalid = None;
            for ((index, key), result) in batch.iter().zip(results) {
                let save = (label != Some(SYNTHESIS)).then_some(key);
                let checked = self
                    .store
                    .finish_review_pass(run, reviewer, directory, result)
                    .map_err(WorkflowError::from)
                    .and_then(|reply| team.checked(self, reply, save));
                match checked {
                    Ok(pass) => replies[*index] = Some(pass),
                    Err(error @ WorkflowError::Store(_)) => {
                        if error.unconfirmed_stop()
                            || failure.as_ref().is_none_or(WorkflowError::cancelled)
                        {
                            failure = Some(error);
                        }
                    }
                    Err(error) => {
                        invalid.get_or_insert(error);
                    }
                }
            }
            if let Some(error) = failure
                && (!error.cancelled() || owner.is_ok())
            {
                return Err(error);
            }
            owner?;
            if let Some(error) = invalid {
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn team_pass(
        &self,
        reviewer: &dyn Adapter,
        team: &mut Team<'_>,
        prompt: &str,
        label: Option<&str>,
        part: Option<&str>,
    ) -> Result<Pass, WorkflowError> {
        let replies = self.independent_reviews(reviewer, team, prompt, label)?;
        let mut combined: Option<Pass> = None;
        let mut joined = Joined::default();
        for (
            name,
            Pass {
                attempt,
                opened,
                mut report,
                ..
            },
        ) in self
            .input
            .policy
            .document
            .parallel
            .reviewers
            .iter()
            .zip(replies)
        {
            // Validate every claim against this pass before merging evidence.
            self.history
                .observe(&report, &mut BTreeSet::new(), |_| true)?;
            self.pass_evidence(team.plan, &attempt, &report, team.snapshot, &opened, part)?;
            team.discussion.observe(
                name,
                attempt.id,
                &report,
                self.input.policy.document.review.blocking_severity,
            );
            joined.add(
                std::mem::take(&mut report.findings)
                    .into_iter()
                    .map(|item| (item, vec![name.clone()])),
            );
            if let Some(pass) = &mut combined {
                if attempt.id > pass.attempt.id {
                    pass.attempt = attempt;
                }
                pass.opened.extend(opened);
                merge(&mut pass.report, report);
            } else {
                combined = Some(Pass {
                    attempt,
                    opened,
                    report,
                    sources: Vec::new(),
                });
            }
        }
        let mut pass = combined.ok_or(WorkflowError::ReviewMismatch)?;
        pass.report.findings = joined.findings;
        pass.report.variants = joined.variants;
        pass.sources = joined.sources;
        Ok(pass)
    }

    pub(super) fn attribute(
        &self,
        mut review: Findings,
        sources: Vec<Vec<String>>,
    ) -> Result<(Findings, Option<String>), WorkflowError> {
        let names = &self.input.policy.document.parallel.reviewers;
        if names.is_empty() {
            return Ok((review, None));
        }
        let mut unique: BTreeMap<_, _> = names.iter().map(|name| (name.as_str(), 0_u32)).collect();
        // evaluate_review appends provider findings after all runner checks.
        let mut rows = review.findings.iter_mut().rev();
        for reporters in sources.into_iter().rev() {
            let Some(Finding::Structured(row)) = rows.next() else {
                return Err(WorkflowError::ReviewMismatch);
            };
            if let [only] = reporters.as_slice() {
                *unique
                    .get_mut(only.as_str())
                    .ok_or(WorkflowError::ReviewMismatch)? += 1;
            }
            row.reviewers = reporters;
        }
        Ok((review, Some(serde_json::to_string(&unique)?)))
    }
}

fn merge(report: &mut ReviewOutput, other: ReviewOutput) {
    report.summary.push('\n');
    report.summary.push_str(&other.summary);
    if let (Some(rows), Some(extra)) = (&mut report.criteria, other.criteria) {
        for row in extra {
            if let Some(saved) = rows.iter_mut().find(|saved| saved.id == row.id) {
                saved.evidence = std::cmp::min(saved.evidence.clone(), row.evidence);
            }
        }
    }
    if let (Some(rows), Some(extra)) = (&mut report.resolutions, other.resolutions) {
        for row in extra {
            if row.status == ResolutionStatus::StillOpen
                && let Some(saved) = rows.iter_mut().find(|saved| saved.id == row.id)
            {
                saved.status = ResolutionStatus::StillOpen;
            }
        }
    }
}

#[derive(Default)]
struct Joined {
    variants: Vec<RecordedFinding>,
    positions: BTreeMap<String, usize>,
    findings: Vec<ReportedFinding>,
    sources: Vec<Vec<String>>,
}

impl Joined {
    fn add(&mut self, items: impl IntoIterator<Item = (ReportedFinding, Vec<String>)>) {
        let mut seen = BTreeMap::new();
        for (item, names) in items {
            let mut row = RecordedFinding::from_report(item, |_| false);
            row.distinguish(&mut seen);
            if let Some(&index) = self.positions.get(&row.id) {
                let saved = &mut self.findings[index];
                saved.severity = saved.severity.max(row.details.severity);
                self.variants.push(row);
                for name in names {
                    if !self.sources[index].contains(&name) {
                        self.sources[index].push(name);
                    }
                }
            } else {
                self.positions.insert(row.id, self.findings.len());
                self.findings.push(row.details);
                self.sources.push(names);
            }
        }
    }
}

// Synthesis can repeat a group finding. Use the same occurrence numbers as
// the final receipt and restore policy order even across different groups.
pub(super) fn merge_groups(
    result: &mut Pass,
    reports: Vec<ReviewOutput>,
    sources: Vec<Vec<Vec<String>>>,
    names: &[String],
) {
    let mut joined = Joined::default();
    for (report, labels) in reports.into_iter().zip(sources) {
        result.report.variants.extend(report.variants);
        joined.add(report.findings.into_iter().zip(labels));
    }
    joined.add(
        std::mem::take(&mut result.report.findings)
            .into_iter()
            .zip(std::mem::take(&mut result.sources)),
    );
    for labels in &mut joined.sources {
        labels.sort_by_key(|label| names.iter().position(|name| name == label));
    }
    result.report.variants.extend(joined.variants);
    result.report.findings = joined.findings;
    result.sources = joined.sources;
}
