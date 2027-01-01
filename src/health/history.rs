use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{
    Comparison, Copies, Cycles, FrequentFiles, LongFiles, LongFunctions, Measure, Measurement,
    Totals, VERSION,
};
use crate::run::RunId;
use crate::store::{HEALTH_VERSION, Store, schema_version};

fn insert(db: &Connection, workspace: &str, project: &str, report: &Measurement) -> Result<()> {
    db.execute(
        "INSERT INTO health_samples(workspace, project, version, revision, report)
        VALUES (?1,?2,?3,?4,?5) ON CONFLICT(workspace,project,version,revision) DO NOTHING",
        params![
            workspace,
            project,
            report.version,
            report.revision,
            serde_json::to_string(&report.report(true))?
        ],
    )?;
    Ok(())
}

// Keep one immutable measurement per revision. A second observation can
// select that revision again, including when a project rolls back.
fn observe(
    db: &Connection,
    workspace: &str,
    project: &str,
    base: Option<&Measurement>,
    result: &Measurement,
) -> Result<i64> {
    anyhow::ensure!(
        result.complete() && base.is_none_or(Measurement::complete),
        "cannot record incomplete health coverage"
    );
    if let Some(base) = base {
        insert(db, workspace, project, base)?;
    }
    insert(db, workspace, project, result)?;
    Ok(db.query_row(
        "INSERT INTO health_weeks(workspace,project,version,week,sample_id)
         SELECT workspace,project,version,date('now','-6 days','weekday 1'),id FROM health_samples
         WHERE workspace=?1 AND project=?2 AND version=?3 AND revision=?4
         ON CONFLICT(workspace,project,version,week) DO UPDATE SET sample_id=excluded.sample_id
         RETURNING sample_id",
        params![workspace, project, VERSION, result.revision],
        |row| row.get(0),
    )?)
}

impl Store {
    /// Record a complete operator measurement, including a comparison base if supplied.
    ///
    /// # Errors
    /// Returns an error if the history cannot be written atomically.
    pub fn record_health(
        &self,
        workspace: &str,
        project: &str,
        base: Option<&Measurement>,
        result: &Measurement,
    ) -> Result<()> {
        let db = self.connection.unchecked_transaction()?;
        observe(&db, workspace, project, base, result)?;
        db.commit()?;
        Ok(())
    }

    pub(crate) fn record_skip(&self, run: RunId, tested: &str, note: &Value) -> Result<()> {
        self.connection.execute(
            "INSERT INTO health_runs(run_id,revision,touched,note) VALUES(?1,?2,'[]',?3)
             ON CONFLICT(run_id) DO UPDATE SET sample_id=NULL,revision=excluded.revision,
                touched='[]',note=excluded.note,recorded_at=CURRENT_TIMESTAMP",
            params![run.get(), tested, note.to_string()],
        )?;
        Ok(())
    }

    pub(crate) fn record_run_health(
        &self,
        run: RunId,
        comparison: &Comparison,
        files: &[PathBuf],
    ) -> Result<()> {
        let (workspace, project): (String, String) = self.connection.query_row(
            "SELECT CASE WHEN json_valid(q.request) THEN json_extract(q.request,'$.spec.target.workspace') ELSE x.workspace END,
                    CASE WHEN json_valid(q.request) THEN json_extract(q.request,'$.spec.target.project') ELSE x.project END
             FROM runs r LEFT JOIN queue_entries q ON q.run_id=r.id
             LEFT JOIN run_controls x ON x.run_id=r.id WHERE r.id=?1",
            [run.get()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let touched: BTreeSet<_> = files
            .iter()
            .filter_map(|p| p.to_str())
            .filter(|p| {
                comparison.result.changes.contains_key(*p)
                    || comparison.base.changes.contains_key(*p)
            })
            .collect();
        let db = self.connection.unchecked_transaction()?;
        let sample = observe(
            &db,
            &workspace,
            &project,
            Some(&comparison.base),
            &comparison.result,
        )?;
        db.execute(
            "INSERT INTO health_runs(run_id,sample_id,touched,note,revision) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(run_id) DO UPDATE SET sample_id=excluded.sample_id,revision=excluded.revision,
                touched=excluded.touched,note=excluded.note,recorded_at=CURRENT_TIMESTAMP",
            params![
                run.get(),
                sample,
                serde_json::to_string(&touched)?,
                comparison.note().map(|n| n.to_string()),
                comparison.result.revision
            ],
        )?;
        db.commit()?;
        Ok(())
    }

    /// Read only existing observations. Queue inspection never samples a repository.
    ///
    /// # Errors
    /// Returns an error if the local measurements cannot be read.
    pub fn health_excess(
        &self,
        workspace: &str,
        project: &str,
        limits: &BTreeMap<Measure, usize>,
    ) -> Result<Option<Value>> {
        if schema_version(&self.connection)? < HEALTH_VERSION {
            return Ok(None);
        }
        let Some((revision, raw)) = self
            .connection
            .query_row(
                "SELECT s.revision,s.report
                 FROM health_weeks w JOIN health_samples s ON s.id=w.sample_id
                 WHERE w.workspace=?1 AND w.project=?2 AND w.version=?3 ORDER BY w.week DESC LIMIT 1",
                (workspace, project, VERSION),
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let measurement: Measurement = serde_json::from_str(&raw)?;
        let mut exceeded = BTreeMap::new();
        for (key, limit) in limits {
            if let Some(actual) = measurement.totals.get(key)
                && actual > limit
            {
                exceeded.insert(
                    key,
                    json!({"actual":actual,"limit":limit,"files":measurement.files(*key)}),
                );
            }
        }
        Ok((!exceeded.is_empty())
            .then(|| json!({"version":VERSION,"revision":revision,"exceeded":exceeded})))
    }

    /// List distinct revisions and the last observation of each UTC week.
    ///
    /// # Errors
    /// Returns an error if the local history cannot be read.
    pub fn health_trend(&self, workspace: &str, project: &str, label: &str) -> Result<Value> {
        let mut points = Vec::new();
        let mut weeks = Vec::new();
        let db = self.connection.unchecked_transaction()?;
        if schema_version(&db)? >= HEALTH_VERSION {
            let mut query = db.prepare(
                "SELECT measured_at,report FROM health_samples
                 WHERE workspace=?1 AND project=?2 AND version=?3 ORDER BY id",
            )?;
            let mut rows = query.query((workspace, project, VERSION))?;
            while let Some(row) = rows.next()? {
                let time: String = row.get(0)?;
                let report: Measurement = serde_json::from_str(&row.get::<_, String>(1)?)?;
                let files: BTreeMap<_, _> = report
                    .evidence
                    .keys()
                    .map(|&key| (key, report.files(key)))
                    .collect();
                points.push(json!({"measured_at":time, "revision":report.revision,
                    "totals":report.totals,"files":files}));
            }
            let mut query = db.prepare(
                "SELECT w.week,s.report FROM health_weeks w JOIN health_samples s ON s.id=w.sample_id
                 WHERE w.workspace=?1 AND w.project=?2 AND w.version=?3 ORDER BY w.week")?;
            let mut rows = query.query((workspace, project, VERSION))?;
            let mut previous: Option<Totals> = None;
            while let Some(row) = rows.next()? {
                let week: String = row.get(0)?;
                let report: Measurement = serde_json::from_str(&row.get::<_, String>(1)?)?;
                let places = report.places(&db, (workspace, project), &week, label)?;
                let mut item = json!({"week":week,"revision":report.revision,"totals":report.totals,"places":places});
                if let Some(old) = previous {
                    let mut delta = BTreeMap::new();
                    for (key, n) in &report.totals {
                        delta.insert(key, i64::try_from(*n)? - i64::try_from(old[key])?);
                    }
                    item["delta"] = json!(delta);
                }
                weeks.push(item);
                previous = Some(report.totals);
            }
        }
        let places = weeks
            .last()
            .map_or_else(|| json!([]), |item| item["places"].clone());
        db.commit()?;
        Ok(
            json!({"version":VERSION,"workspace":workspace,"project":project,
            "points":points,"weeks":weeks,"places":places}),
        )
    }
}

impl Measurement {
    fn files(&self, measure: Measure) -> BTreeSet<&str> {
        self.evidence
            .get(&measure)
            .into_iter()
            .flatten()
            .flat_map(|item| item.sites.iter().map(|site| site.path.as_str()))
            .collect()
    }

    fn places(
        &self,
        db: &Connection,
        (workspace, project): (&str, &str),
        week: &str,
        label: &str,
    ) -> Result<Vec<Value>> {
        let mut files = BTreeMap::<_, BTreeSet<_>>::new();
        for (&measure, findings) in &self.evidence {
            for site in findings.iter().flat_map(|item| &item.sites) {
                files.entry(site.path.as_str()).or_default().insert(measure);
            }
        }
        let mut files: Vec<_> = files.into_iter().collect();
        files.sort_by_key(|&(path, _)| (Reverse(self.changes[path]), path));
        let mut places = Vec::new();
        for (path, measures) in files.into_iter().take(3) {
            let runs = db
                .prepare(
                    "SELECT r.run_id FROM health_runs r JOIN health_samples s ON s.id=r.sample_id
                 WHERE s.workspace=?1 AND s.project=?2 AND s.version=?3
                 AND r.recorded_at < date(?5,'+7 days')
                 AND EXISTS (SELECT 1 FROM json_each(r.touched) WHERE value=?4) ORDER BY r.run_id",
                )?
                .query_map((workspace, project, VERSION, path, week), |row| {
                    row.get::<_, i64>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let Some(first) = measures.first() else {
                continue;
            };
            let action = match first {
                LongFiles => "Extract one cohesive section into a focused module",
                LongFunctions => "Extract one responsibility from a long function",
                Copies => "Check the matching bodies and share one confirmed duplicate",
                Cycles => "Remove one import edge from the dependency cycle",
                FrequentFiles => "Separate one independently changing responsibility",
            };
            let evidence = self.evidence[first]
                .iter()
                .find(|f| f.sites.iter().any(|s| s.path == path))
                .map(|f| {
                    if *first == Copies {
                        f.displayed()
                    } else {
                        f.clone()
                    }
                });
            let body = format!(
                "{action} in {path}. Start at {}. Cover the behavior with a focused test, keep the public interface stable and rerun health compare against that revision. Check the affected sites and run the project tests.",
                self.revision
            );
            places.push(
                json!({"path":path, "changes":self.changes[path],"measures":measures,
                "runs":runs,"proposal":{"title":format!("{action} in {path}"),"status":"backlog",
                "labels":[label],"body":body,"evidence":evidence}}),
            );
        }
        Ok(places)
    }
}
