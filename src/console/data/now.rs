use crate::console::{now as floor, work::Stage};
use metaphor_factory::{overlap::Mode, run::RunStatus};
use rusqlite::{Connection, OpenFlags};

use super::{
    Agent, Clock, Config, Cost, Identity, List, Path, Serialize, Store, Words, command,
    decisions::OwnerDecision,
    forecast::{Forecast, forecast},
    steps,
};

#[derive(Serialize)]
pub(super) struct Overview {
    summary: Summary,
    spend_today: Cost,
    moving: List<Moving>,
    waiting_on_you: List<Owner>,
    queued: List<QueueEntry>,
    held: List<Paused>,
    shared_work: List<Shared>,
}

#[derive(Serialize)]
struct Summary {
    sentence: String,
    moving: usize,
    waiting_on_you: usize,
    queued: usize,
    held: usize,
}

impl Summary {
    fn new(floor: &floor::Floor) -> Self {
        let moving = floor.moving.len();
        let waiting_on_you = floor.decisions.len();
        let queued = floor.queued.len();
        let held = floor.held.len();
        let sentence = floor.sentence();
        Self {
            sentence,
            moving,
            waiting_on_you,
            queued,
            held,
        }
    }
}

#[derive(Serialize)]
struct Moving {
    #[serde(flatten)]
    identity: Identity,
    stage: Words,
    step: Words,
    #[serde(flatten)]
    agent: Agent,
    started_at: Option<String>,
    in_step_seconds: Option<i64>,
    #[serde(flatten)]
    forecast: Forecast,
    cost: Cost,
    command: String,
}

fn moving(
    row: &floor::Moving,
    config: &Config,
    store: &Store,
    path: &Path,
    clock: &Clock,
) -> anyhow::Result<Moving> {
    let audit = &row.audit;
    let run = &audit.run;
    let stage = match run.status {
        RunStatus::Checking => Stage::Checks,
        RunStatus::Reviewing => Stage::Review,
        RunStatus::Registered => Stage::Waiting,
        _ if row.baseline => Stage::Checks,
        _ => Stage::Progress,
    };
    let step = if stage == Stage::Checks {
        steps::GATE
    } else if let Some(step) = row.attempt().and_then(steps::kind) {
        step
    } else if stage == Stage::Review {
        steps::REVIEW
    } else {
        steps::IMPLEMENT
    };
    let number = run.id.get();
    let args = if run.status == RunStatus::Cancelling || !store.stage_record(run.id)?.can_cancel {
        format!("console follow {number}")
    } else {
        format!("run cancel {number}")
    };
    Ok(Moving {
        identity: Identity::new(run, row.project.as_ref()),
        stage: stage.words(),
        step,
        agent: Agent::from_attempt(row.attempt()),
        started_at: steps::first(audit).and_then(|at| clock.time(at)),
        in_step_seconds: row.step_start().and_then(|at| clock.elapsed(at, None)),
        forecast: forecast(store, config, run),
        cost: Cost::run(audit),
        command: command(path, &args),
    })
}

#[derive(Serialize)]
struct Owner {
    #[serde(flatten)]
    identity: Identity,
    decision: Words,
    risk: &'static str,
    waiting_since: Option<String>,
    command: String,
}

#[derive(Serialize)]
struct QueueEntry {
    #[serde(flatten)]
    identity: Identity,
    position: usize,
    queued_at: Option<String>,
    reason: Words,
}

#[derive(Serialize)]
struct Paused {
    #[serde(flatten)]
    identity: Identity,
    reason: Words,
    held_since: Option<String>,
    command: String,
}

#[derive(Serialize)]
struct Shared {
    code: &'static str,
    sentence: String,
    held_by_run_id: Option<i64>,
    waiting_run_ids: Vec<i64>,
    since: Option<String>,
}

fn shared(config: &Config, floor: &floor::Floor) -> List<Shared> {
    if config.overlap.mode == Mode::Off {
        return [Shared {
            code: "not_checked",
            sentence: floor::NOT_CHECKED.into(),
            held_by_run_id: None,
            waiting_run_ids: vec![],
            since: None,
        }]
        .into_iter()
        .collect();
    }
    floor
        .overlaps
        .iter()
        .map(|row| {
            let peer = match (row.other, row.pull) {
                (Some(other), _) => format!("run {other}"),
                (_, Some(pull)) => format!("open pull request {pull}"),
                _ => "other work".into(),
            };
            let held_by_run_id = row
                .other
                .filter(|_| row.held && config.overlap.mode == Mode::Hold);
            Shared {
                code: "overlap",
                sentence: format!("Run {} and {peer} {}.", row.id, row.area),
                held_by_run_id,
                waiting_run_ids: held_by_run_id.map(|_| row.id).into_iter().collect(),
                since: None,
            }
        })
        .collect()
}

pub(super) fn overview(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Overview> {
    let floor = floor::collect(config, store)?;
    let (moving, shared_work, spend_today) = if let Some(store) = store {
        let items = floor
            .moving
            .iter()
            .map(|row| moving(row, config, store, path, clock))
            .collect::<anyhow::Result<List<_>>>()?;
        (
            items,
            shared(config, &floor),
            today(&config.database_path())?,
        )
    } else {
        (List::empty(), List::empty(), Cost::default())
    };
    let waiting_on_you = floor
        .decisions
        .iter()
        .map(|item| {
            let waiting = OwnerDecision::new(item, path, clock);
            Owner {
                identity: Identity::new(&item.item.run, item.project.as_ref()),
                decision: waiting.decision,
                risk: waiting.risk,
                waiting_since: waiting.waiting_since,
                command: waiting.command,
            }
        })
        .collect();
    // The board reads newest first. Workers take the lowest run ID first.
    let queued = floor
        .queued
        .iter()
        .rev()
        .enumerate()
        .map(|(index, row)| QueueEntry {
            identity: Identity::new(&row.run, row.project.as_ref()),
            position: index + 1,
            queued_at: None,
            reason: row.reason,
        })
        .collect();
    let held = floor
        .held
        .iter()
        .map(|row| {
            let action = if row.reason.code == "operator_paused" {
                "queue resume"
            } else {
                "console show"
            };
            Paused {
                identity: Identity::new(&row.run, row.project.as_ref()),
                reason: row.reason,
                held_since: row.since.as_deref().and_then(|at| clock.time(at)),
                command: command(path, &format!("{action} {}", row.run.id.get())),
            }
        })
        .collect();
    Ok(Overview {
        summary: Summary::new(&floor),
        spend_today,
        moving,
        waiting_on_you,
        queued,
        held,
        shared_work,
    })
}

// One aggregate, independent of the open runs. Old histories may predate usage.
fn today(path: &Path) -> rusqlite::Result<Cost> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if !db.table_exists(None, "attempts")? {
        return Ok(Cost::default());
    }
    let usage = if db.table_exists(None, "attempt_usage")? {
        "LEFT JOIN attempt_usage u ON u.attempt_id=a.id"
    } else {
        "LEFT JOIN (SELECT NULL AS cost_usd) u ON 0"
    };
    let query = format!(
        "SELECT sum(u.cost_usd),count(u.cost_usd),count(*)-count(u.cost_usd)
        FROM attempts a {usage} WHERE a.status!='not_started'
        AND date(CASE
            WHEN CAST(CAST(a.started_at AS INTEGER) AS TEXT)=a.started_at THEN datetime(a.started_at,'unixepoch')
            WHEN datetime(unixepoch(a.started_at),'unixepoch')=a.started_at THEN a.started_at
        END,'localtime')=date('now','localtime')");
    db.query_row(&query, [], |row| {
        Ok(Cost {
            usd: row.get(0)?,
            calls_with_cost: row.get(1)?,
            calls_without_cost: row.get(2)?,
        })
    })
}
