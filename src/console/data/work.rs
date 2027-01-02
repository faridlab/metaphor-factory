use super::{
    Agent, Clock, Config, Identity, List, Only, Serialize, Store, Words, name, project,
    status::{self, Reason},
    stuck::{self, Stuck},
};
use crate::console::work::{self, STAGES};
use metaphor_factory::run::RunStatus;
use std::collections::BTreeSet;

#[derive(Serialize)]
pub(super) struct Board {
    filter: Filter,
    projects: List<String>,
    stages: Vec<Stage>,
    not_shown: Closed,
}
#[derive(Serialize)]
struct Closed {
    cancelled: usize,
    replaced: usize,
}
#[derive(Serialize)]
struct Filter {
    only: Option<Only>,
    project: Option<String>,
}
#[derive(Serialize)]
struct Stage {
    code: &'static str,
    label: &'static str,
    #[serde(flatten)]
    cards: List<Card>,
}

#[derive(Serialize)]
struct Card {
    #[serde(flatten)]
    identity: Identity,
    #[serde(flatten)]
    agent: Agent,
    in_stage_seconds: Option<i64>,
    updated_at: Option<String>,
    held: Option<Reason>,
    decision: Option<Reason>,
    state: Option<Words>,
    stuck: Option<Stuck>,
    risk: Option<&'static str>,
}

pub(super) fn board(
    config: &Config,
    store: Option<&Store>,
    selected: Option<&str>,
    only: Option<Only>,
    clock: &Clock,
) -> anyhow::Result<Board> {
    let filter = Filter {
        only,
        project: selected.map(name),
    };
    let board = work::collect(
        config,
        store,
        |card| match only {
            Some(Only::WaitingOnYou) => card.decision.is_some(),
            Some(Only::Held) => card.held.is_some() && !failed(card),
            None => true,
        },
        |target| {
            filter
                .project
                .as_ref()
                .is_none_or(|wanted| target.map(project).as_ref() == Some(wanted))
        },
    )?;
    let projects = board
        .projects
        .values()
        .map(project)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let stages = STAGES
        .into_iter()
        .zip(board.columns)
        .map(|(stage, column)| {
            let words = status::stage(stage);
            let total = column.total;
            let items = column
                .cards()
                .map(|card| {
                    let db = store.ok_or_else(|| anyhow::anyhow!("missing run records"))?;
                    convert(config, db, card, clock)
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(Stage {
                code: words.code,
                label: words.sentence,
                cards: List { items, total },
            })
        })
        .collect::<anyhow::Result<_>>()?;
    Ok(Board {
        not_shown: Closed {
            cancelled: board.closed - board.replaced,
            replaced: board.replaced,
        },
        filter,
        projects,
        stages,
    })
}

fn failed(card: &work::Card) -> bool {
    matches!(
        card.run.status,
        RunStatus::Failed | RunStatus::NotReproduced
    )
}

fn convert(
    config: &Config,
    store: &Store,
    card: work::Card,
    clock: &Clock,
) -> anyhow::Result<Card> {
    let id = card.run.id;
    let reason = |words| Reason::new(config, store, id, words);
    let audit = config.audit(store, id)?;
    let state = if failed(&card) {
        let code = audit
            .stop
            .as_ref()
            .map_or(card.run.status.as_str(), |stop| stop.code.as_str());
        Some(Words::new("failed", work::stop_words(code).sentence))
    } else if card.run.status == RunStatus::ReportReady {
        Some(Words::new("report_ready", "The report is ready."))
    } else {
        None
    };
    Ok(Card {
        identity: Identity::new(&card.run, card.project.as_ref()),
        held: card
            .held
            .filter(|_| !failed(&card))
            .map(reason)
            .transpose()?,
        decision: card.decision.map(reason).transpose()?,
        state,
        stuck: stuck::one(store, &audit, clock)?,
        agent: card.agent,
        in_stage_seconds: card.seconds.filter(|&s| s >= 0),
        updated_at: card.updated.and_then(|s| clock.unix(s)),
        risk: card.risk,
    })
}
