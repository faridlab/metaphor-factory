use std::collections::BTreeMap;

use super::{
    Connection, Context, PathBuf, Registration, Result, Serialize, Sources, SpendToday, Store,
    Target, ensure, registrations, usage::Projects,
};
use crate::{
    presence::Settings,
    run::{RunId, RunStatus},
    spend::{self, BudgetView, Sum, Usage},
};

#[derive(Serialize)]
pub struct Overview {
    pub version: u32,
    pub read_at: String,
    pub workspaces: Vec<Workspace>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown_limits: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown_rules: Vec<String>,
    pub separation: Separation,
    pub unassigned: Counts,
}

#[derive(Serialize)]
pub struct Separation {
    pub code: &'static str,
    pub memory: &'static str,
    pub sign_ins: &'static str,
    pub rules: &'static str,
    pub cost: &'static str,
}

#[derive(Serialize)]
pub struct Workspace {
    pub name: String,
    pub client: Option<String>,
    pub added_at: i64,
    #[serde(flatten)]
    pub counts: Counts,
    pub limits: BudgetView,
    #[serde(rename = "workspace_limits", skip_serializing_if = "Option::is_none")]
    pub budget: Option<crate::limits::WorkspaceUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<serde_json::Value>,
    pub spaces: Vec<Space>,
    pub connections: Vec<Link>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub contract_warnings: Vec<super::Warning>,
}

#[derive(Serialize)]
pub struct Space {
    pub name: String,
    pub workspace: String,
    pub folder: PathBuf,
    pub sign_in: super::SignIn,
    pub folder_state: &'static str,
    pub message: Option<String>,
    pub target: Target,
    pub tracker: Option<String>,
    pub added_at: i64,
    #[serde(flatten)]
    pub counts: Counts,
    pub limits: BudgetView,
}

#[derive(Serialize)]
pub struct Link {
    pub from: String,
    pub to: String,
    pub reason: String,
    pub shares_sign_in: bool,
    pub shares_memory: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<String>,
    pub added_at: i64,
}

#[derive(Serialize)]
pub struct Counts {
    pub runs_moving: Option<u64>,
    pub decisions_waiting: Option<u64>,
    pub spend_today: SpendToday,
}

struct Summary {
    moving: Option<u64>,
    waiting: Option<u64>,
    spend: Sum,
}

impl Summary {
    fn zero() -> Self {
        Self {
            moving: Some(0),
            waiting: Some(0),
            spend: Sum::default(),
        }
    }

    fn counts(&self, day: &str) -> Counts {
        Counts {
            runs_moving: self.moving,
            decisions_waiting: self.waiting,
            spend_today: SpendToday::new(day, &self.spend),
        }
    }

    fn add(&mut self, other: &Self) {
        let sum = |a: Option<u64>, b| a.zip(b).map(|(x, y)| x + y);
        self.moving = sum(self.moving, other.moving);
        self.waiting = sum(self.waiting, other.waiting);
        self.spend.attempts += other.spend.attempts;
        self.spend.without_cost += other.spend.without_cost;
        if let Some(price) = other.spend.cost {
            *self.spend.cost.get_or_insert_default() += price;
        }
    }
}

pub(super) struct Assignment {
    pub(super) id: RunId,
    pub(super) conflict: bool,
    pub(super) identity: Option<String>,
    dispatched: Option<bool>,
}

// Compare all usage rows, including unknown hashes. Joining to spaces before
// taking min/max would incorrectly discard contradictory evidence.
pub(super) fn assignments(db: &Connection) -> Result<Vec<Assignment>> {
    let mut query = db.prepare(&format!(
        "WITH targets(id,dispatched,w,p,recorded_w,recorded_p) AS (
        SELECT r.id,q.dispatched,{},x.workspace,x.project FROM runs r
        LEFT JOIN queue_entries q ON q.run_id=r.id LEFT JOIN run_controls x ON x.run_id=r.id
    ), hashes AS (
        SELECT a.run_id,min(u.project) lo,max(u.project) hi FROM attempts a
        JOIN attempt_usage u ON u.attempt_id=a.id GROUP BY a.run_id
    )
    SELECT t.id,t.dispatched,CASE WHEN h.lo IS NULL THEN pair.identity
        WHEN h.lo=h.hi AND (pair.identity IS NULL OR pair.identity=h.lo) THEN checkout.identity END,
        (h.lo IS NOT NULL AND (h.lo<>h.hi OR (pair.identity IS NOT NULL AND pair.identity<>h.lo)))
        OR (t.w IS NOT NULL AND t.recorded_w IS NOT NULL AND t.w<>t.recorded_w)
        OR (t.p IS NOT NULL AND t.recorded_p IS NOT NULL AND t.p<>t.recorded_p)
    FROM targets t LEFT JOIN hashes h ON h.run_id=t.id
    LEFT JOIN spaces pair ON pair.target_workspace=coalesce(t.w,t.recorded_w) AND pair.target_project=coalesce(t.p,t.recorded_p)
    LEFT JOIN spaces checkout ON checkout.identity=h.lo",
        crate::queue::TARGET_COLUMNS
    ))?;
    let mut rows = query.query([])?;
    let mut result = Vec::new();
    while let Some(r) = rows.next()? {
        result.push(Assignment {
            id: RunId::new(r.get(0)?)?,
            dispatched: r.get(1)?,
            identity: r.get(2)?,
            conflict: r.get(3)?,
        });
    }
    Ok(result)
}

impl Assignment {
    fn moving(&self, store: &Store, settings: Option<&Settings>) -> Result<bool> {
        if !store.active_run(self.id)? {
            return Ok(false);
        }
        let status = store.audit_with_presence(self.id, settings)?.run.status;
        Ok(matches!(
            status,
            RunStatus::Implementing
                | RunStatus::Checking
                | RunStatus::Reviewing
                | RunStatus::Cancelling
        ) || (status == RunStatus::Registered && self.dispatched == Some(true)))
    }
}

pub(super) fn idle(store: &Store, space: &Registration) -> Result<()> {
    let mut busy = Vec::new();
    for run in assignments(&store.connection)? {
        if run.identity.as_ref() == Some(&space.identity)
            && (run.dispatched == Some(false) || store.active_run(run.id)?)
        {
            busy.push(run.id.get().to_string());
        }
    }
    ensure!(
        busy.is_empty(),
        "moving or queued runs: {}",
        busy.join(", ")
    );
    Ok(())
}

fn collect_counts(
    store: &Store,
    settings: Option<&Settings>,
    all: &[Registration],
    day: &str,
) -> Result<BTreeMap<Option<String>, Summary>> {
    let decisions = store
        .queue_decisions_with_presence(settings)
        .ok()
        .map(|rows| {
            rows.into_iter()
                .map(|d| d.item.run.id.get())
                .collect::<std::collections::BTreeSet<_>>()
        });
    let empty = || Summary {
        waiting: decisions.as_ref().map(|_| 0),
        ..Summary::zero()
    };
    let mut counts = BTreeMap::from([(None, empty())]);
    for space in all {
        counts.insert(Some(space.identity.clone()), empty());
    }
    let db = &store.connection;
    let mut owners = BTreeMap::new();
    for run in assignments(db)? {
        let count = Summary {
            moving: run.moving(store, settings).ok().map(u64::from),
            waiting: decisions
                .as_ref()
                .map(|set| u64::from(set.contains(&run.id.get()))),
            spend: Sum::default(),
        };
        owners.insert(run.id.get(), run.identity.clone());
        counts.entry(run.identity).or_insert_with(empty).add(&count);
    }
    let (from, until, _, _) = spend::bounds(db, day, "+1 day")?;
    let mut query = db.prepare(&spend::calls(super::schema_version(db)?))?;
    let mut rows = query.query((from, until))?;
    while let Some(row) = rows.next()? {
        let owner = owners.get(&row.get::<_, i64>(11)?).unwrap_or(&None);
        if let Some(group) = counts.get_mut(owner) {
            group.spend.add(&Usage::read(row)?);
        }
    }
    Ok(counts)
}

fn workspaces(store: &Store, day: &str) -> Result<Vec<Workspace>> {
    let db = &store.connection;
    let mut query =
        db.prepare("SELECT name,client,added_at FROM client_workspaces ORDER BY name")?;
    let mut list = query
        .query_map([], |r| {
            Ok(Workspace {
                name: r.get(0)?,
                client: r.get(1)?,
                added_at: r.get(2)?,
                counts: Summary::zero().counts(day),
                limits: BudgetView::default(),
                budget: None,
                rules: None,
                spaces: Vec::new(),
                connections: Vec::new(),
                contract_warnings: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let version = super::schema_version(db)?;
    let contracts = if version >= crate::store::CONTRACTS_VERSION {
        "contracts"
    } else {
        "'[]'"
    };
    let sharing = if version >= crate::store::SIGN_INS_VERSION {
        "share_sign_in"
    } else {
        "0"
    };
    let mut links = db.prepare(&format!(
        "SELECT user_space,used_space,reason,share_memory,added_at,{sharing},{contracts}
        FROM space_connections WHERE workspace=?1 ORDER BY user_space,used_space"
    ))?;
    for workspace in &mut list {
        let mut rows = links.query([&workspace.name])?;
        while let Some(r) = rows.next()? {
            workspace.connections.push(Link {
                from: r.get(0)?,
                to: r.get(1)?,
                reason: r.get(2)?,
                shares_memory: r.get(3)?,
                added_at: r.get(4)?,
                shares_sign_in: r.get(5)?,
                contracts: serde_json::from_str(&r.get::<_, String>(6)?)?,
            });
        }
    }
    for warning in super::warnings(Some(store), false)? {
        if warning.registered
            && let Some(group) = list.iter_mut().find(|w| w.name == warning.workspace)
        {
            group.contract_warnings.push(warning);
        }
    }
    Ok(list)
}

/// Collect current evidence without pinning a read transaction during Git and lease checks.
///
/// # Errors
/// Returns an error if the registry itself cannot be inspected.
pub fn overview(store: Option<&Store>, sources: Sources<'_>) -> Result<Overview> {
    let clock = Connection::open_in_memory()?;
    let now = crate::limits::clock(&clock)?;
    let day = spend::today(&clock, now)?;
    let mut view = Overview {
        version: 1,
        read_at: clock.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%SZ',?1,'unixepoch')",
            [now],
            |r| r.get(0),
        )?,
        workspaces: Vec::new(),
        unknown_limits: Vec::new(),
        unknown_rules: Vec::new(),
        unassigned: Summary::zero().counts(&day),
        separation: Separation {
            code: "not_required",
            memory: "by_connection",
            sign_ins: "one_account_per_provider_shared_by_all",
            rules: "not_inherited_from_workspace",
            cost: "counted_per_space_account_shared",
        },
    };
    let Some(store) = store else { return Ok(view) };
    view.unknown_rules = store.unknown_rules()?;
    if super::schema_version(&store.connection)? < super::SPACES_VERSION {
        return Ok(view);
    }
    let db = &store.connection;
    view.workspaces = workspaces(store, &day)?;
    view.unknown_limits = store.unknown_limits()?;
    let mut budgets = store.workspace_usage_at(db, now)?;
    let all = registrations(Some(store))?;
    let accounts = super::sign_in::Registry::load(store)?;
    if accounts.separated() {
        view.separation.sign_ins = "by_space_or_explicit_connection";
    }
    let mut descriptions = accounts.descriptions();
    let mut counts = collect_counts(store, sources.settings, &all, &day)?;
    let mut unassigned = counts.remove(&None).unwrap_or_else(Summary::zero);
    for group in &mut view.workspaces {
        let mut summary = Summary::zero();
        let mut projects = Projects::default();
        for space in all.iter().filter(|space| space.workspace == group.name) {
            let (folder_state, message) = space.state().unwrap_or_else(|_| {
                (
                    "unchecked",
                    Some("Factory could not check the Git repository.".into()),
                )
            });
            let mut totals = counts
                .remove(&Some(space.identity.clone()))
                .unwrap_or_else(Summary::zero);
            let limits = if folder_state == "other_repository" {
                unassigned.add(&totals);
                totals = Summary::zero();
                BudgetView::default()
            } else {
                projects.include(db, now, sources, &space.identity)?
            };
            summary.add(&totals);
            group.spaces.push(Space {
                name: space.name.clone(),
                workspace: space.workspace.clone(),
                folder: space.root.clone(),
                sign_in: descriptions
                    .remove(&space.key())
                    .context("space changed during overview")?,
                folder_state,
                message,
                target: space.target.clone(),
                tracker: space.tracker.clone(),
                added_at: space.added_at,
                counts: totals.counts(&day),
                limits,
            });
        }
        group.counts = summary.counts(&day);
        group.limits = projects.limits(now, sources)?;
        group.budget = budgets.remove(&group.name);
    }
    // Registrations can change while we read the run evidence.
    for remaining in counts.values() {
        unassigned.add(remaining);
    }
    view.unassigned = unassigned.counts(&day);
    if accounts.requires_confinement() {
        view.separation.code = "confined_runs_only";
    }
    Ok(view)
}
