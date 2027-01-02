//! Estimates are read-only descriptions of prior work. They never affect dispatch.
mod history;
pub mod rest;
#[cfg(all(test, unix))]
mod tests;
#[cfg(unix)]
mod warnings;

#[cfg(unix)]
use crate::{
    limits::{self, Limits, Scope},
    registry::Registry,
    spend::money,
};
use crate::{run::RunStatus, store::Store};
#[cfg(unix)]
use history::Sample;
pub use history::gate_name;
use history::{History, MINIMUM};
#[cfg(unix)]
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[cfg(unix)]
const ROLES: [&str; 5] = ["implement", "review", "plan", "report", "compatibility"];
#[cfg(unix)]
const TOO_FEW: &str = "Fewer than five comparable runs reached a result.";
const UNREADABLE: &str = "Could not read the run history.";

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Selection {
    provider: String,
    model: Option<String>,
}

#[cfg(unix)]
impl Selection {
    pub(crate) fn new(provider: &str, model: Option<&str>) -> Self {
        Self {
            provider: provider.to_owned(),
            model: model.map(str::to_owned),
        }
    }
}

/// Selections from a resolved policy, including the source project identity.
pub struct Target {
    pub(crate) workflow: String,
    pub(crate) digest: String,
    pub(crate) models: BTreeMap<String, Selection>,
    pub(crate) project: Option<String>,
}

#[derive(Clone, Copy, Serialize)]
struct Range<T> {
    low: T,
    typical: T,
    high: T,
    runs: usize,
}

fn range<T: Copy + PartialOrd>(values: impl Iterator<Item = Option<T>>) -> Option<Range<T>> {
    let mut sorted: Vec<_> = values.flatten().collect();
    let runs = sorted.len();
    if runs < MINIMUM {
        return None;
    }
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = |percent: usize| sorted[(runs * percent).div_ceil(100) - 1];
    Some(Range {
        low: rank(10),
        typical: rank(50),
        high: rank(90),
        runs,
    })
}

#[cfg(unix)]
impl Range<f64> {
    fn rounded(self) -> Self {
        Self {
            low: money(self.low),
            typical: money(self.typical),
            high: money(self.high),
            ..self
        }
    }
}

#[cfg(unix)]
struct Measures {
    seconds: Option<Range<u64>>,
    tokens: Option<Range<u128>>,
    cost: Option<Range<f64>>,
    complete: bool,
}

#[cfg(unix)]
impl Sample<'_> {
    fn prices(&self) -> (Vec<Value>, Option<Range<f64>>, bool) {
        let mut known = Vec::new();
        let mut reported = false;
        let mut roles = Vec::new();
        for role in ROLES {
            let mut calls = self
                .records
                .iter()
                .flat_map(|run| &run.calls)
                .filter(|call| call.role == role)
                .peekable();
            if calls.peek().is_none() && self.basis["models"].get(role).is_none() {
                continue;
            }
            let cost = range(self.records.iter().map(|run| run.cost(role)));
            let reason = if cost.is_some() {
                known.push(role);
                reported |= self.records.iter().any(|run| {
                    run.cost(role).is_some() && run.calls.iter().any(|c| c.role == role)
                });
                None
            } else if self.records.len() >= MINIMUM && calls.all(|call| call.cost.is_none()) {
                Some("No call in this role reported a cost.")
            } else {
                Some("Fewer than five runs have complete costs for this role.")
            };
            roles.push(json!({"role":role,"cost_usd":cost.map(Range::rounded),"reason":reason}));
        }
        // An unused role has a real zero. It cannot establish a total on its own.
        let total = if reported {
            range(
                self.records
                    .iter()
                    .map(|run| known.iter().map(|role| run.cost(role)).sum::<Option<f64>>()),
            )
        } else {
            None
        };
        let complete = known.len() == roles.len();
        (roles, total, complete)
    }

    fn price(cost: Option<Range<f64>>, complete: bool) -> Option<Value> {
        cost.map(|r| {
            let mut value = json!(r.rounded());
            value["complete"] = json!(complete);
            value
        })
    }

    fn answer(
        &self,
        limits: &Limits,
        registry: &Registry,
        day: Option<(&limits::Total, i64)>,
        missing: Option<&str>,
    ) -> Value {
        let active = self.duration();
        let (roles, cost, complete) = self.prices();
        let measures = Measures {
            seconds: range(self.records.iter().map(|r| r.provider_seconds())),
            tokens: range(self.records.iter().map(|r| r.tokens())),
            cost,
            complete,
        };
        let (warnings, skipped) = warnings::compare(&measures, limits, registry, day);
        let price = Self::price(cost, complete);
        let known = self.records.len() >= MINIMUM;
        let reason = missing.or_else(|| {
            if !known {
                Some(TOO_FEW)
            } else if active.is_none()
                || measures.seconds.is_none()
                || measures.tokens.is_none()
                || cost.is_none()
            {
                Some("Some measures have fewer than five complete records.")
            } else {
                None
            }
        });
        json!({"version":1,"known":known,"reason":reason,"basis":self.basis,
          "active_seconds":active,"provider_seconds":measures.seconds,"tokens":measures.tokens,
          "cost_usd":price,"roles":roles,"warnings":warnings,"not_compared":skipped})
    }
}

#[cfg(unix)]
fn calculate(
    db: &Connection,
    now: i64,
    target: &Target,
    limits: &Limits,
    registry: &Registry,
) -> rusqlite::Result<Value> {
    let history = History::load(db)?;
    let day = limits
        .contains_key(&Scope::Day)
        .then(|| limits::daily(db, now, None))
        .transpose()?;
    Ok(history
        .sample(target, None)
        .answer(limits, registry, day.as_ref().map(|d| (d, now)), None))
}

#[cfg(unix)]
impl Target {
    /// Preview usage, including configured limits that cannot be compared.
    #[must_use]
    pub fn estimate(
        &self,
        source: Result<&Store, &str>,
        limits: &Limits,
        registry: &Registry,
    ) -> Value {
        let reason = match source {
            Ok(store) => {
                if let Ok(value) = store.read_snapshot(|| {
                    let db = &store.connection;
                    Ok(calculate(db, limits::clock(db)?, self, limits, registry)?)
                }) {
                    return value;
                }
                UNREADABLE
            }
            Err(reason) => reason,
        };
        History::default()
            .sample(self, None)
            .answer(limits, registry, None, Some(reason))
    }
}

impl Store {
    /// Keep one SQLite read cursor alive across audit calls. Each audit opens
    /// and commits its own transaction, but the cursor pins the read snapshot.
    ///
    /// # Errors
    /// Returns an error if the snapshot or the requested data cannot be read.
    pub fn read_snapshot<T>(&self, read: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
        let mut query = self
            .connection
            .prepare("SELECT rootpage FROM sqlite_schema WHERE name='runs'")?;
        let mut rows = query.query([])?;
        anyhow::ensure!(rows.next()?.is_some(), "missing run history");
        read()
    }
}
