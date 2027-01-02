//! Index calls once by the same three identities as admission. A replaced
//! run still contributes to its issue and project, but cannot be selected.
use super::{Budget, CALL_COLUMNS, Connection, Limits, Scope, Total, count_call};
use crate::{
    queue,
    registry::Registry,
    spend,
    store::{LIMITS_VERSION, SPACES_VERSION, schema_version},
};
use rusqlite::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
enum Key {
    Run(i64),
    Issue(String, u32),
    Project(String),
}

struct Live {
    identity: Value,
    targets: BTreeMap<Scope, Key>,
    caps: Limits,
}

#[derive(Default)]
struct Counter {
    total: Total,
    damaged: bool,
}

impl Counter {
    fn record(&mut self, row: &rusqlite::Row<'_>, scope: Scope) -> Result<()> {
        match count_call(row, &mut self.total, scope, 0) {
            Err(rusqlite::Error::FromSqlConversionFailure(10, ..)) => {
                self.damaged = true;
                Ok(())
            }
            result => result,
        }
    }
}

type Usage = BTreeMap<(Key, Option<String>), Counter>;

fn candidates(db: &Connection, version: u32, limits: &Limits) -> Result<BTreeMap<i64, Live>> {
    let mut runs = BTreeMap::new();
    if version < LIMITS_VERSION {
        return Ok(runs);
    }
    let spaces = if version >= SPACES_VERSION {
        "spaces"
    } else {
        "(SELECT NULL identity,NULL target_workspace,NULL target_project)"
    };
    let mut query = db.prepare(&format!(
        "WITH targets(id,w,p) AS (
            SELECT r.id,{} FROM runs r LEFT JOIN queue_entries q ON q.run_id=r.id
            LEFT JOIN run_controls x ON x.run_id=r.id
        ), projects AS (
            SELECT a.run_id,min(u.project) lo,max(u.project) hi FROM attempts a
            JOIN attempt_usage u ON u.attempt_id=a.id GROUP BY a.run_id
        )
        SELECT r.id,r.tracker,r.issue,h.scope,h.metric,h.value,
            CASE WHEN p.lo IS NULL THEN s.identity
                WHEN p.lo=p.hi AND (s.identity IS NULL OR s.identity=p.lo) THEN p.lo END
         FROM runs r LEFT JOIN limit_raises h ON h.run_id=r.id
         JOIN targets t ON r.id=t.id LEFT JOIN projects p ON p.run_id=r.id
         LEFT JOIN {spaces} s ON s.target_workspace=t.w AND s.target_project=t.p
         WHERE {} ORDER BY r.id,h.id",
        queue::TARGET_COLUMNS,
        queue::unfinished(version)
    ))?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let tracker: String = row.get(1)?;
        let issue: u32 = row.get(2)?;
        let run = runs.entry(id).or_insert_with(|| Live {
            identity: json!({"run_id":id,"tracker":tracker,"issue":issue}),
            targets: BTreeMap::from([
                (Scope::Run, Key::Run(id)),
                (Scope::Issue, Key::Issue(tracker, issue)),
            ]),
            caps: limits.clone(),
        });
        if let Some(project) = row.get::<_, Option<String>>(6)? {
            run.targets.insert(Scope::Project, Key::Project(project));
        }
        if let Some(scope) = row.get::<_, Option<String>>(3)? {
            super::apply_raise(
                &mut run.caps,
                None,
                &scope,
                &row.get::<_, String>(4)?,
                &row.get::<_, String>(5)?,
            );
        }
    }
    Ok(runs)
}

fn history(
    db: &Connection,
    runs: &BTreeMap<i64, Live>,
    limits: &Limits,
    registry: &Registry,
) -> Result<Usage> {
    let mut usage = Usage::new();
    if runs.is_empty() {
        return Ok(usage);
    }
    let wanted: BTreeSet<_> = runs.values().flat_map(|r| r.targets.values()).collect();
    let mut query = db.prepare(&format!(
        "SELECT r.id,r.tracker,r.issue,{CALL_COLUMNS},u.project,m.provider
         FROM attempts a JOIN runs r ON r.id=a.run_id
         LEFT JOIN attempt_usage u ON u.attempt_id=a.id
         LEFT JOIN attempt_models m ON m.attempt_id=a.id
         LEFT JOIN attempt_timeouts t ON t.attempt_id=a.id WHERE a.status!='not_started' ORDER BY a.id"
    ))?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let project = row.get::<_, Option<String>>(11)?.map(Key::Project);
        let provider: Option<String> = row.get(12)?;
        let local = provider.as_deref().and_then(|p| registry.lookup(p).ok());
        for (scope, key) in [
            (Scope::Run, Some(Key::Run(id))),
            (Scope::Issue, Some(Key::Issue(row.get(1)?, row.get(2)?))),
            (Scope::Project, project),
        ] {
            let Some(key) = key.filter(|k| wanted.contains(k)) else {
                continue;
            };
            if limits.contains_key(&scope) {
                usage
                    .entry((key.clone(), None))
                    .or_default()
                    .record(row, scope)?;
            }
            if local.is_some_and(|entry| entry.limits.contains_key(&scope)) {
                usage
                    .entry((key, provider.clone()))
                    .or_default()
                    .record(row, scope)?;
            }
        }
    }
    Ok(usage)
}

fn closer(next: &Value, current: &Value) -> bool {
    if next["reached"] != current["reached"] {
        return next["reached"] == true;
    }
    let distance = |item: &Value| {
        item["limit"].as_f64().unwrap_or_default() - item["used"].as_f64().unwrap_or_default()
    };
    distance(next)
        .total_cmp(&distance(current))
        .then_with(|| next["used"].is_null().cmp(&current["used"].is_null()))
        .then_with(|| {
            current["used"]
                .as_f64()
                .partial_cmp(&next["used"].as_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .is_lt()
}

fn select(
    scope: Scope,
    cap: Budget,
    provider: Option<&str>,
    now: i64,
    runs: &BTreeMap<i64, Live>,
    usage: &Usage,
) -> Vec<Value> {
    let empty = Counter::default();
    let mut best = BTreeMap::<String, Value>::new();
    let provider = provider.map(str::to_owned);
    for run in runs.values().rev() {
        let Some(key) = run.targets.get(&scope) else {
            continue;
        };
        let counter = usage
            .get(&(key.clone(), provider.clone()))
            .unwrap_or(&empty);
        let effective = if provider.is_none() {
            run.caps[&scope]
        } else {
            cap
        };
        let metrics = json!(spend::metrics(&counter.total, now, effective));
        for (metric, item) in metrics
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| !v.is_null())
        {
            if best.get(metric).is_none_or(|old| {
                !old["reached"].is_null() && (counter.damaged || closer(item, old))
            }) {
                let mut value = item.clone();
                if counter.damaged {
                    value["used"] = Value::Null;
                    value["reached"] = Value::Null;
                    value["complete"] = Value::Bool(false);
                }
                value["run"] = run.identity.clone();
                best.insert(metric.clone(), value);
            }
        }
    }
    let defaults = json!(spend::metrics(&empty.total, now, cap));
    defaults
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_null())
        .map(|(metric, item)| {
            let selected = best.get(metric);
            json!({"scope":scope,"metric":metric,"provider":provider,
            "limit":selected.unwrap_or(item)["limit"],"used":selected.map(|m|&m["used"]),
            "run":selected.map(|m|&m["run"]),"reached":selected.map(|m|&m["reached"]),
            "complete":selected.is_some_and(|m|m["complete"]==true)})
        })
        .collect()
}

pub(crate) fn rows(
    db: &Connection,
    now: i64,
    limits: &Limits,
    registry: &Registry,
) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    let sources = std::iter::once((None, limits)).chain(
        registry
            .entries()
            .iter()
            .map(|e| (Some(e.id.as_str()), &e.limits)),
    );
    if !sources
        .clone()
        .any(|(_, caps)| caps.keys().any(|s| *s != Scope::Day))
    {
        return Ok(result);
    }
    let runs = candidates(db, schema_version(db)?, limits)?;
    let usage = history(db, &runs, limits, registry)?;
    for (provider, caps) in sources {
        for (&scope, &cap) in caps {
            if scope != Scope::Day {
                result.extend(select(scope, cap, provider, now, &runs, &usage));
            }
        }
    }
    Ok(result)
}
