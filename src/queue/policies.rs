//! Only recorded activity can date a policy. Queue entries have no creation time.
use crate::store::{CHECKPOINT_VERSION, RETENTION_VERSION, SWITCH_VERSION, Store, schema_version};
use serde_json::Value;
use std::path::PathBuf;

pub struct PolicyUse {
    pub path: Option<PathBuf>,
    pub digest: Option<String>,
    pub projects: Vec<String>,
    pub switches: Vec<Value>,
    pub run: i64,
    pub count: u32,
}

impl Store {
    /// Read up to 100 recently used policies, with the last checkpoint and
    /// the most recent active substitution for each role.
    ///
    /// # Errors
    /// Returns an error if the run history cannot be read.
    pub fn recent_policies(&self) -> rusqlite::Result<Vec<PolicyUse>> {
        let db = self.connection.unchecked_transaction()?;
        let version = schema_version(&db)?;
        if version < 6 {
            return Ok(Vec::new());
        }
        let checkpoints = if version >= CHECKPOINT_VERSION {
            "run_checkpoints"
        } else {
            "(SELECT NULL run_id,NULL request,NULL inputs)"
        };
        let retention = if version >= RETENTION_VERSION {
            "run_retention"
        } else {
            "(SELECT NULL run_id,NULL changed_at)"
        };
        let switches = if version >= SWITCH_VERSION {
            "provider_switches"
        } else {
            "(SELECT NULL id,NULL run_id,NULL role,NULL from_provider,NULL to_provider,NULL reason,
              NULL recorded_at,NULL wait_seconds,NULL started_attempt WHERE 0)"
        };
        let mut query=db.prepare(&format!(r#"
        WITH calls AS (
          SELECT run_id,max(max(unixepoch(started_at),coalesce(unixepoch(finished_at),0))) at
          FROM attempts GROUP BY run_id
        ), records AS (
          SELECT r.id,({}) live,
            max(coalesce(a.at,0),coalesce(t.changed_at,0),coalesce(s.at,0)) at,
            CASE WHEN json_valid(q.request) THEN json_extract(q.request,'$.spec')
              WHEN json_valid(c.request) THEN c.request END spec,
            CASE WHEN json_valid(c.inputs) THEN json_extract(c.inputs,'$."policy digest"') END digest
          FROM runs r LEFT JOIN queue_entries q ON q.run_id=r.id
          LEFT JOIN {checkpoints} c ON c.run_id=r.id
          LEFT JOIN {retention} t ON t.run_id=r.id LEFT JOIN calls a ON a.run_id=r.id
          LEFT JOIN (SELECT run_id,max(unixepoch(recorded_at)) at FROM {switches} GROUP BY run_id) s ON s.run_id=r.id
          WHERE q.run_id IS NOT NULL OR c.request IS NOT NULL
        ), recent AS (
          SELECT id,live,at,
            CASE WHEN json_valid(spec) THEN CASE WHEN json_type(spec,'$.policy')='text'
                THEN nullif(json_extract(spec,'$.policy'),'') END END path,
            CASE WHEN json_valid(spec) THEN coalesce(nullif(json_extract(spec,'$.target.project'),'.'),
                json_extract(spec,'$.target.workspace')) END project,
            nullif(cast(digest AS TEXT),'') digest
          FROM records WHERE at BETWEEN unixepoch('now','-30 days') AND unixepoch()
        ), ranked AS (
          SELECT *,row_number() OVER(PARTITION BY path ORDER BY at DESC,id DESC) rank FROM recent
        ), selected AS (
          SELECT *,count(*) OVER() count FROM ranked WHERE rank=1 ORDER BY at DESC,id DESC LIMIT 100
        ), changes AS (
          SELECT p.path,s.*,row_number() OVER(PARTITION BY p.path,s.role ORDER BY s.id DESC) latest
          FROM recent p JOIN {switches} s ON s.run_id=p.id WHERE p.live
        ), active AS (
          SELECT path,json_group_array(json_object('role',role,'provider',to_provider,'instead_of',from_provider,
             'reason',reason,'at',recorded_at,'wait',wait_seconds,'run_id',run_id)) choices
          FROM changes WHERE latest=1 AND started_attempt IS NOT NULL GROUP BY path
        ), projects AS (
          SELECT path,json_group_array(project) names FROM (
            SELECT path,project,row_number() OVER(PARTITION BY path ORDER BY max(at) DESC,project) position
            FROM recent WHERE typeof(project)='text' GROUP BY path,project
          ) WHERE position<=100 GROUP BY path
        )
        SELECT p.path,p.digest,coalesce(g.names,'[]'),a.choices,p.id,p.count FROM selected p
          LEFT JOIN projects g ON p.path IS g.path LEFT JOIN active a ON a.path=p.path
          ORDER BY p.at DESC,p.id DESC"#,super::unfinished(version)))?;
        query
            .query_map([], |row| {
                let names: String = row.get(2)?;
                let projects: Vec<String> = serde_json::from_str(&names).unwrap_or_default();
                let choices: Option<String> = row.get(3)?;
                Ok(PolicyUse {
                    path: row.get::<_, Option<String>>(0)?.map(PathBuf::from),
                    digest: row.get(1)?,
                    projects,
                    switches: choices
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_default(),
                    run: row.get(4)?,
                    count: row.get(5)?,
                })
            })?
            .collect()
    }
}
