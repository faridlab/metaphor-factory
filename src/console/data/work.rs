use super::{Agent, Clock, Config, Identity, List, Serialize, Store, Words, name, project};
use crate::console::work::{self, STAGES};
use std::collections::BTreeSet;

#[derive(Serialize)]
pub(super) struct Board {
    filter: Filter,
    projects: List<String>,
    stages: Vec<Stage>,
}
#[derive(Serialize)]
struct Filter {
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
    held: Option<Words>,
    decision: Option<Words>,
    risk: Option<&'static str>,
}

pub(super) fn board(
    config: &Config,
    store: Option<&Store>,
    selected: Option<&str>,
    clock: &Clock,
) -> anyhow::Result<Board> {
    let filter = Filter {
        project: selected.map(name),
    };
    let board = work::collect(config, store, |target| {
        filter
            .project
            .as_ref()
            .is_none_or(|wanted| target.map(project).as_ref() == Some(wanted))
    })?;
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
            let words = stage.words();
            let total = column.total;
            let items = column
                .cards()
                .map(|card| Card {
                    identity: Identity::new(&card.run, card.project.as_ref()),
                    agent: card.agent,
                    in_stage_seconds: card.seconds.filter(|&s| s >= 0),
                    updated_at: card.updated.and_then(|s| clock.unix(s)),
                    held: card.held,
                    decision: card.decision,
                    risk: card.risk,
                })
                .collect();
            Stage {
                code: words.code,
                label: words.sentence,
                cards: List { items, total },
            }
        })
        .collect();
    Ok(Board {
        filter,
        projects,
        stages,
    })
}
