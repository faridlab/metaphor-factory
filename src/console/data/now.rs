use crate::console::{
    now as floor,
    work::{self, Stage},
};
use metaphor_factory::{estimate::rest::Remaining, overlap::Mode, run::RunStatus, spend};
use serde::Deserialize;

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
    history: &Remaining,
    store: &Store,
    path: &Path,
    clock: &Clock,
) -> anyhow::Result<Moving> {
    let audit = &row.audit;
    let run = &audit.run;
    let stage = work::moving_stage(audit, row.baseline);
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
        forecast: forecast(history, run),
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
    let moving = if let Some(store) = store.filter(|_| !floor.moving.is_empty()) {
        let history = Remaining::load(store);
        floor
            .moving
            .iter()
            .map(|row| moving(row, &history, store, path, clock))
            .collect::<anyhow::Result<List<_>>>()?
    } else {
        List::empty()
    };
    let shared_work = store.map_or_else(List::empty, |_| shared(config, &floor));
    let report = spend::report(
        store,
        None,
        None,
        &config.provider_limits,
        &config.providers,
    )?;
    let total = &report["total"];
    let attempts = u64::deserialize(&total["attempts"])?;
    let calls_without_cost = u64::deserialize(&total["without_cost"])?;
    let spend_today = Cost {
        usd: total["cost_usd"].as_f64(),
        calls_with_cost: attempts - calls_without_cost,
        calls_without_cost,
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
