use std::collections::BTreeMap;

use super::{Connection, Serialize};
use crate::{
    limits::{self, Budget, Limits, Scope, Total},
    presence::Settings,
    registry::Registry,
    spend::{self, BudgetView, Sum},
};

#[derive(Clone, Copy)]
pub struct Sources<'a> {
    pub settings: Option<&'a Settings>,
    pub limits: &'a Limits,
    pub providers: &'a Registry,
}

#[derive(Serialize)]
pub struct SpendToday {
    pub day: String,
    pub cost_usd: Option<f64>,
    pub calls: u64,
    pub calls_without_cost: u64,
}

impl SpendToday {
    pub(super) fn new(day: &str, sum: &Sum) -> Self {
        Self {
            day: day.to_owned(),
            cost_usd: sum.cost_usd(),
            calls: sum.attempts,
            calls_without_cost: sum.without_cost,
        }
    }
}

// Accumulate unrounded admission counters once for each configured cap.
// A workspace is a sum of independent project budgets.
#[derive(Default)]
pub(super) struct Projects {
    totals: BTreeMap<Option<String>, (Budget, Total)>,
}

impl Projects {
    pub(super) fn include(
        &mut self,
        db: &Connection,
        now: i64,
        sources: Sources<'_>,
        identity: &str,
    ) -> rusqlite::Result<BudgetView> {
        spend::budget_view(
            Scope::Project,
            sources.limits,
            sources.providers,
            |cap, provider| {
                let total = limits::project(db, now, identity, provider)?;
                let (combined, usage) = self.totals.entry(provider.map(str::to_owned)).or_default();
                let add = |sum: Option<u64>, value: Option<u64>| {
                    value.map(|v| sum.unwrap_or_default().saturating_add(v))
                };
                combined.sessions = add(combined.sessions, cap.sessions);
                combined.attempts = add(combined.attempts, cap.attempts);
                combined.wall_seconds = add(combined.wall_seconds, cap.wall_seconds);
                combined.tokens = cap
                    .tokens
                    .map(|v| combined.tokens.unwrap_or_default().saturating_add(v));
                combined.cost_usd = cap
                    .cost_usd
                    .map(|v| combined.cost_usd.unwrap_or_default() + v);
                usage.add(&total, now);
                Ok(spend::metrics(&total, now, cap))
            },
        )
    }

    pub(super) fn limits(&self, now: i64, sources: Sources<'_>) -> rusqlite::Result<BudgetView> {
        spend::budget_view(
            Scope::Project,
            sources.limits,
            sources.providers,
            |_, provider| {
                Ok(self
                    .totals
                    .get(&provider.map(str::to_owned))
                    .map_or_else(spend::Metrics::default, |(cap, total)| {
                        spend::metrics(total, now, *cap)
                    }))
            },
        )
    }
}
