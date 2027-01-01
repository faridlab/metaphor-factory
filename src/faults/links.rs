use std::collections::BTreeMap;

use rusqlite::Connection;
use serde::Serialize;

use crate::run::RunId;
use crate::store::{FAULTS_VERSION, Store, schema_version};

#[derive(Serialize)]
pub struct Link {
    pub fingerprint: String,
    pub originals: Vec<i64>,
    pub fixes: Vec<i64>,
}

impl Store {
    /// Record a confirmed DIT completion for the exact approved issue binding.
    ///
    /// # Errors
    /// Returns an error when the completion cannot be recorded.
    pub fn record_fault_fix(&self, run: RunId) -> rusqlite::Result<()> {
        self.connection.execute(
            "INSERT INTO fault_fixes(tracker,fingerprint,run_id)
             SELECT g.tracker,g.fingerprint,r.id FROM runs r
             JOIN run_coordination c ON c.run_id=r.id
             JOIN fault_groups g ON g.tracker=r.tracker AND g.issue_id=c.issue_id
             JOIN approvals a ON a.run_id=r.id
             WHERE r.id=?1 ON CONFLICT DO NOTHING",
            [run.get()],
        )?;
        Ok(())
    }
}

pub(super) fn fixes(
    db: &Connection,
    tracker: &str,
    fingerprint: &str,
) -> rusqlite::Result<Vec<i64>> {
    db.prepare(
        "SELECT run_id FROM fault_fixes WHERE tracker=?1 AND fingerprint=?2 ORDER BY run_id",
    )?
    .query_map((tracker, fingerprint), |row| row.get(0))?
    .collect()
}

pub(crate) fn run_links(db: &Connection, version: u32, run: i64) -> rusqlite::Result<Vec<Link>> {
    if version < FAULTS_VERSION {
        return Ok(Vec::new());
    }
    let mut query = db.prepare(
        "SELECT tracker,fingerprint,summary FROM fault_groups g
         WHERE EXISTS (SELECT 1 FROM json_each(g.summary,'$.originals') WHERE value=?1)
         OR EXISTS (SELECT 1 FROM fault_fixes f WHERE f.run_id=?1
                    AND f.tracker=g.tracker AND f.fingerprint=g.fingerprint)
         ORDER BY fingerprint",
    )?;
    let mut rows = query.query([run])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let tracker: String = row.get(0)?;
        let fingerprint: String = row.get(1)?;
        let summary: String = row.get(2)?;
        let originals = db
            .prepare("SELECT value FROM json_each(?1,'$.originals')")?
            .query_map([summary], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let fixes = fixes(db, &tracker, &fingerprint)?;
        result.push(Link {
            fingerprint,
            originals,
            fixes,
        });
    }
    Ok(result)
}

impl Store {
    // Keep the existing profile sample and totals independent of attribution.
    // A matched run need not have used a routing profile.
    pub(crate) fn problems_after_approval(
        &self,
        month: &str,
    ) -> rusqlite::Result<BTreeMap<i64, i64>> {
        if schema_version(&self.connection)? < FAULTS_VERSION {
            return Ok(BTreeMap::new());
        }
        self.connection.prepare(
            "SELECT origin.value,count(*) FROM fault_groups g, json_each(g.summary,'$.originals') origin
             WHERE (SELECT strftime('%Y-%m',max(finished_at)) FROM attempts WHERE run_id=origin.value)=?1
             GROUP BY origin.value"
        )?.query_map([month], |row| Ok((row.get(0)?,row.get(1)?)))?.collect()
    }
}
