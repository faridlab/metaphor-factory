//! Read provider usage and the admission counters in a single snapshot.
use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    limits::{self, Budget, Limits, Scope},
    registry::Registry,
    store::{CONTROL_VERSION, Store, TELEMETRY_VERSION, WAIT_VERSION, schema_version},
};

#[must_use]
pub fn money(amount: f64) -> f64 {
    if amount == 0.0 {
        return 0.0;
    }
    if !(0.0..1e15).contains(&amount) {
        return amount;
    }
    ((amount * 1e6).round() / 1e6).max(0.000_001)
}

#[derive(Default)]
pub(crate) struct Sum {
    pub(crate) attempts: u64,
    running: u64,
    pub(crate) without_cost: u64,
    pub(crate) cost: Option<f64>,
    tokens: Option<u128>,
    missing_tokens: u64,
}

pub(crate) struct Usage {
    running: bool,
    input: Option<i64>,
    output: Option<i64>,
    cost: Option<f64>,
}

impl Usage {
    pub(crate) fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            running: row.get(0)?,
            input: row.get(1)?,
            output: row.get(2)?,
            cost: row.get(3)?,
        })
    }
}

impl Sum {
    pub(crate) fn add(&mut self, call: &Usage) {
        self.attempts += 1;
        self.running += u64::from(call.running);
        if let Some(price) = call.cost {
            *self.cost.get_or_insert_default() += price;
        } else {
            self.without_cost += 1;
        }
        self.missing_tokens += u64::from(call.input.is_none() || call.output.is_none());
        for count in [call.input, call.output].into_iter().flatten() {
            *self.tokens.get_or_insert_default() += u128::from(count.unsigned_abs());
        }
    }

    pub(crate) fn cost_usd(&self) -> Option<f64> {
        self.cost.map(money).or((self.attempts == 0).then_some(0.0))
    }

    fn value(&self) -> Value {
        let empty = self.attempts == 0;
        let reason = match (self.without_cost > 0, self.missing_tokens > 0) {
            (true, true) => Some("Some calls lack cost and some lack tokens."),
            (true, false) => Some("Some calls lack cost."),
            (false, true) => Some("Some calls lack tokens."),
            (false, false) => None,
        };
        json!({"attempts":self.attempts,"running":self.running,
          "cost_usd":self.cost_usd(),
          "complete":self.without_cost==0,"without_cost":self.without_cost,
          "tokens":self.tokens.or(empty.then_some(0)),"tokens_complete":self.missing_tokens==0,
          "without_tokens":self.missing_tokens,"reason":reason})
    }
}

fn groups<K>(values: BTreeMap<K, Sum>, fields: impl Fn(K) -> Value) -> Vec<Value> {
    let mut rows: Vec<_> = values.into_iter().collect();
    // Stable sort preserves key order for equal amounts, including unknowns.
    rows.sort_by(|a, b| {
        b.1.cost
            .partial_cmp(&a.1.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rows.into_iter()
        .map(|(key, sum)| {
            let mut item = sum.value();
            if let Value::Object(fields) = fields(key) {
                for (name, value) in fields {
                    item[name] = value;
                }
            }
            item
        })
        .collect()
}

type Label = Option<String>;
type Feature = (String, u32);
#[derive(Default)]
struct Breakdown {
    total: Sum,
    roles: BTreeMap<(Label, Label), Sum>,
    models: BTreeMap<(Label, Label, Option<&'static str>), Sum>,
    projects: BTreeMap<(Label, Label), Sum>,
    features: BTreeMap<Feature, Sum>,
    runs: BTreeMap<Feature, BTreeSet<i64>>,
    checks: Sum,
}

impl Breakdown {
    fn record(&mut self, row: &rusqlite::Row<'_>, public: bool) -> rusqlite::Result<()> {
        let call = Usage::read(row)?;
        let requested: Label = row.get(7)?;
        let reported: Label = row.get(8)?;
        let source = if requested.is_some() {
            Some("requested")
        } else {
            reported.as_ref().map(|_| "reported")
        };
        let feature = (row.get(9)?, row.get(10)?);
        self.total.add(&call);
        self.roles
            .entry((row.get(4)?, row.get(5)?))
            .or_default()
            .add(&call);
        // Merge account labels before grouping and rounding the amounts.
        let mut provider: Label = row.get(6)?;
        if public && let Some(label) = &mut provider {
            label.truncate(crate::commands::provider_label(label).len());
        }
        self.models
            .entry((provider, requested.or(reported), source))
            .or_default()
            .add(&call);
        self.projects
            .entry((row.get(12)?, row.get(13)?))
            .or_default()
            .add(&call);
        self.runs
            .entry(feature.clone())
            .or_default()
            .insert(row.get(11)?);
        self.features.entry(feature).or_default().add(&call);
        Ok(())
    }

    fn load(db: &Connection, from: i64, until: i64, public: bool) -> rusqlite::Result<Self> {
        let mut totals = Self::default();
        let version = schema_version(db)?;
        if version >= 2 {
            let mut query = db.prepare(&calls(version))?;
            let mut rows = query.query((from, until))?;
            while let Some(row) = rows.next()? {
                totals.record(row, public)?;
            }
        }
        if version >= WAIT_VERSION {
            let mut query = db.prepare(
                "SELECT finished_at IS NULL,input_tokens,output_tokens,cost_usd
                FROM provider_wait_checks WHERE started_at>=?1 AND started_at<?2 ORDER BY id",
            )?;
            for check in query.query_map((from, until), Usage::read)? {
                totals.checks.add(&check?);
            }
        }
        Ok(totals)
    }
}

pub(crate) fn calls(version: u32) -> String {
    let role = if version >= 3 { "a.role" } else { "NULL" };
    let (models, model_join) = if version >= 8 {
        (
            "m.provider,nullif(m.requested_model,'unknown'),nullif(m.reported_model,'unknown')",
            "LEFT JOIN attempt_models m ON m.attempt_id=a.id",
        )
    } else {
        ("NULL,NULL,NULL", "")
    };
    let (usage, agent, usage_join) = if version >= TELEMETRY_VERSION {
        ("u.input_tokens,u.output_tokens,u.cost_usd",
         "(SELECT CASE WHEN json_type(d.summary,'$.id')='text' THEN json_extract(d.summary,'$.id') END
           FROM attempt_events e JOIN event_details d ON d.event_id=e.id
           WHERE e.attempt_id=a.id AND e.name='agent' AND json_valid(d.summary))",
         "LEFT JOIN attempt_usage u ON u.attempt_id=a.id")
    } else {
        ("NULL,NULL,NULL", "NULL", "")
    };
    let (names, joins) = if version >= CONTROL_VERSION {
        (
            crate::queue::TARGET_COLUMNS,
            "LEFT JOIN queue_entries q ON q.run_id=r.id LEFT JOIN run_controls x ON x.run_id=r.id",
        )
    } else if version >= 6 {
        (
            crate::queue::TARGET_COLUMNS,
            "LEFT JOIN queue_entries q ON q.run_id=r.id CROSS JOIN (SELECT NULL workspace,NULL project) x",
        )
    } else {
        ("NULL,NULL", "")
    };
    format!("SELECT a.finished_at IS NULL,{usage},{role},{agent},{models},r.tracker,r.issue,r.id,{names}
        FROM attempts a JOIN runs r ON a.run_id=r.id {model_join} {usage_join} {joins}
        WHERE a.status!='not_started' AND unixepoch(a.started_at)>=?1 AND unixepoch(a.started_at)<?2 ORDER BY a.id")
}

pub(crate) fn today(db: &Connection, now: i64) -> rusqlite::Result<String> {
    db.query_row("SELECT date(?1,'unixepoch','localtime')", [now], |r| {
        r.get(0)
    })
}

pub(crate) fn bounds(
    db: &Connection,
    date: &str,
    step: &str,
) -> rusqlite::Result<(i64, i64, String, String)> {
    db.query_row(
        "SELECT unixepoch(?1,'utc'),unixepoch(?1,?2,'utc'),
          strftime('%FT%TZ',?1,'utc'),strftime('%FT%TZ',?1,?2,'utc')",
        (date, step),
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
}

#[derive(Serialize)]
pub struct Metric<T> {
    pub limit: T,
    pub used: Option<T>,
    pub left: T,
    pub complete: bool,
    pub reached: bool,
    pub reason: Option<&'static str>,
}

#[derive(Default, Serialize)]
pub struct Metrics {
    pub cost_usd: Option<Metric<f64>>,
    pub tokens: Option<Metric<u128>>,
    pub attempts: Option<Metric<u128>>,
    pub sessions: Option<Metric<u128>>,
    pub wall_seconds: Option<Metric<u128>>,
}

impl Metrics {
    fn configured(&self) -> bool {
        self.cost_usd.is_some()
            || self.tokens.is_some()
            || self.attempts.is_some()
            || self.sessions.is_some()
            || self.wall_seconds.is_some()
    }
}

#[derive(Serialize)]
pub struct ProviderLimits {
    pub provider: String,
    #[serde(flatten)]
    pub metrics: Metrics,
}

#[derive(Default, Serialize)]
pub struct BudgetView {
    #[serde(flatten)]
    pub metrics: Metrics,
    pub providers: Vec<ProviderLimits>,
}

pub(crate) fn metrics(total: &limits::Total, now: i64, cap: Budget) -> Metrics {
    let integer = |limit: Option<u128>, used: u128, complete: bool, known: bool| {
        limit.map(|limit| Metric {
            limit,
            used: known.then_some(used),
            left: limit.saturating_sub(used),
            complete,
            reached: used >= limit,
            reason: (!complete).then_some("Some calls lack token counts."),
        })
    };
    let cost_usd = cap.cost_usd.map(|max| Metric {
        limit: money(max),
        used: (!total.missing_cost || total.priced > 0).then(|| money(total.cost)),
        left: money((max - total.cost).max(0.0)),
        complete: !total.missing_cost,
        reached: total.cost >= max,
        reason: total.missing_cost.then_some("Some calls lack cost."),
    });
    let count = |max: Option<u64>, used: u64| integer(max.map(u128::from), used.into(), true, true);
    Metrics {
        cost_usd,
        tokens: integer(
            cap.tokens,
            total.tokens,
            !total.missing_tokens,
            !total.missing_tokens || total.metered > 0,
        ),
        attempts: count(cap.attempts, total.attempts),
        sessions: count(cap.sessions, total.sessions),
        wall_seconds: count(cap.wall_seconds, total.wall_seconds(now)),
    }
}

pub(crate) fn budget_view(
    scope: Scope,
    limits: &Limits,
    registry: &Registry,
    mut measure: impl FnMut(Budget, Option<&str>) -> rusqlite::Result<Metrics>,
) -> rusqlite::Result<BudgetView> {
    let metrics = if let Some(&cap) = limits.get(&scope) {
        measure(cap, None)?
    } else {
        Metrics::default()
    };
    let mut providers = Vec::new();
    for entry in registry.entries() {
        if let Some(&cap) = entry.limits.get(&scope) {
            let metrics = measure(cap, Some(&entry.id))?;
            if metrics.configured() {
                providers.push(ProviderLimits {
                    provider: entry.id.clone(),
                    metrics,
                });
            }
        }
    }
    Ok(BudgetView { metrics, providers })
}

pub(crate) fn budget(
    db: &Connection,
    now: i64,
    limits: &Limits,
    registry: &Registry,
) -> rusqlite::Result<Value> {
    let view = budget_view(Scope::Day, limits, registry, |cap, provider| {
        Ok(metrics(&limits::daily(db, now, provider)?, now, cap))
    })?;
    let configured = !view.providers.is_empty() || view.metrics.configured();
    let mut result = json!(view);
    result["day"] = json!(today(db, now)?);
    result["when_reached"] = json!(configured.then_some(concat!(
        "Factory refuses the next call. Running calls may finish. ",
        "The run stays gate_held until an operator uses run release-limit or run raise-limit."
    )));
    Ok(result)
}

fn snapshot(
    store: Option<&Store>,
    read: impl FnOnce(&Connection, i64) -> Result<Value>,
) -> Result<Value> {
    let empty;
    let connection = if let Some(store) = store {
        &store.connection
    } else {
        empty = Connection::open_in_memory()?;
        &empty
    };
    let _snapshot = connection
        .is_autocommit()
        .then(|| connection.unchecked_transaction())
        .transpose()?;
    let now = limits::clock(connection)?;
    read(connection, now)
}

/// Summarize a local day or month. An absent store has no recorded calls.
///
/// # Errors
/// Returns an error for invalid calendar dates or unreadable history.
pub fn report(
    store: Option<&Store>,
    day: Option<&str>,
    month: Option<&str>,
    limits: &Limits,
    registry: &Registry,
) -> Result<Value> {
    ensure!(day.is_none() || month.is_none(), "choose a day or a month");
    snapshot(store, |db, now| {
        let mut result = period(db, now, day, month, false)?;
        result["budget"] = budget(db, now, limits, registry)?;
        Ok(result)
    })
}

/// Read both local periods and the live limits at one instant.
///
/// # Errors
/// Returns an error if the history or calendar cannot be read.
pub fn console(store: Option<&Store>, limits: &Limits, registry: &Registry) -> Result<Value> {
    snapshot(store, |db, now| {
        let local = today(db, now)?;
        let day = period(db, now, Some(&local), None, true)?;
        let month = period(db, now, None, Some(&local[..7]), true)?;
        let mut unreadable = Vec::new();
        let view = budget_view(
            Scope::Day,
            limits,
            registry,
            |cap, provider| match limits::daily(db, now, provider) {
                Ok(total) => Ok(metrics(&total, now, cap)),
                Err(rusqlite::Error::FromSqlConversionFailure(10, ..)) => {
                    unreadable.push(provider.map(str::to_owned));
                    Ok(metrics(&limits::Total::default(), now, cap))
                }
                Err(error) => Err(error),
            },
        )?;
        Ok(
            json!({"today":day,"month":month,"budget":view,"unreadable":unreadable,
        "live":limits::live::rows(db,now,limits,registry)?}),
        )
    })
}

fn period(
    db: &Connection,
    now: i64,
    day: Option<&str>,
    month: Option<&str>,
    public: bool,
) -> Result<Value> {
    let local = today(db, now)?;
    let (kind, value, date, step) = if let Some(month) = month {
        ("month", month, format!("{month}-01"), "+1 month")
    } else {
        let day = day.unwrap_or(&local);
        ("day", day, day.to_owned(), "+1 day")
    };
    let valid: bool = db.query_row("SELECT date(?1,'+0 days') IS ?1", [&date], |r| r.get(0))?;
    ensure!(
        valid && date.len() == 10,
        "expected a valid local day YYYY-MM-DD or month YYYY-MM"
    );
    let (from, until, start, end) = bounds(db, &date, step)?;
    let usage = Breakdown::load(db, from, until, public)?;
    let features = groups(
        usage.features,
        |key| json!({"tracker":key.0,"issue":key.1,"runs":usage.runs[&key].len()}),
    );
    Ok(
        json!({"version":1,"period":{"kind":kind,"value":value,"from":start,"until":end,"timezone":"local"},
      "total":usage.total.value(),"limit_checks":usage.checks.value(),
      "by_role":groups(usage.roles,|(role,agent)|json!({"role":role,"agent":agent})),
      "by_model":groups(usage.models,|(provider,model,source)|json!({"provider":provider,"model":model,"model_source":source})),
      "by_project":groups(usage.projects,|(workspace,project)|json!({"workspace":workspace,"project":project})),
      "by_feature":features}),
    )
}
