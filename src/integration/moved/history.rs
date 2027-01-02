use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{Decision, RunId, Store};
use crate::store::{RECHECK_VERSION, StoreError};

pub(super) fn earlier(store: &Store, run: RunId, attempt: i64) -> Result<Option<i64>> {
    // Queued targets live in the saved request. Direct runs use run_controls.
    let mut query = store.connection.prepare(&format!(
        "WITH targets(run_id,workspace,project) AS (
             SELECT r.id, {} FROM runs r
             LEFT JOIN queue_entries q ON q.run_id=r.id
             LEFT JOIN run_controls x ON x.run_id=r.id
         )
         SELECT a.run_id FROM approvals a
         JOIN reviews r USING(run_id,attempt_id,revision,policy)
         JOIN targets t USING(run_id)
         JOIN targets own ON own.run_id=?1 AND own.workspace=t.workspace AND own.project=t.project
         JOIN approvals current_approval ON current_approval.attempt_id=?2 AND current_approval.policy=a.policy
         WHERE (a.recorded_at,a.run_id)<(current_approval.recorded_at,current_approval.run_id)
           AND a.attempt_id=(SELECT max(id) FROM attempts WHERE run_id=a.run_id)
           AND NOT EXISTS (SELECT 1 FROM integration_rechecks i WHERE i.attempt_id=a.attempt_id)
         ORDER BY a.recorded_at,a.run_id",crate::queue::TARGET_COLUMNS
    ))?;
    let mut rows = query.query(params![run.get(), attempt])?;
    while let Some(row) = rows.next()? {
        let id = RunId::new(row.get(0)?)?;
        match store.ensure_current(id) {
            Ok(()) => return Ok(Some(id.get())),
            Err(StoreError::Superseded(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(None)
}

impl Decision {
    pub(super) fn load(db: &Connection, attempt: i64, tip: Option<&str>) -> Result<Option<Self>> {
        let saved: Option<String> = db.query_row(
            "SELECT json_object('approved_revision',approved_revision,'approved_base',approved_base,
                'target_revision',target_revision,'final_revision',final_revision,'outcome',outcome,
                'patch_id',patch_id,'detail',json(detail),'merged_at',merged_at,'returned_at',returned_at,
                'exception_operator',exception_operator,'skipped_run',skipped_run)
             FROM integration_rechecks WHERE attempt_id=?1 AND (?2 IS NULL OR target_revision=?2)
             ORDER BY id DESC LIMIT 1",
            params![attempt,tip],
            |r|r.get(0),
        ).optional()?;
        Ok(saved.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub(super) fn insert(&self, db: &Connection, run: RunId, attempt: i64) -> Result<()> {
        let tx = crate::history::immediate(db)?;
        db.execute(
            "INSERT INTO integration_rechecks(run_id,attempt_id,approved_revision,approved_base,
            target_revision,final_revision,outcome,patch_id,detail,exception_operator,skipped_run)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                run.get(),
                attempt,
                self.approved_revision.as_str(),
                self.approved_base.as_str(),
                self.target_revision.as_str(),
                self.final_revision.as_ref().map(super::Revision::as_str),
                self.outcome,
                self.patch_id,
                serde_json::to_string(&self.detail)?,
                self.exception_operator,
                self.skipped_run
            ],
        )?;
        if let Some(operator) = &self.exception_operator {
            crate::history::append(
                &tx,
                &crate::history::Entry::run("out-of-order", run)
                    .revision(self.approved_revision.as_str())
                    .details(serde_json::json!({"operator":operator,"skipped":self.skipped_run})),
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn audit(db: &Connection, version: u32, run: RunId) -> rusqlite::Result<Vec<Value>> {
    if version < RECHECK_VERSION {
        return Ok(Vec::new());
    }
    let mut query = db.prepare(
        "SELECT i.approved_revision,a.operator,a.recorded_at,i.approved_base,
                i.target_revision,i.final_revision,i.outcome,i.detail,i.patch_id,i.merged_at IS NOT NULL,
                i.exception_operator,i.skipped_run,i.returned_at,i.recorded_at
           FROM integration_rechecks i JOIN approvals a USING(run_id,attempt_id)
          WHERE i.run_id=?1 ORDER BY i.id"
    )?;
    query.query_map([run.get()], audit_row)?.collect()
}

fn audit_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let approved: String = row.get(0)?;
    let operator: String = row.get(1)?;
    let target: String = row.get(4)?;
    let revision: Option<String> = row.get(5)?;
    let outcome: String = row.get(6)?;
    let detail: Value = serde_json::from_str(&row.get::<_, String>(7)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let reason = match outcome.as_str() {
        "kept" if detail.get("rebuilt").is_some() => format!(
            "Review of {approved} by {operator} covers {} after the target moved to {target}. {} {} checks passed again.",
            revision.as_deref().unwrap_or_default(),
            super::REBUILT,
            detail["checks"]
        ),
        "kept" => format!(
            "Review of {approved} by {operator} covers {}: identical patch after the target moved to {target}; {} checks passed again.",
            revision.as_deref().unwrap_or_default(),
            detail["checks"]
        ),
        "unchanged" => "Target matches the approved base.".into(),
        "already_merged" => "The target already contains the change.".into(),
        _ => super::held_message(&outcome, &target, &detail),
    };
    Ok(
        json!({"approved_revision":approved,"approver":operator,"approved_at":row.get::<_,String>(2)?,
            "approved_base":row.get::<_,String>(3)?,"target_revision":target,"final_revision":revision,
            "outcome":outcome,"reason":reason,"detail":detail,"patch_id":row.get::<_,Option<String>>(8)?,
            "merged":row.get::<_,bool>(9)?,"exception_operator":row.get::<_,Option<String>>(10)?,
            "skipped_run":row.get::<_,Option<i64>>(11)?,"returned_at":row.get::<_,Option<String>>(12)?,
            "recorded_at":row.get::<_,String>(13)?}),
    )
}
