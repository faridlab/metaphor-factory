use std::collections::BTreeMap;

use super::{
    Connection, PathBuf, Registration, Result, Serialize, Store, Target, ensure, registrations,
};
use crate::{
    presence::Settings,
    run::{RunId, RunStatus},
};

#[derive(Serialize)]
pub struct Overview {
    pub version: u32,
    pub read_at: String,
    pub workspaces: Vec<Workspace>,
    pub separation: Separation,
    pub unassigned: Counts,
}

#[derive(Serialize)]
pub struct Separation {
    pub code: &'static str,
    pub memory: &'static str,
    pub sign_ins: &'static str,
    pub rules: &'static str,
}

#[derive(Serialize)]
pub struct Workspace {
    pub name: String,
    pub client: Option<String>,
    pub added_at: i64,
    #[serde(flatten)]
    pub counts: Counts,
    pub spaces: Vec<Space>,
    pub connections: Vec<Link>,
}

#[derive(Serialize)]
pub struct Space {
    pub name: String,
    pub workspace: String,
    pub folder: PathBuf,
    pub folder_state: &'static str,
    pub message: Option<String>,
    pub target: Target,
    pub tracker: Option<String>,
    pub added_at: i64,
    #[serde(flatten)]
    pub counts: Counts,
}

#[derive(Serialize)]
pub struct Link {
    pub from: String,
    pub to: String,
    pub reason: String,
    pub shares_memory: bool,
    pub added_at: i64,
}

#[derive(Clone, Copy, Serialize)]
pub struct Counts {
    pub runs_moving: Option<u64>,
    pub decisions_waiting: Option<u64>,
}

impl Counts {
    fn zero() -> Self {
        Self {
            runs_moving: Some(0),
            decisions_waiting: Some(0),
        }
    }
    fn add(&mut self, other: Self) {
        let sum = |a: Option<u64>, b| a.zip(b).map(|(x, y)| x + y);
        self.runs_moving = sum(self.runs_moving, other.runs_moving);
        self.decisions_waiting = sum(self.decisions_waiting, other.decisions_waiting);
    }
}

pub(super) struct Assignment {
    id: RunId,
    pub(super) identity: Option<String>,
    dispatched: Option<bool>,
}

// Compare all usage rows, including unknown hashes. Joining to spaces before
// taking min/max would incorrectly discard contradictory evidence.
pub(super) fn assignments(db: &Connection) -> Result<Vec<Assignment>> {
    let mut query = db.prepare(&format!(
        "WITH targets(id,dispatched,w,p) AS (
        SELECT r.id,q.dispatched,{} FROM runs r
        LEFT JOIN queue_entries q ON q.run_id=r.id LEFT JOIN run_controls x ON x.run_id=r.id
    ), hashes AS (
        SELECT a.run_id,min(u.project) lo,max(u.project) hi FROM attempts a
        JOIN attempt_usage u ON u.attempt_id=a.id GROUP BY a.run_id
    )
    SELECT t.id,t.dispatched,CASE WHEN h.lo IS NULL THEN pair.identity
        WHEN h.lo=h.hi AND (pair.identity IS NULL OR pair.identity=h.lo) THEN checkout.identity END
    FROM targets t LEFT JOIN hashes h ON h.run_id=t.id
    LEFT JOIN spaces pair ON pair.target_workspace=t.w AND pair.target_project=t.p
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
    // The registry writer holds an immediate transaction. The audit reader
    // takes its own short transaction for each active run.
    let reader = Store::open_for_read(&store.path)?;
    let mut busy = Vec::new();
    for run in assignments(&store.connection)? {
        if run.identity.as_ref() == Some(&space.identity)
            && (run.dispatched == Some(false) || run.moving(&reader, None)?)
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
) -> Result<BTreeMap<Option<String>, Counts>> {
    let decisions = store
        .queue_decisions_with_presence(settings)
        .ok()
        .map(|rows| {
            rows.into_iter()
                .map(|d| d.item.run.id.get())
                .collect::<std::collections::BTreeSet<_>>()
        });
    let empty = Counts {
        runs_moving: Some(0),
        decisions_waiting: decisions.as_ref().map(|_| 0),
    };
    let mut counts = BTreeMap::from([(None, empty)]);
    for space in all {
        counts.insert(Some(space.identity.clone()), empty);
    }
    for run in assignments(&store.connection)? {
        let count = Counts {
            runs_moving: run.moving(store, settings).ok().map(u64::from),
            decisions_waiting: decisions
                .as_ref()
                .map(|set| u64::from(set.contains(&run.id.get()))),
        };
        counts.entry(run.identity).or_insert(empty).add(count);
    }
    Ok(counts)
}

fn workspaces(db: &Connection) -> Result<Vec<Workspace>> {
    let mut query =
        db.prepare("SELECT name,client,added_at FROM client_workspaces ORDER BY name")?;
    let mut list = query
        .query_map([], |r| {
            Ok(Workspace {
                name: r.get(0)?,
                client: r.get(1)?,
                added_at: r.get(2)?,
                counts: Counts::zero(),
                spaces: Vec::new(),
                connections: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut links = db.prepare(
        "SELECT user_space,used_space,reason,share_memory,added_at
        FROM space_connections WHERE workspace=?1 ORDER BY user_space,used_space",
    )?;
    for workspace in &mut list {
        workspace.connections = links
            .query_map([&workspace.name], |r| {
                Ok(Link {
                    from: r.get(0)?,
                    to: r.get(1)?,
                    reason: r.get(2)?,
                    shares_memory: r.get(3)?,
                    added_at: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(list)
}

/// Collect current evidence without pinning a read transaction during Git and lease checks.
///
/// # Errors
/// Returns an error if the registry itself cannot be inspected.
pub fn overview(store: Option<&Store>, settings: Option<&Settings>) -> Result<Overview> {
    let clock = Connection::open_in_memory()?;
    let mut view = Overview {
        version: 1,
        read_at: clock.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ','now')", [], |r| {
            r.get(0)
        })?,
        workspaces: Vec::new(),
        unassigned: Counts::zero(),
        separation: Separation {
            code: "not_required",
            memory: "by_connection",
            sign_ins: "one_account_per_provider_shared_by_all",
            rules: "not_inherited_from_workspace",
        },
    };
    let Some(store) = store else { return Ok(view) };
    if super::schema_version(&store.connection)? < super::SPACES_VERSION {
        return Ok(view);
    }
    view.workspaces = workspaces(&store.connection)?;
    let all = registrations(Some(store))?;
    let mut counts = collect_counts(store, settings, &all)?;
    view.unassigned = counts.remove(&None).unwrap_or_else(Counts::zero);
    for space in all {
        let (folder_state, message) = space.state().unwrap_or(("unchecked", None));
        if let Some(group) = view
            .workspaces
            .iter_mut()
            .find(|w| w.name == space.workspace)
        {
            let mut totals = counts
                .remove(&Some(space.identity))
                .unwrap_or_else(Counts::zero);
            if folder_state == "other_repository" {
                view.unassigned.add(totals);
                totals = Counts::zero();
            }
            group.counts.add(totals);
            group.spaces.push(Space {
                name: space.name,
                workspace: space.workspace,
                folder: space.root,
                folder_state,
                message,
                target: space.target,
                tracker: space.tracker,
                added_at: space.added_at,
                counts: totals,
            });
        }
    }
    if view
        .workspaces
        .iter()
        .filter(|w| !w.spaces.is_empty())
        .count()
        > 1
    {
        view.separation.code = "confined_runs_only";
    }
    Ok(view)
}
