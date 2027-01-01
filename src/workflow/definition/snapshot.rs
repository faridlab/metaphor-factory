//! Read only the workflow and evidence needed for the console. A missing
//! checkpoint or artifact must never select a different catalogue version.
use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, ensure};
use rusqlite::OptionalExtension;
use serde_json::Value;

use super::{File, SHIPPED, digest};
use crate::{
    audit::RunAudit,
    clean::read_evidence,
    gates::GateRecord,
    integration::IntegrationReceipt,
    run::RunStatus,
    secret_scan::Scanner,
    store::{self, Store},
};

#[derive(Default)]
pub struct Snapshot {
    pub workflow: Value,
    pub plan: Value,
    pub gates: BTreeMap<String, (String, Option<String>)>,
    pub hold: Option<String>,
    pub dependency_hold: bool,
    pub integrated: bool,
}

impl Store {
    /// Read the original execution plan and the current round's receipts.
    ///
    /// # Errors
    /// Returns an error for inaccessible state or conflicting saved identities.
    pub fn workflow_snapshot(&self, audit: &RunAudit) -> Result<Snapshot> {
        let id = audit.run.id.get();
        let version = store::schema_version(&self.connection)?;
        let mut view = Snapshot::default();
        if version >= store::CONTROL_VERSION {
            view.hold = self
                .connection
                .query_row(
                    "SELECT hold_reason FROM queue_entries WHERE run_id=?1",
                    [id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
        }
        if audit.run.status == RunStatus::ReportReady {
            // Reports save only the digest. Use a shipped file only on an exact match.
            let hash: String = self.connection.query_row(
                "SELECT json_extract(document,'$.workflow') FROM local_reports WHERE run_id=?1",
                [id],
                |row| row.get(0),
            )?;
            for source in SHIPPED {
                if hash == digest(source.as_bytes()) {
                    view.workflow = File::parse((*source).into(), None, None)?.show();
                    break;
                }
            }
            return Ok(view);
        }
        let root = self.state_dir()?;
        let dir = root.join(format!("artifacts/run-{id}"));
        if let Ok(bytes) = read_evidence(root, &dir.join("plan.json")) {
            view.plan = serde_json::from_slice(&bytes)?;
            Scanner::default().check("plan.json", &view.plan.to_string())?;
            view.workflow = view.plan["workflow"].clone();
        }
        let mut revision = None;
        if version >= store::CHECKPOINT_VERSION {
            view.dependency_hold = self.has_dependency_hold(audit.run.id)?;
            if let Some((inputs, tested)) = self
                .connection
                .query_row(
                    "SELECT inputs,json_extract(progress,'$[0].implementation.tested')
                 FROM run_checkpoints WHERE run_id=?1",
                    [id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .optional()?
            {
                let saved: Value = serde_json::from_str(&inputs)?;
                if let Some(text) = saved["workflow definition"].as_str() {
                    let file = File::parse(text.into(), None, saved["workflow sha256"].as_str())?;
                    ensure!(
                        view.workflow.is_null() || view.workflow["sha256"] == file.sha256,
                        "inconsistent workflow snapshot"
                    );
                    view.workflow = file.show();
                }
                if !view.plan.is_null() && !saved["policy digest"].is_null() {
                    ensure!(
                        view.plan["policy"] == saved["policy digest"],
                        "inconsistent plan"
                    );
                }
                revision = tested;
            }
        }
        for decision in &audit.gate_decisions {
            if revision
                .as_ref()
                .is_none_or(|rev| rev == &decision.revision)
            {
                view.gates.insert(
                    decision.gate.clone(),
                    (decision.outcome.clone(), decision.reason.clone()),
                );
            }
        }
        if !view.plan.is_null() {
            view.receipts(root, &dir, audit, revision.as_deref());
            if version >= store::TELEMETRY_VERSION
                && audit.run.status == RunStatus::Checking
                && let Some(attempt) = audit.attempts.last()
            {
                let mut query = self.connection.prepare(
                    "SELECT d.summary FROM attempt_events e JOIN event_details d ON d.event_id=e.id
                     WHERE e.attempt_id=?1 AND e.name IN ('gate_started','gate_finished')
                     GROUP BY d.summary HAVING max(CASE WHEN e.name='gate_started' THEN e.id END)
                     > coalesce(max(CASE WHEN e.name='gate_finished' THEN e.id END),0)",
                )?;
                for gate in query.query_map([attempt.id], |row| row.get::<_, String>(0))? {
                    view.gates
                        .entry(gate?)
                        .or_insert_with(|| ("running".into(), None));
                }
            }
        }
        Ok(view)
    }
}

impl Snapshot {
    fn receipts(&mut self, root: &Path, dir: &Path, audit: &RunAudit, revision: Option<&str>) {
        let round = audit.attempts.iter().rev().find_map(|a| a.round);
        let current = round.map_or_else(|| dir.to_owned(), |n| dir.join(format!("round-{n}")));
        let read = |path: &Path| read_evidence(root, path).ok();
        self.integrated = read(&dir.join("integration.json"))
            .and_then(|bytes| serde_json::from_slice::<IntegrationReceipt>(&bytes).ok())
            .is_some_and(|receipt| {
                audit
                    .approvals
                    .iter()
                    .any(|a| a.revision == receipt.revision.as_str())
            });
        if let Some(bytes) = read(&current.join("browser-skipped.json"))
            && let Ok(skip) = serde_json::from_slice::<Value>(&bytes)
            && skip["policy"] == self.plan["policy"]
            && revision.is_none_or(|r| skip["revision"] == r)
        {
            self.gates.insert(
                "browser".into(),
                ("skipped".into(), Some("no interface paths changed".into())),
            );
        }
        let count = self.plan["steps"].as_array().map_or(0, Vec::len).min(256);
        for path in (0..count)
            .map(|i| current.join(format!("gate-{i}.json")))
            .chain([dir.join("completion.json")])
        {
            let Some(bytes) = read(&path) else { continue };
            let Ok(record) = serde_json::from_slice::<GateRecord>(&bytes) else {
                continue;
            };
            if revision.is_some_and(|r| r != record.revision.as_str())
                || record.cancelled()
                || (record.diagnostics.is_some()
                    && self.plan["policy"]
                        .as_str()
                        .is_some_and(|p| !record.bound_to(p)))
            {
                continue;
            }
            let outcome = crate::workflow::repair::outcome_name(record.outcome);
            let reason = record
                .diagnostics
                .and_then(|d| d.failure_reason)
                .and_then(|failure| serde_json::to_value(failure).ok())
                .and_then(|v| v.as_str().map(|s| s.replace('_', " ")));
            self.gates
                .entry(record.name)
                .or_insert_with(|| (outcome.into(), reason));
        }
    }
}
