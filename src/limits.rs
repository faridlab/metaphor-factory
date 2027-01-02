//! Operator budgets over the existing attempt history.
mod holds;
pub(crate) mod live;
mod workspace;
pub use workspace::{WorkspaceBudget, WorkspaceLimits, WorkspaceUsage};
pub mod wait;

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::run::{RunId, RunStatus};
use crate::store::{Store, StoreError};

#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Run,
    Issue,
    Project,
    Day,
    #[serde(skip_deserializing)]
    Workspace,
    #[serde(skip_deserializing)]
    WorkspaceDay,
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Run => "run",
            Self::Issue => "issue",
            Self::Project => "project",
            Self::Day => "day",
            Self::Workspace => "workspace",
            Self::WorkspaceDay => "workspace-day",
        })
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sessions: Option<u64>,
    pub attempts: Option<u64>,
    pub(crate) wall_seconds: Option<u64>,
    pub(crate) tokens: Option<u128>,
    #[serde(default, deserialize_with = "price")]
    pub cost_usd: Option<f64>,
}

fn price<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<f64>, D::Error> {
    let value = Option::<f64>::deserialize(input)?;
    if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
        return Err(serde::de::Error::custom(
            "cost_usd must be finite and nonnegative",
        ));
    }
    Ok(value)
}

// A projection belongs to a running review only. Keep it separate from
// provider-reported usage, including after interruption or recovery.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reservation {
    tokens: u64,
    cost_usd: f64,
}

impl Reservation {
    pub(crate) fn valid(self) -> bool {
        self.tokens > 0
            && i64::try_from(self.tokens).is_ok()
            && self.cost_usd.is_finite()
            && self.cost_usd > 0.0
    }
}

pub type Limits = BTreeMap<Scope, Budget>;

pub(crate) fn needs_usage(limits: &Limits) -> bool {
    limits
        .values()
        .any(|cap| cap.tokens.is_some() || cap.cost_usd.is_some())
}

pub(crate) fn check_usage(
    provider: Option<crate::model_policy::Provider>,
    limits: &Limits,
) -> Result<(), crate::supervisor::ExecutionError> {
    if provider == Some(crate::model_policy::Provider::Generic) && needs_usage(limits) {
        return Err(
            crate::provider::ProviderError::InvalidField("generic CLI usage is unknown").into(),
        );
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Total {
    pub(crate) sessions: u64,
    pub(crate) attempts: u64,
    seconds: u64,
    running: Vec<(i64, i64)>,
    pub(crate) tokens: u128,
    pub(crate) cost: f64,
    pub(crate) missing_tokens: bool,
    pub(crate) missing_cost: bool,
    calls: u64,
    pub(crate) priced: u64,
    pub(crate) metered: u64,
}

impl Total {
    pub(crate) fn add(&mut self, other: &Self, now: i64) {
        self.sessions += other.sessions;
        self.attempts += other.attempts;
        self.seconds = self.seconds.saturating_add(other.wall_seconds(now));
        self.tokens += other.tokens;
        self.cost += other.cost;
        self.missing_tokens |= other.missing_tokens;
        self.missing_cost |= other.missing_cost;
        self.calls += other.calls;
        self.priced += other.priced;
        self.metered += other.metered;
    }

    pub(crate) fn wall_seconds(&self, now: i64) -> u64 {
        self.running
            .iter()
            .fold(self.seconds, |sum, &(from, deadline)| {
                sum.saturating_add(now.min(deadline).max(from).abs_diff(from))
            })
    }
}

#[derive(Debug)]
pub struct Reached {
    pub scope: Scope,
    pub workspace: Option<String>,
    pub metric: &'static str,
    pub used: String,
    pub limit: String,
    warning: String,
}

impl std::error::Error for Reached {}

impl fmt::Display for Reached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "provider limit reached for {} {} (used {}, limit {}){}",
            self.label(),
            self.metric,
            self.used,
            self.limit,
            self.warning
        )
    }
}

impl Reached {
    #[must_use]
    pub fn label(&self) -> String {
        self.scope.label(self.workspace.as_deref())
    }
}

fn reached<T: PartialOrd + ToString>(used: &T, limit: Option<&T>) -> Option<(String, String)> {
    let limit = limit?;
    (used >= limit).then(|| (used.to_string(), limit.to_string()))
}

fn decide(
    limits: &Limits,
    totals: &BTreeMap<Scope, Total>,
    now: i64,
    workspace: Option<&str>,
) -> Result<String, Reached> {
    let mut warning = String::new();
    for (scope, cap) in limits {
        let total = &totals[scope];
        for (missing, metric) in [
            (cap.tokens.is_some() && total.missing_tokens, "tokens"),
            (cap.cost_usd.is_some() && total.missing_cost, "cost_usd"),
        ] {
            if missing {
                let _ = write!(
                    warning,
                    ". {} {metric} total incomplete, exact usage cannot be measured",
                    scope.label(workspace)
                );
                if scope.is_workspace() && metric == "cost_usd" {
                    let _ = write!(
                        warning,
                        " ({} of {} calls reported no cost)",
                        total.calls - total.priced,
                        total.calls
                    );
                }
            }
        }
    }
    for (&scope, cap) in limits {
        let total = &totals[&scope];
        for (metric, values) in [
            ("sessions", reached(&total.sessions, cap.sessions.as_ref())),
            ("attempts", reached(&total.attempts, cap.attempts.as_ref())),
            (
                "wall_seconds",
                reached(&total.wall_seconds(now), cap.wall_seconds.as_ref()),
            ),
            ("tokens", reached(&total.tokens, cap.tokens.as_ref())),
            ("cost_usd", reached(&total.cost, cap.cost_usd.as_ref())),
        ] {
            if let Some((used, limit)) = values {
                return Err(Reached {
                    scope,
                    workspace: workspace
                        .filter(|_| scope.is_workspace())
                        .map(str::to_owned),
                    metric,
                    used,
                    limit,
                    warning,
                });
            }
        }
    }
    Ok(warning)
}

fn reservation(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<Reservation>> {
    row.get::<_, Option<String>>(10)?
        .map(|text| {
            serde_json::from_str::<Reservation>(&text).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    10,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()
}

const CALL_COLUMNS: &str = "unixepoch(a.started_at), unixepoch(a.finished_at),
                u.input_tokens, u.output_tokens, u.cost_usd, t.timeout_seconds,
                a.status='cancelled' AND EXISTS(SELECT 1 FROM attempt_events e WHERE e.attempt_id=a.id AND e.name='owner_stopped'),
                CASE WHEN a.status='running' THEN (
                    SELECT d.summary FROM attempt_events e JOIN event_details d ON d.event_id=e.id
                    WHERE e.attempt_id=a.id AND e.name='review_reservation'
                ) END";

fn totals(
    db: &Connection,
    id: RunId,
    project: &str,
    now: i64,
    limits: &Limits,
    provider_id: Option<&str>,
    workspace: Option<&str>,
) -> rusqlite::Result<BTreeMap<Scope, Total>> {
    let midnight: i64 = db.query_row(
        "SELECT unixepoch(?1,'unixepoch','localtime','start of day','utc')",
        [now],
        |row| row.get(0),
    )?;
    let totals: BTreeMap<_, Total> = limits.keys().map(|&key| (key, Total::default())).collect();
    let (membership, include, digest) = if limits.keys().any(|scope| scope.is_workspace()) {
        (
            workspace::MEMBERSHIP,
            " OR in_workspace",
            workspace.map(crate::history::digest),
        )
    } else {
        ("", "", None)
    };
    let mut query = db.prepare(&format!(
        "SELECT a.run_id = current_run.id, r.tracker = current_run.tracker AND r.issue = current_run.issue,
                u.project IS ?2, {CALL_COLUMNS}{membership}
         FROM attempts a JOIN runs r ON r.id=a.run_id JOIN runs current_run ON current_run.id=?1
         LEFT JOIN attempt_usage u ON u.attempt_id=a.id
         LEFT JOIN attempt_timeouts t ON t.attempt_id=a.id
         WHERE a.status != 'not_started'
           AND (?8 IS NULL OR EXISTS (SELECT 1 FROM attempt_models m WHERE m.attempt_id=a.id AND m.provider=?8))
           AND (
            (?3 AND a.run_id=?1) OR (?4 AND r.tracker=current_run.tracker AND r.issue=current_run.issue)
            OR (?5 AND u.project=?2) OR (?6 AND (a.finished_at IS NULL OR unixepoch(a.finished_at)>=?7)){include})"))?;
    let args = params![
        id.get(),
        project,
        limits.contains_key(&Scope::Run),
        limits.contains_key(&Scope::Issue),
        limits.contains_key(&Scope::Project),
        limits.contains_key(&Scope::Day),
        midnight,
        provider_id,
        workspace,
        digest
    ];
    let count = query.parameter_count();
    let rows = query.query(&args[..count])?;
    accumulate(rows, totals, midnight)
}

fn accumulate(
    mut rows: rusqlite::Rows<'_>,
    mut totals: BTreeMap<Scope, Total>,
    midnight: i64,
) -> rusqlite::Result<BTreeMap<Scope, Total>> {
    while let Some(row) = rows.next()? {
        for (&scope, total) in &mut totals {
            let include = match scope {
                Scope::Run => row.get(0)?,
                Scope::Issue => row.get(1)?,
                Scope::Project => row.get(2)?,
                Scope::Day => true,
                Scope::Workspace | Scope::WorkspaceDay => row.get(11)?,
            };
            if include {
                count_call(row, total, scope, midnight)?;
            }
        }
    }
    Ok(totals)
}

fn count_call(
    row: &rusqlite::Row<'_>,
    total: &mut Total,
    scope: Scope,
    midnight: i64,
) -> rusqlite::Result<()> {
    let start: i64 = row.get(3)?;
    let end: Option<i64> = row.get(4)?;
    let input: Option<i64> = row.get(5)?;
    let output: Option<i64> = row.get(6)?;
    let cost: Option<f64> = row.get(7)?;
    let reserved = reservation(row)?;
    // Older attempts lack an exact timeout. Both workflow and compatibility
    // policies allowed at most one hour. Bound the original interval before
    // clipping it to the local day, even if recovery happened much later.
    let timeout = row.get::<_, Option<i64>>(8)?.unwrap_or(3600);
    let deadline = start.saturating_add(timeout);
    let from = if matches!(scope, Scope::Day | Scope::WorkspaceDay) {
        start.max(midnight)
    } else {
        start
    };
    if let Some(end) = end {
        total.seconds = total
            .seconds
            .saturating_add(end.min(deadline).max(from).abs_diff(from));
    } else {
        total.sessions += 1;
        total.running.push((from, deadline));
    }
    // Attribute indivisible reports and reservations to the day of dispatch.
    if start < from {
        return Ok(());
    }
    if !row.get::<_, bool>(9)? {
        total.attempts += 1;
    }
    // Distinguish a partial sum from a period with no reports at all.
    total.calls += 1;
    total.priced += u64::from(cost.is_some() || reserved.is_some());
    total.metered += u64::from(input.is_some() || output.is_some() || reserved.is_some());
    if let Some(value) = reserved {
        total.tokens += u128::from(value.tokens);
        total.cost += value.cost_usd;
        return Ok(());
    }
    total.missing_tokens |= input.is_none() || output.is_none();
    total.missing_cost |= cost.is_none();
    for count in [input, output].into_iter().flatten() {
        total.tokens += u128::from(count.unsigned_abs());
    }
    if let Some(amount) = cost {
        total.cost += amount;
    }
    Ok(())
}

pub(crate) fn daily(db: &Connection, now: i64, provider: Option<&str>) -> rusqlite::Result<Total> {
    report_total(db, now, provider, Scope::Day, "")
}

pub(crate) fn project(
    db: &Connection,
    now: i64,
    identity: &str,
    provider: Option<&str>,
) -> rusqlite::Result<Total> {
    report_total(db, now, provider, Scope::Project, identity)
}

// Day and project totals do not depend on the current run. Supply an
// existing row for the admission query's join.
fn report_total(
    db: &Connection,
    now: i64,
    provider: Option<&str>,
    scope: Scope,
    identity: &str,
) -> rusqlite::Result<Total> {
    use crate::store::{LIMITS_VERSION, TELEMETRY_VERSION, schema_version};

    let version = schema_version(db)?;
    if version < 2 {
        return Ok(Total::default());
    }
    let Some(id) = db.query_row("SELECT min(id) FROM runs", [], |row| {
        row.get::<_, Option<i64>>(0)
    })?
    else {
        return Ok(Total::default());
    };
    let limits = Limits::from([(scope, Budget::default())]);
    let mut result = if version >= LIMITS_VERSION {
        let run = RunId::new(id).map_err(|_| rusqlite::Error::InvalidQuery)?;
        totals(db, run, identity, now, &limits, provider, None)?
    } else {
        let (midnight, _) = wait::day(db, now)?;
        let usage = if version >= TELEMETRY_VERSION {
            "attempt_usage"
        } else {
            "(SELECT NULL attempt_id,NULL input_tokens,NULL output_tokens,NULL cost_usd)"
        };
        let models = if version >= 8 {
            "attempt_models"
        } else {
            "(SELECT NULL attempt_id,NULL provider)"
        };
        let mut query = db.prepare(&format!(
            "SELECT NULL,NULL,NULL,unixepoch(a.started_at),unixepoch(a.finished_at),
                    u.input_tokens,u.output_tokens,u.cost_usd,NULL,0,NULL
             FROM attempts a LEFT JOIN {usage} u ON u.attempt_id=a.id
             LEFT JOIN {models} m ON m.attempt_id=a.id
             WHERE a.status!='not_started' AND (?1 IS NULL OR m.provider=?1)
             AND (a.finished_at IS NULL OR unixepoch(a.finished_at)>=?2)"
        ))?;
        accumulate(
            query.query((provider, midnight))?,
            BTreeMap::from([(Scope::Day, Total::default())]),
            midnight,
        )?
    };
    Ok(result.remove(&scope).unwrap_or_default())
}

pub(crate) fn clock(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT unixepoch()", [], |row| row.get(0))
}

pub(crate) fn backoff(
    db: &Connection,
    provider: &str,
    now: i64,
    at_least: u32,
) -> rusqlite::Result<()> {
    let first = at_least.clamp(5, crate::outage::MAX_PAUSE);
    db.execute(
        "INSERT INTO provider_pauses(provider,seconds,until_time) VALUES(?1,?3,?2+?3)
        ON CONFLICT(provider) DO UPDATE SET seconds=min(?4,max(?3,seconds*2)),
        until_time=max(until_time,?2+min(?4,max(?3,seconds*2)))",
        (provider, now, first, crate::outage::MAX_PAUSE),
    )?;
    Ok(())
}

impl Store {
    /// Apply the operator's configuration for this connection.
    #[must_use]
    pub fn with_limits(mut self, mut limits: Limits) -> Self {
        limits.retain(|_, cap| cap.configured());
        self.limits = limits;
        self
    }

    pub(crate) fn check_pause(&self, provider: &str, now: i64) -> Result<(), StoreError> {
        if let Some((until, waiting)) = wait::deadline(&self.connection, provider, now)? {
            return Err(StoreError::Paused {
                provider: provider.into(),
                until,
                next_step: if waiting {
                    "Waiting for a successful check. See `queue status`."
                } else {
                    "Wait for the short pause to end."
                },
            });
        }
        Ok(())
    }

    /// Defer a new workflow before taking a claim or probing a provider.
    ///
    /// # Errors
    /// Returns the provider and deadline if a cooldown is active.
    pub fn check_providers_available(
        &self,
        adapters: [Option<crate::model_policy::Provider>; 2],
    ) -> Result<(), StoreError> {
        self.check_account_limits(
            adapters.map(|a| {
                (
                    a,
                    a.map_or("unknown", crate::model_policy::Provider::as_str),
                )
            }),
            &self.limits,
        )
    }

    pub(crate) fn check_account_limits(
        &self,
        adapters: [(Option<crate::model_policy::Provider>, &str); 2],
        limits: &Limits,
    ) -> Result<(), StoreError> {
        let now = clock(&self.connection)?;
        // IDs using one adapter share the signed-in account and its rate limit.
        // Switching models or registry entries must never bypass a pause.
        for (kind, account) in adapters {
            let Some(adapter) = kind else { continue };
            check_usage(Some(adapter), limits)?;
            self.check_pause(account, now)?;
        }
        Ok(())
    }

    pub(crate) fn record_limit_hold(&self, id: RunId, reason: &str) -> rusqlite::Result<()> {
        let tx = self
            .connection
            .is_autocommit()
            .then(|| self.connection.unchecked_transaction())
            .transpose()?;
        self.connection.execute(
            "INSERT INTO limit_holds(run_id,reason) VALUES(?1,?2)
             ON CONFLICT(run_id) DO UPDATE SET reason=excluded.reason,released=0",
            (id.get(), reason),
        )?;
        self.connection
            .execute("DELETE FROM limit_waits WHERE run_id=?1", [id.get()])?;
        // Low-level executions have no workflow finalizer. In a workflow,
        // publication and worker cleanup still determine the final status.
        if self.connection.execute(
            "UPDATE runs SET status='gate_held' WHERE id=?1 AND status='registered'",
            [id.get()],
        )? == 1
        {
            self.limit_stop(id)?;
        }
        self.connection.execute(
            "INSERT INTO run_controls(run_id,waiting_since) VALUES(?1,CURRENT_TIMESTAMP)
             ON CONFLICT(run_id) DO UPDATE SET waiting_since=CURRENT_TIMESTAMP",
            [id.get()],
        )?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(())
    }

    pub(crate) fn note_missing_usage(
        limits: &Limits,
        db: &Connection,
        id: RunId,
        attempt: i64,
        extra: Option<&Limits>,
    ) -> rusqlite::Result<()> {
        let (tokens, cost): (bool, bool) = db.query_row(
            "SELECT input_tokens IS NULL OR output_tokens IS NULL, cost_usd IS NULL
             FROM attempt_usage WHERE attempt_id=?1",
            [attempt],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let budgets = || {
            limits
                .values()
                .chain(extra.into_iter().flat_map(Limits::values))
        };
        let missing_tokens = tokens && budgets().any(|cap| cap.tokens.is_some());
        let missing_cost = cost && budgets().any(|cap| cap.cost_usd.is_some());
        let field = match (missing_tokens, missing_cost) {
            (true, true) => "tokens and cost_usd",
            (true, false) => "tokens",
            (false, true) => "cost_usd",
            _ => return Ok(()),
        };
        notice(
            db,
            id,
            &format!(
                "{field} incomplete, exact usage cannot be measured. Attempts and wall time still apply."
            ),
        )
    }

    // BEGIN IMMEDIATE must cover both the snapshot and the running attempt insert.
    pub(crate) fn admission(
        &self,
        id: RunId,
        project: &str,
        adapter: &dyn crate::provider::Adapter,
    ) -> Result<Transaction<'_>, StoreError> {
        self.reserve_admission(id, project, adapter, None)
    }

    pub(crate) fn review_width(
        &self,
        project: &std::path::Path,
        adapter: &dyn crate::provider::Adapter,
        requested: usize,
        priced: bool,
    ) -> Result<usize, StoreError> {
        Ok(self
            .project_limits(project)?
            .values()
            .chain(adapter.extra_limits().into_iter().flat_map(Limits::values))
            .fold(requested, |width, cap| {
                if !priced && (cap.tokens.is_some() || cap.cost_usd.is_some()) {
                    return 1;
                }
                let sessions = cap
                    .sessions
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(width);
                width.min(sessions.max(1))
            }))
    }

    pub(crate) fn reserve_admission(
        &self,
        id: RunId,
        project: &str,
        adapter: &dyn crate::provider::Adapter,
        reservation: Option<Reservation>,
    ) -> Result<Transaction<'_>, StoreError> {
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let now = clock(&tx)?;
        let account = adapter.account();
        self.check_pause(account, now)?;
        let workspace = self.project_workspace(project)?;
        let global = self.effective_limits(id, workspace.as_deref())?;
        let local = adapter
            .extra_limits()
            .map(|limits| (Some(adapter.provider_id()), limits));
        for (provider_id, limits) in (!global.is_empty())
            .then_some((None, &global))
            .into_iter()
            .chain(local)
        {
            check_usage(adapter.provider(), limits)?;
            let name = workspace.as_deref();
            let history = totals(&tx, id, project, now, limits, provider_id, name)?;
            let decision = decide(limits, &history, now, name).and_then(|warning| {
                if let Some(value) = reservation {
                    for (&scope, cap) in limits {
                        let total = &history[&scope];
                        let tokens = total.tokens + u128::from(value.tokens);
                        let cost = total.cost + value.cost_usd;
                        if let Some(limit) = cap.tokens
                            && tokens > limit
                        {
                            return Err(Reached {
                                scope,
                                workspace: name.filter(|_| scope.is_workspace()).map(str::to_owned),
                                metric: "tokens",
                                used: tokens.to_string(),
                                limit: limit.to_string(),
                                warning,
                            });
                        }
                        if let Some(limit) = cap.cost_usd
                            && cost > limit
                        {
                            return Err(Reached {
                                scope,
                                workspace: name.filter(|_| scope.is_workspace()).map(str::to_owned),
                                metric: "cost_usd",
                                used: cost.to_string(),
                                limit: limit.to_string(),
                                warning,
                            });
                        }
                    }
                }
                Ok(warning)
            });
            match decision {
                Ok(warning) => {
                    if !warning.is_empty() {
                        notice(&tx, id, &warning)?;
                    }
                }
                Err(reason) => {
                    self.record_limit_hold(id, &reason.to_string())?;
                    tx.commit()?;
                    return Err(StoreError::Limit(Box::new(reason)));
                }
            }
        }
        Ok(tx)
    }
}

fn notice(db: &Connection, id: RunId, warning: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO limit_notices(run_id,warning) VALUES(?1,?2)",
        (id.get(), warning.trim_start_matches(". ")),
    )?;
    Ok(())
}

#[derive(Serialize)]
pub struct Raise {
    scope: String,
    metric: String,
    previous: String,
    value: String,
    reason: String,
    recorded_at: String,
}

impl Budget {
    #[must_use]
    pub fn configured(&self) -> bool {
        self.sessions.is_some()
            || self.attempts.is_some()
            || self.wall_seconds.is_some()
            || self.tokens.is_some()
            || self.cost_usd.is_some()
    }

    fn raise(&mut self, metric: &str, value: &str) -> Option<String> {
        fn increase<T: PartialOrd + ToString + std::str::FromStr>(
            slot: &mut Option<T>,
            value: &str,
        ) -> Option<String> {
            let new = value.parse::<T>().ok()?;
            let current = slot.as_mut()?;
            if new > *current {
                return Some(std::mem::replace(current, new).to_string());
            }
            None
        }
        match metric {
            "sessions" => increase(&mut self.sessions, value),
            "attempts" => increase(&mut self.attempts, value),
            "wall_seconds" => increase(&mut self.wall_seconds, value),
            "tokens" => increase(&mut self.tokens, value),
            "cost_usd" if value.parse::<f64>().is_ok_and(f64::is_finite) => {
                increase(&mut self.cost_usd, value)
            }
            _ => None,
        }
    }
}

fn apply_raise(
    limits: &mut Limits,
    workspace: Option<&str>,
    scope: &str,
    metric: &str,
    value: &str,
) {
    if let Some((_, budget)) = limits
        .iter_mut()
        .find(|(key, _)| key.label(workspace) == scope)
    {
        budget.raise(metric, value);
    }
}

/// The operator action to apply under the workflow lease.
#[derive(Clone, Copy)]
pub enum Change<'a> {
    Raise {
        scope: Scope,
        metric: &'a str,
        value: &'a str,
        operator: &'a str,
        reason: &'a str,
    },
    Release,
}

pub const LIMIT_CHANGED: &str = "The run changed while you were deciding. Repeat the command.";

/// Facts identifying the hold shown at confirmation, including repeated holds
/// that happen to have the same wording.
#[derive(PartialEq, Eq)]
pub struct LimitState {
    status: RunStatus,
    workspace: Option<String>,
    reason: Option<String>,
    last_change: i64,
    checkpoint: bool,
    pub request: Option<String>,
    pub queue: Option<String>,
}

impl LimitState {
    #[must_use]
    pub fn label(&self, scope: Scope) -> String {
        scope.label(self.workspace.as_deref())
    }

    #[must_use]
    pub fn held_workspace(&self) -> Option<String> {
        Reached::parse(self.reason.as_deref()?)?.workspace
    }

    #[must_use]
    pub fn unstarted(&self) -> bool {
        self.status == RunStatus::Registered && !self.checkpoint
    }
}

impl Store {
    fn effective_limits(&self, id: RunId, workspace: Option<&str>) -> rusqlite::Result<Limits> {
        let mut limits = self.merged_limits(workspace);
        if limits.is_empty() {
            return Ok(limits);
        }
        for raise in self.raises(id)? {
            apply_raise(
                &mut limits,
                workspace,
                &raise.scope,
                &raise.metric,
                &raise.value,
            );
        }
        Ok(limits)
    }

    pub(crate) fn raises(&self, id: RunId) -> rusqlite::Result<Vec<Raise>> {
        self.connection
            .prepare(
                "SELECT scope,metric,previous,value,reason,recorded_at
            FROM limit_raises WHERE run_id=?1 ORDER BY id",
            )?
            .query_map([id.get()], |row| {
                Ok(Raise {
                    scope: row.get(0)?,
                    metric: row.get(1)?,
                    previous: row.get(2)?,
                    value: row.get(3)?,
                    reason: row.get(4)?,
                    recorded_at: row.get(5)?,
                })
            })?
            .collect()
    }

    fn check_raise(
        &self,
        id: RunId,
        scope: Scope,
        metric: &str,
        value: &str,
    ) -> anyhow::Result<(RunStatus, String, String)> {
        self.ensure_current(id)?;
        let status = self.run(id)?.status;
        anyhow::ensure!(
            matches!(status, RunStatus::Registered | RunStatus::GateHeld),
            "run is not available"
        );
        let workspace = self.run_workspace(id)?;
        if scope.is_workspace() && workspace.is_none() {
            anyhow::bail!(
                "run {} belongs to no workspace with a configured limit",
                id.get()
            );
        }
        let previous = self
            .effective_limits(id, workspace.as_deref())?
            .get_mut(&scope)
            .and_then(|cap| cap.raise(metric, value))
            .ok_or_else(|| {
                anyhow::anyhow!("supply a higher value for a configured provider limit")
            })?;
        Ok((status, previous, scope.label(workspace.as_deref())))
    }

    /// Record an operator exception for one configured threshold on one run.
    ///
    /// # Errors
    /// Rejects stale runs, unsafe attribution and values that do not increase a limit.
    pub fn raise_limit(
        &self,
        id: RunId,
        scope: Scope,
        metric: &str,
        value: &str,
        operator: &str,
        reason: &str,
    ) -> anyhow::Result<()> {
        self.change_limit(
            id,
            Change::Raise {
                scope,
                metric,
                value,
                operator,
                reason,
            },
            || Ok(self.limit_state(id)?),
        )
    }

    /// Read the hold and the original direct request without changing the run.
    ///
    /// # Errors
    /// Returns an error when the run or checkpoint cannot be read.
    pub fn limit_state(&self, id: RunId) -> Result<LimitState, StoreError> {
        use crate::store::{CHECKPOINT_VERSION, HISTORY_VERSION, LIMITS_VERSION, schema_version};
        use rusqlite::OptionalExtension;

        // Confirmation can be the first command after a Factory upgrade.
        let version = schema_version(&self.connection)?;
        let status = self.run(id)?.status;
        let reason = if version >= LIMITS_VERSION {
            self.connection
                .query_row(
                    "SELECT reason FROM limit_holds WHERE run_id=?1 AND released=0",
                    [id.get()],
                    |row| row.get(0),
                )
                .optional()?
        } else {
            None
        };
        let last_change = if version >= HISTORY_VERSION {
            self.connection.query_row(
                "SELECT coalesce(max(seq),0) FROM history_entries WHERE target='run:'||?1
                 AND action IN ('limit-release','limit-raise') AND decision='recorded'",
                [id.get()],
                |row| row.get(0),
            )?
        } else {
            0
        };
        let saved = if version >= CHECKPOINT_VERSION {
            self.connection
                .query_row(
                    "SELECT request FROM run_checkpoints WHERE run_id=?1",
                    [id.get()],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
        } else {
            None
        };
        Ok(LimitState {
            status,
            workspace: self.run_workspace(id)?,
            reason,
            last_change,
            checkpoint: saved.is_some(),
            request: saved.flatten(),
            queue: if version >= 6 {
                self.queue_request(id)?
            } else {
                None
            },
        })
    }

    /// Recheck the operator's preview under the same lease as the change.
    /// Return the state used for that preview so it can be compared before writing.
    ///
    /// # Errors
    /// A failed recheck or an invalid change leaves the hold and limits intact.
    pub fn change_limit(
        &self,
        id: RunId,
        change: Change<'_>,
        verify: impl FnOnce() -> anyhow::Result<LimitState>,
    ) -> anyhow::Result<()> {
        let _lease = self.lock_workflow(id)?;
        // Git and the brief can take time. Only hold the database writer for
        // the final state comparison and the change itself.
        let verified = verify()?;
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        anyhow::ensure!(self.limit_state(id)? == verified, LIMIT_CHANGED);
        let Change::Raise {
            scope,
            metric,
            value,
            operator,
            reason,
        } = change
        else {
            self.ensure_current(id)?;
            self.release_hold(id)?;
            tx.commit()?;
            return Ok(());
        };
        anyhow::ensure!(value.len() <= 64, "invalid provider limit value");
        let scanner = crate::secret_scan::Scanner::new(self.state_dir()?, &[]);
        for (name, text) in [("operator", operator), ("reason", reason)] {
            anyhow::ensure!(
                !text.trim().is_empty() && text.len() <= 256 && !text.chars().any(char::is_control),
                "invalid {name}"
            );
            scanner.check(name, text)?;
        }
        let (status, previous, label) = self.check_raise(id, scope, metric, value)?;
        tx.execute(
            "INSERT INTO limit_raises(run_id,scope,metric,previous,value,operator,reason)
            VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![id.get(), label, metric, previous, value, operator, reason],
        )?;
        crate::history::append(
            &tx,
            &crate::history::Entry::run("limit-raise", id).details(serde_json::json!({
                "operator":operator, "reason":reason, "scope":label,
                "metric":metric, "value":value, "previous":previous
            })),
        )?;
        self.connection
            .execute("DELETE FROM limit_waits WHERE run_id=?1", [id.get()])?;
        if status == RunStatus::GateHeld {
            self.release_hold(id)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Recheck a held run on the next dispatch, for example after midnight.
    ///
    /// # Errors
    /// Only an idle run held for a provider limit can be released.
    pub fn release_limit(&self, id: RunId) -> anyhow::Result<()> {
        self.change_limit(id, Change::Release, || Ok(self.limit_state(id)?))
    }

    fn release_hold(&self, id: RunId) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.run(id)?.status == RunStatus::GateHeld
                && !self.cancel_requested(id)?
                && self.connection.execute(
                    "UPDATE limit_holds SET released=1 WHERE run_id=?1 AND released=0",
                    [id.get()]
                )? == 1,
            "run is not held for a provider limit"
        );
        crate::history::append(
            &self.connection,
            &crate::history::Entry::run("limit-release", id),
        )?;
        self.restart_dispatch(id)?;
        Ok(())
    }

    pub(crate) fn restart_dispatch(&self, id: RunId) -> Result<(), StoreError> {
        self.connection
            .execute("DELETE FROM limit_waits WHERE run_id=?1", [id.get()])?;
        self.set_status(id, RunStatus::Registered)?;
        self.connection.execute(
            "UPDATE run_controls SET waiting_since=NULL WHERE run_id=?1",
            [id.get()],
        )?;
        self.connection.execute(
            "UPDATE queue_entries SET dispatched=0,hold_reason=NULL WHERE run_id=?1",
            [id.get()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
