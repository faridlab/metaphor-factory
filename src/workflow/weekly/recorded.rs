use super::{MONDAY_OFFSET, Repository, Settings, Store, checks, digest, skipped};
use crate::store::{EXPLANATION_VERSION, HOTFIX_VERSION, RECOVERY_VERSION, schema_version};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn saved(report: &Value, name: &str, repo: &Repository) -> Result<(Value, bool)> {
    let mut row = report["repositories"][name].clone();
    if !row.is_object() || row["configuration"] != digest(&serde_json::to_vec(repo)?) {
        return Ok((skipped("no saved report for this configuration"), true));
    }
    let intact = checks::verify_saved(&mut row);
    Ok((row, intact))
}

impl Settings {
    /// # Errors
    /// Returns an error for a damaged weekly report.
    pub fn recorded(&self, state: &Path) -> Result<Value> {
        let path = state.join("weekly/latest.json");
        if !path.try_exists()? {
            return Ok(Value::Null);
        }
        let report: Value = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut rows = json!({});
        for (name, repo) in &self.repositories {
            let (mut row, intact) = if report["week"].is_u64() && report["repositories"].is_object()
            {
                saved(&report, name, repo)?
            } else {
                (json!({"status":"unreadable"}), false)
            };
            if !intact {
                row["gates"] = json!([]);
            }
            rows[name] = row;
        }
        let monday = report["week"]
            .as_i64()
            .and_then(|w| w.checked_mul(7))
            .and_then(|d| d.checked_sub(i64::try_from(MONDAY_OFFSET).ok()?))
            .and_then(|d| d.checked_mul(86400));
        Ok(json!({"monday":monday,"repositories":rows}))
    }
}

impl Store {
    pub(crate) fn saved_spaces(&self, version: u32) -> rusqlite::Result<Value> {
        let mut result = json!({});
        if version >= crate::store::SPACES_VERSION {
            let mut query = self
                .connection
                .prepare("SELECT root,target_workspace,target_project FROM spaces")?;
            let mut rows = query.query([])?;
            while let Some(r) = rows.next()? {
                result[r.get::<_, String>(0)?] =
                    json!({"workspace":r.get::<_,String>(1)?,"project":r.get::<_,String>(2)?});
            }
        }
        Ok(result)
    }

    /// # Errors
    /// Returns an error if recorded links cannot be read.
    pub fn release_links(&self) -> Result<Value> {
        let db = self.connection.unchecked_transaction()?;
        let version = schema_version(&db)?;
        let mut links = json!({"spaces":self.saved_spaces(version)?});
        if version >= EXPLANATION_VERSION {
            let mut query=db.prepare(r#"WITH links AS (
            SELECT r.issue,r.id,r.tracker,json_extract(c.inputs,'$."source worktree"') source,
            a.revision,e.merge_revision FROM approvals a JOIN runs r ON r.id=a.run_id
            JOIN run_checkpoints c ON c.run_id=r.id LEFT JOIN run_explanations e ON e.attempt_id=a.attempt_id
            WHERE json_valid(c.inputs))
            SELECT source,issue,revision,min(id),min(tracker) FROM (
              SELECT source,issue,revision,id,tracker FROM links UNION SELECT source,issue,merge_revision,id,tracker FROM links)
            WHERE typeof(source)='text' AND revision IS NOT NULL GROUP BY source,issue,revision HAVING count(DISTINCT id)=1"#)?;
            let mut rows = query.query([])?;
            while let Some(r) = rows.next()? {
                let source: String = r.get(0)?;
                let issue: u32 = r.get(1)?;
                let revision: String = r.get(2)?;
                links["runs"][source][issue.to_string()][revision] =
                    json!({"run_id":r.get::<_,i64>(3)?,"tracker":r.get::<_,String>(4)?});
            }
        }
        if version >= HOTFIX_VERSION {
            let mut query=db.prepare("SELECT h.release,h.incident,max(x.id) FROM hotfixes h JOIN hotfix_runs x ON x.root=h.run WHERE h.release IS NOT NULL GROUP BY h.run ORDER BY h.run DESC")?;
            let mut rows = query.query([])?;
            while let Some(r) = rows.next()? {
                let list = &mut links["fixes"][r.get::<_, String>(0)?];
                if list.is_null() {
                    *list = json!([]);
                }
                if let Some(items) = list.as_array_mut() {
                    items.push(json!({"incident":r.get::<_,i64>(1)?,"run_id":r.get::<_,i64>(2)?,"title":null}));
                }
            }
        }
        if version >= RECOVERY_VERSION {
            let mut query=db.prepare("SELECT i.target,r.plan,r.digest,i.id FROM recoveries r JOIN incidents i ON i.id=r.incident
            WHERE r.state='proposed' AND r.started IS NULL AND i.closed_at IS NULL
            AND CASE WHEN json_valid(i.details) THEN json_extract(i.details,'$.recovered_at') IS NULL ELSE 0 END")?;
            let mut rows = query.query([])?;
            while let Some(r) = rows.next()? {
                if let Some(raw) = r.get::<_, Option<String>>(1)?
                    && let Ok(plan) = serde_json::from_str::<crate::recovery::Plan>(&raw)
                    && plan.incident == r.get::<_, i64>(3)?
                    && plan.target == r.get::<_, String>(0)?
                    && plan.step == crate::recovery::Step::Rollback
                    && digest(&serde_json::to_vec(&plan)?) == r.get::<_, String>(2)?
                {
                    links["rollback"][r.get::<_, String>(0)?] = json!(plan);
                }
            }
        }
        Ok(links)
    }
}
