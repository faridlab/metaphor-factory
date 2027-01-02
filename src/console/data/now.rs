use crate::console::{
    now as floor,
    work::{self, Stage},
};
use metaphor_factory::{estimate::rest::Remaining, overlap::Mode};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Agent, Clock, Config, Cost, Identity, List, Path, Serialize, Store, Words, command,
    forecast::{Forecast, forecast},
    status::{self, Reason},
    steps,
    stuck::{self, Stuck},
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
    new_work: Option<status::Pause>,
    failed: List<status::Failure>,
    overlaps: List<Overlap>,
    contract_warnings: List<Value>,
    providers: Vec<status::Provider>,
}

#[derive(Serialize)]
struct Summary {
    sentence: String,
    moving: usize,
    waiting_on_you: usize,
    queued: usize,
    held: usize,
    failed: usize,
}

impl Summary {
    fn new(floor: &floor::Floor, failed: usize, services: usize) -> Self {
        let moving = floor.moving.len();
        let waiting_on_you = floor.decisions.len() + services;
        let queued = floor.queued.len();
        let held = floor.held.len();
        let sentence = format!(
            "{} · Failed in the last 24 hours: {failed}",
            floor.with_services(services)
        );
        Self {
            sentence,
            moving,
            waiting_on_you,
            queued,
            held,
            failed,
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
    stuck: Option<Stuck>,
    command: String,
}

fn moving(
    store: &Store,
    row: &floor::Moving,
    history: &Remaining,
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
    let args = if row.can_cancel {
        format!("run cancel {number}")
    } else {
        format!("console follow {number}")
    };
    Ok(Moving {
        stuck: stuck::one(store, audit, clock)?,
        identity: Identity::new(run, row.project.as_ref()),
        stage: status::stage(stage),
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
    decision: Reason,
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
    reason: QueueReason,
}

#[derive(Serialize)]
struct QueueReason {
    code: &'static str,
    sentence: String,
}

fn queued(
    config: &Config,
    floor: &floor::Floor,
    pause: Option<&status::Pause>,
) -> List<QueueEntry> {
    let mut queued: Vec<_> = floor.queued.iter().collect();
    queued.sort_by_key(|row| (row.turn, row.run.id.get()));
    queued
        .into_iter()
        .enumerate()
        .map(|(index, row)| QueueEntry {
            identity: Identity::new(&row.run, row.project.as_ref()),
            position: index + 1,
            queued_at: None,
            reason: if let Some(stop) = pause.filter(|_| floor.queue_stopped || row.decision_limit) {
                QueueReason {
                    code: stop.code,
                    sentence: stop.sentence.clone(),
                }
            } else if row.decision_limit {
                let limit = config.decision_limits.per_project;
                QueueReason {
                    code: "decisions_open",
                    sentence: format!(
                        "This project has reached its limit of {limit} open decisions. Hotfixes and repairs can still start."
                    ),
                }
            } else {
                QueueReason {
                    code: row.reason.code,
                    sentence: row.reason.sentence.into(),
                }
            },
        })
        .collect()
}

#[derive(Serialize)]
struct Paused {
    #[serde(flatten)]
    identity: Identity,
    reason: Reason,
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
        .filter(|row| row.held && row.other.is_some() && config.overlap.mode == Mode::Hold)
        .map(|row| Shared {
            code: "overlap",
            sentence: description(row),
            held_by_run_id: row.other,
            waiting_run_ids: vec![row.id],
            since: None,
        })
        .collect()
}

#[derive(Serialize)]
struct Overlap {
    files: Option<usize>,
    sentence: String,
    run_ids: Vec<i64>,
    advice: Option<String>,
}

fn description(row: &floor::Overlap) -> String {
    let peer = match (row.other, row.pull) {
        (Some(other), _) => format!("run {other}"),
        (_, Some(pull)) => format!("open pull request {pull}"),
        _ => "other work".into(),
    };
    format!("Run {} and {peer} {}.", row.id, row.area)
}

fn overlaps(rows: &[floor::Overlap]) -> List<Overlap> {
    rows.iter()
        .map(|row| Overlap {
            files: None,
            sentence: description(row),
            run_ids: std::iter::once(row.id).chain(row.other).collect(),
            advice: row
                .order
                .as_deref()
                .and_then(metaphor_factory::commands::console_text),
        })
        .collect()
}

fn clean(value: &mut Value) {
    match value {
        Value::String(text) => *text = super::name(text),
        Value::Array(items) => {
            for item in items {
                clean(item);
            }
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                clean(field);
            }
        }
        _ => {}
    }
}

fn contract_warnings(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<List<Value>> {
    let mut items = Vec::new();
    for warning in metaphor_factory::spaces::warnings(store, false)? {
        if warning.registered
            && config.includes_project(warning.dependent.as_ref())
            && config.includes_project(warning.changed.as_ref())
        {
            let mut item = serde_json::to_value(&warning)?;
            clean(&mut item);
            item["warned_at"] = json!(clock.unix(warning.warned_at));
            item["command"] = json!(command(path, &format!("space acknowledge {}", warning.id)));
            items.push(item);
        }
    }
    Ok(List::bounded(items))
}

pub(super) fn overview(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Overview> {
    let (mut floor, history, report) = floor::overview(config, store)?;
    if config.overlap.mode == Mode::Off
        && let Some(db) = store
    {
        floor.overlaps = floor::overlaps(db, &floor.held)?;
    }
    let moving = if let (Some(history), Some(db)) = (history, store) {
        floor
            .moving
            .iter()
            .map(|row| moving(db, row, &history, path, clock))
            .collect::<anyhow::Result<_>>()?
    } else {
        List::empty()
    };
    let shared_work = store.map_or_else(List::empty, |_| shared(config, &floor));
    let total = &report["total"];
    let attempts = u64::deserialize(&total["attempts"])?;
    let unpriced = u64::deserialize(&total["without_cost"])?;
    let spend_today = Cost {
        usd: total["cost_usd"].as_f64(),
        priced: attempts - unpriced,
        unpriced,
    };
    let db = || store.ok_or_else(|| anyhow::anyhow!("missing run records"));
    let waiting_on_you = floor
        .decisions
        .iter()
        .map(|item| {
            let run = &item.item.run;
            let number = run.id.get();
            let words = super::meaning(item);
            let read = match words.code {
                "technical_plan" => format!("console show {number}"),
                "architecture_decision" | "product_plan" => format!("run report show {number}"),
                _ => format!("console show {number} --findings"),
            };
            Ok(Owner {
                identity: Identity::new(run, item.project.as_ref()),
                decision: Reason::new(config, db()?, run.id, words)?,
                risk: item.risk,
                waiting_since: item.waiting_since.as_deref().and_then(|s| clock.time(s)),
                command: command(path, &read),
            })
        })
        .collect::<anyhow::Result<_>>()?;
    let new_work = status::pause(config, floor.queue_stopped, &floor.decisions);
    let queued = queued(config, &floor, new_work.as_ref());
    let held = floor
        .held
        .iter()
        .map(|row| {
            let fallback = format!("console show {}", row.run.id.get());
            let args = row.action.as_deref().unwrap_or(&fallback);
            Ok(Paused {
                identity: Identity::new(&row.run, row.project.as_ref()),
                reason: Reason::new(config, db()?, row.run.id, row.reason)?,
                held_since: row.since.as_deref().and_then(|at| clock.time(at)),
                command: command(path, args),
            })
        })
        .collect::<anyhow::Result<_>>()?;
    let failed = status::failed(config, store, path, clock)?;
    Ok(Overview {
        summary: Summary::new(
            &floor,
            failed.total,
            super::production::waiting(config, path, store, clock)?.len(),
        ),
        failed,
        contract_warnings: contract_warnings(config, path, store, clock)?,
        providers: status::providers(config, store, clock)?,
        overlaps: overlaps(&floor.overlaps),
        new_work,
        spend_today,
        moving,
        waiting_on_you,
        queued,
        held,
        shared_work,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_require_both_current_projects_for_scoped_readers() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("factory.json");
        std::fs::write(&path, r#"{"version":1,"state_dir":"state"}"#)?;
        let mut config = Config::load(&path)?;
        let store = Store::open_for_write(&config.database_path())?;
        let db = rusqlite::Connection::open(config.database_path())?;
        db.execute_batch("INSERT INTO client_workspaces VALUES('group',NULL,0);
            INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,added_at)
            VALUES('group','shop','apps','web','/web','first',0),('group','api','apps','service','/api','second',0);
            INSERT INTO runs VALUES(1,'fixture',1,'approved');
            INSERT INTO attempts(id,run_id,status) VALUES(1,1,'completed');
            INSERT INTO contract_checks VALUES(1,1,1);
            INSERT INTO contract_warnings(run_id,attempt_id,workspace,user_space,user_identity,used_space,used_identity,
                revision,delivery,reason,contracts,files,files_total,highest_attempt_id,warned_at)
            VALUES(1,1,'group','shop','first','api','second','revision','branch','calls API','[\"api\"]',
                '[{\"path\":\"api/data\",\"old_path\":null,\"change\":\"added\"}]',1,1,1);")?;
        let clock = Clock::new()?;
        let count = |config: &Config| -> anyhow::Result<usize> {
            let view = overview(config, &path, Some(&store), &clock)?;
            assert_eq!(
                view.contract_warnings.total,
                view.contract_warnings.items.len()
            );
            Ok(view.contract_warnings.total)
        };
        let web = ("apps".to_owned(), "web".to_owned());
        let service = ("apps".to_owned(), "service".to_owned());
        assert_eq!(count(&config)?, 1);
        for project in [&web, &service] {
            config.read_projects = Some(vec![project.clone()]);
            assert_eq!(count(&config)?, 0);
        }
        config.read_projects = Some(vec![web, service]);
        assert_eq!(count(&config)?, 1);
        db.execute("DELETE FROM spaces WHERE name='api'", [])?;
        assert_eq!(count(&config)?, 0);
        config.read_projects = None;
        assert_eq!(count(&config)?, 1);
        Ok(())
    }
}
