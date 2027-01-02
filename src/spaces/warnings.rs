//! Delivery snapshots survive changes to the workspace registry.
use std::collections::BTreeMap;

use super::{
    Connection, Context, Result, Serialize, Store, Value, ensure, history, json, overview, params,
};
use crate::store::{CONTRACTS_VERSION, schema_version};

#[derive(Serialize)]
pub struct Warning {
    pub id: i64,
    pub workspace: String,
    space: String,
    changed_space: String,
    run_id: i64,
    tracker: String,
    issue: u32,
    revision: String,
    delivery: String,
    reason: String,
    contracts: Vec<String>,
    files: Value,
    files_total: i64,
    pub warned_at: i64,
    pub acknowledged_at: Option<i64>,
    acknowledged_by: Option<String>,
    later_run_id: Option<i64>,
    pub registered: bool,
    #[serde(skip)]
    pub dependent: Option<(String, String)>,
    #[serde(skip)]
    pub changed: Option<(String, String)>,
}

type Reviews = BTreeMap<String, Vec<(i64, i64)>>;

fn reviews(db: &Connection) -> Result<Reviews> {
    let mut owners: BTreeMap<_, _> = overview::assignments(db)?
        .into_iter()
        .filter(|run| !run.conflict)
        .filter_map(|run| run.identity.map(|owner| (run.id.get(), owner)))
        .collect();
    let mut query = db.prepare(
        "SELECT r.id,min(a.id) FROM runs r
        JOIN attempts a ON a.run_id=r.id JOIN reviews v ON v.run_id=r.id
        WHERE r.status IN ('awaiting_approval','approved')
        GROUP BY r.id,v.attempt_id HAVING max(a.id)=v.attempt_id ORDER BY r.id DESC",
    )?;
    let mut rows = query.query([])?;
    let mut result = Reviews::new();
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        if let Some(owner) = owners.remove(&id) {
            result.entry(owner).or_default().push((id, row.get(1)?));
        }
    }
    Ok(result)
}

fn read(db: &Connection, all: bool, id: Option<i64>) -> Result<Vec<Warning>> {
    let mut query = db.prepare("SELECT w.id,w.workspace,w.user_space,w.used_space,w.run_id,r.tracker,r.issue,
        w.revision,w.delivery,w.reason,w.contracts,w.files,w.files_total,w.warned_at,
        w.acknowledged_at,w.acknowledged_by,w.user_identity,w.highest_attempt_id,
        consumer.target_workspace,consumer.target_project,dependency.target_workspace,dependency.target_project
        FROM contract_warnings w JOIN runs r ON r.id=w.run_id
        LEFT JOIN client_workspaces g ON g.name=w.workspace AND g.added_at<=w.warned_at AND NOT w.workspace_removed
        LEFT JOIN spaces consumer ON consumer.workspace=g.name AND consumer.name=w.user_space AND consumer.identity=w.user_identity
        LEFT JOIN spaces dependency ON dependency.workspace=g.name AND dependency.name=w.used_space AND dependency.identity=w.used_identity
        WHERE (?1 OR w.acknowledged_at IS NULL) AND (?2 IS NULL OR w.id=?2) ORDER BY w.id DESC")?;
    let mut rows = query.query(params![all, id])?;
    let mut result = Vec::new();
    let mut checked = None;
    while let Some(row) = rows.next()? {
        let target = |index: usize| -> rusqlite::Result<_> {
            Ok(row
                .get::<_, Option<String>>(index)?
                .zip(row.get::<_, Option<String>>(index + 1)?))
        };
        let dependent = target(18)?;
        let mut later_run_id = None;
        if dependent.is_some() {
            if checked.is_none() {
                checked = Some(reviews(db)?);
            }
            let identity: String = row.get(16)?;
            let highest: i64 = row.get(17)?;
            later_run_id = checked
                .as_ref()
                .and_then(|map| map.get(&identity))
                .and_then(|runs| runs.iter().find(|(_, first)| *first > highest))
                .map(|&(run, _)| run);
        }
        result.push(Warning {
            id: row.get(0)?,
            workspace: row.get(1)?,
            space: row.get(2)?,
            changed_space: row.get(3)?,
            run_id: row.get(4)?,
            tracker: row.get(5)?,
            issue: row.get(6)?,
            revision: row.get(7)?,
            delivery: row.get(8)?,
            reason: row.get(9)?,
            contracts: serde_json::from_str(&row.get::<_, String>(10)?)?,
            files: serde_json::from_str(&row.get::<_, String>(11)?)?,
            files_total: row.get(12)?,
            warned_at: row.get(13)?,
            acknowledged_at: row.get(14)?,
            acknowledged_by: row.get(15)?,
            later_run_id,
            registered: dependent.is_some(),
            dependent,
            changed: target(20)?,
        });
    }
    Ok(result)
}

/// Read open warnings, optionally including acknowledged warnings.
///
/// # Errors
/// Returns an error if saved warnings or their run evidence cannot be read.
pub fn warnings(store: Option<&Store>, all: bool) -> Result<Vec<Warning>> {
    let Some(store) = store else {
        return Ok(Vec::new());
    };
    if schema_version(&store.connection)? < CONTRACTS_VERSION {
        return Ok(Vec::new());
    }
    read(&store.connection, all, None)
}

/// Acknowledge a warning once and record the operator in protected history.
///
/// # Errors
/// Rejects unsafe names, unknown warnings and repeated acknowledgements.
pub fn acknowledge(store: &Store, id: i64, operator: &str) -> Result<Warning> {
    super::check_text(operator)?;
    let tx = history::immediate(&store.connection)?;
    ensure!(
        tx.prepare("SELECT 1 FROM contract_warnings WHERE id=?1")?
            .exists([id])?,
        "unknown contract warning"
    );
    ensure!(
        tx.execute(
            "UPDATE contract_warnings SET acknowledged_at=unixepoch(),acknowledged_by=?2
        WHERE id=?1 AND acknowledged_at IS NULL",
            params![id, operator]
        )? == 1,
        "contract warning already acknowledged"
    );
    let warning = read(&tx, true, Some(id))?
        .pop()
        .context("unknown contract warning")?;
    super::record(
        tx,
        "space-acknowledge",
        operator,
        json!({"id":id,"workspace":warning.workspace,"acknowledged_at":warning.acknowledged_at}),
    )?;
    Ok(warning)
}
