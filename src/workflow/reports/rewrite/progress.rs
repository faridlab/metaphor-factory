use std::{collections::BTreeMap, path::Path};

use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};

use super::{Inventory, RunId, Store, Value, json};
use crate::{
    approval::{ApprovalError, ReviewInput, verify_checkout},
    clean,
    gates::GateRecord,
    git,
    handoff::{GateOutcome, Revision},
    review::{Findings, Proof},
    run::RunStatus,
    workflow::digest,
};

fn integrated(source: &Path, revision: &str, into: &str) -> Result<(), git::GitError> {
    git::output(
        source,
        &[
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            revision,
            into,
        ],
    )
    .map(drop)
}

struct Receipt {
    run: RunId,
    revision: String,
    worktree: String,
    review: String,
    gates: String,
    approved: bool,
}

impl Receipt {
    fn read(&self, store: &Store, source: &Path) -> Result<Findings> {
        store.ensure_current(self.run)?;
        let worktree = Path::new(&self.worktree);
        if worktree.try_exists()? {
            verify_checkout(worktree, &self.revision)?;
        } else {
            // A cleaned worktree is fine once the project contains its commit.
            integrated(source, &self.revision, "HEAD")?;
        }
        let state = store.state_dir()?;
        let root = state.join(format!("artifacts/run-{}", self.run.get()));
        let bytes = clean::read_evidence(state, &root.join("review-details.json"))?;
        ensure!(digest(&bytes) == self.review, "review changed");
        let review: Findings = serde_json::from_slice(&bytes)?;
        let evidence = store.review_criteria(self.run)?;
        ensure!(
            serde_json::to_value(&review.criteria)? == serde_json::to_value(evidence)?,
            "criterion evidence changed"
        );
        let files: BTreeMap<String, String> = serde_json::from_str(&self.gates)?;
        ensure!(!files.is_empty(), "missing gate evidence");
        for (path, expected) in files {
            let path = state.join(path);
            ensure!(path.starts_with(&root), "gate outside run");
            let data = clean::read_evidence(state, &path)?;
            ensure!(digest(&data) == expected, "gate receipt changed");
            let record: GateRecord = serde_json::from_slice(&data)?;
            ensure!(
                record.revision.as_str() == self.revision,
                "gate revision changed"
            );
        }
        Ok(review)
    }
}

impl Store {
    // Pin the actual runner receipts when the final review is saved.
    pub(crate) fn seal_rewrite_gates(
        &self,
        run: RunId,
        input: &ReviewInput<'_>,
    ) -> Result<(), ApprovalError> {
        let fallback: Option<String> = self
            .connection
            .query_row(
                "SELECT old_gate FROM rewrite_runs WHERE run_id=?1 AND operator IS NULL",
                [run.get()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(fallback) = fallback else {
            return Ok(());
        };
        if !input.gates.iter().any(|g| g.name == fallback) {
            return Err(ApprovalError::Evidence);
        }
        let mut files = BTreeMap::new();
        for record in input.gates {
            let item = input
                .handoff
                .details()
                .evidence
                .iter()
                .find(|item| item.gate == record.name)
                .ok_or(ApprovalError::Evidence)?;
            if !record.bound_to(input.policy) || record.outcome != GateOutcome::Passed {
                return Err(ApprovalError::Evidence);
            }
            files.insert(&item.artifact, digest(&serde_json::to_vec_pretty(record)?));
        }
        self.connection.execute(
            "UPDATE rewrite_runs SET receipts=?2 WHERE run_id=?1",
            params![run.get(), serde_json::to_string(&files)?],
        )?;
        Ok(())
    }

    fn current_receipt(&self, run: RunId) -> Result<Receipt> {
        Ok(self.connection.query_row(
            "SELECT v.revision,v.worktree,c.review_digest,w.receipts,a.run_id IS NOT NULL
             FROM rewrite_runs w JOIN reviews v ON v.run_id=w.run_id AND v.policy=w.policy
             JOIN attempts t ON t.id=v.attempt_id AND t.run_id=v.run_id AND t.role='review' AND t.status='completed'
             JOIN runs u ON u.id=v.run_id AND u.status IN ('awaiting_approval','changes_required','approved')
             JOIN run_checkpoints c ON c.run_id=v.run_id
             JOIN run_acceptance x ON x.run_id=v.run_id AND x.attempt_id=v.attempt_id
             LEFT JOIN approvals a ON a.run_id=v.run_id AND a.attempt_id=v.attempt_id
                AND a.policy=v.policy AND a.revision=v.revision
             WHERE v.run_id=?1 AND v.attempt_id=(SELECT max(id) FROM attempts WHERE run_id=?1)
                AND x.evidence IS NOT NULL AND w.base=json_extract(c.inputs,'$.\"base revision\"')
                AND v.policy=json_extract(c.inputs,'$.\"policy digest\"')",
            [run.get()],
            |row| {
                Ok(Receipt {
                    run,
                    revision: row.get(0)?,
                    worktree: row.get(1)?,
                    review: row.get(2)?,
                    gates: row.get(3)?,
                    approved: row.get(4)?,
                })
            },
        )?)
    }

    fn progress(
        &self,
        report: RunId,
        list: &Inventory,
        removal: Option<(&Revision, Option<&crate::presence::Settings>)>,
    ) -> Result<Value> {
        let approved = list.approved()?;
        let source = self.report_source(report)?;
        let mut latest = BTreeMap::new();
        let mut query = self.connection.prepare(
            "SELECT run_id,ids FROM rewrite_runs WHERE report_id=?1 AND hash=?2 AND operator IS NULL ORDER BY run_id")?;
        let bindings = query
            .query_map(params![report.get(), list.report["hash"].as_str()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
        for binding in bindings {
            let (number, ids) = binding?;
            for id in serde_json::from_str::<Vec<String>>(&ids)? {
                latest.insert(id, number);
            }
        }

        let mut rows = Vec::new();
        let mut proven = 0_usize;
        let mut decided = 0_usize;
        let mut cache = BTreeMap::new();
        for item in &list.items {
            let mut row = json!({"id":item.id,"criterion":item.criterion(),"status":"open"});
            if approved && item.proposal == "drop" {
                row["status"] = json!("decided");
                decided += 1;
            } else if approved && let Some(&number) = latest.get(&item.id) {
                let run = RunId::new(number)?;
                row["run"] = json!(number);
                // Never fall back to a previous proof if the latest run lost its evidence.
                let review = cache.entry(number).or_insert_with(|| {
                    let receipt = self.current_receipt(run).ok()?;
                    if let Some((base, settings)) = removal {
                        if !receipt.approved {
                            return None;
                        }
                        self.check_presence(run, &receipt.revision, settings).ok()?;
                        integrated(&source, &receipt.revision, base.as_str()).ok()?;
                    }
                    Some((receipt.read(self, &source).ok()?, receipt.revision))
                });
                if let Some((details, revision)) = review
                    && let Some(proof) = details.criteria.get(&item.criterion())
                    && proof.text == item.statement()
                    && !matches!(proof.evidence, Proof::NotProven {})
                {
                    row["status"] = json!("proven");
                    row["revision"] = json!(revision);
                    row["evidence"] = json!(proof.evidence);
                    proven += 1;
                }
            }
            rows.push(row);
        }
        Ok(json!({"items":rows,"proven":proven,"decided":decided,"open":rows.len()-proven-decided}))
    }

    /// List the latest verified progress for each behaviour.
    ///
    /// # Errors
    /// Requires a current rewrite report and readable run bindings.
    pub fn rewrite_progress(&self, report: RunId) -> Result<Value> {
        let mut table = self.progress(report, &self.inventory(report)?, None)?;
        let mut query = self.connection.prepare(
            "SELECT run_id,operator,created_at,base FROM rewrite_runs
             WHERE report_id=?1 AND operator IS NOT NULL ORDER BY run_id",
        )?;
        let removals = query
            .query_map([report.get()], |r| {
                Ok(
                    json!({"run":r.get::<_,i64>(0)?, "operator":r.get::<_,String>(1)?,
                "at":r.get::<_,String>(2)?, "base":r.get::<_,String>(3)?}),
                )
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        table["removals"] = json!(removals);
        Ok(table)
    }

    pub(super) fn ready_for_removal(
        &self,
        report: RunId,
        list: &Inventory,
        base: &Revision,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<()> {
        ensure!(
            self.progress(report, list, Some((base, settings)))?["open"] == 0,
            "removal requires current proof and integrated, approved runs for every retained item"
        );
        Ok(())
    }

    /// Authorize one separate removal run on an exact integration revision.
    ///
    /// # Errors
    /// Rejects stale lists, unintegrated proofs, open items and reused run IDs.
    pub fn approve_removal(
        &self,
        report: RunId,
        run: RunId,
        hash: &str,
        base: &Revision,
        operator: &str,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<()> {
        let _lease = self.lock_workflow(run)?;
        let tx = self.connection.unchecked_transaction()?;
        self.ensure_current(run)?;
        ensure!(
            self.run(run)?.status == RunStatus::Registered,
            "use a new removal run"
        );
        let list = self.approved_inventory(report, hash)?;
        super::super::unchanged(&self.report_source(report)?, base)?;
        self.ready_for_removal(report, &list, base, settings)?;
        tx.execute(
            "INSERT INTO rewrite_runs(run_id,report_id,hash,base,ids,operator)
            VALUES(?1,?2,?3,?4,'[]',?5)",
            params![
                run.get(),
                report.get(),
                hash,
                base.as_str(),
                self.approval_operator(operator)?
            ],
        )?;
        crate::history::append(
            &tx,
            &crate::history::Entry::run("removal-approval", run)
                .revision(base.as_str())
                .decision("approved")
                .details(serde_json::json!({"operator":operator,"report":report,"digest":hash})),
        )?;
        tx.commit()?;
        Ok(())
    }
}
