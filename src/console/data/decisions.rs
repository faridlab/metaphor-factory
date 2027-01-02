use super::{
    Clock, Config, Decision, Identity, List, Path, Serialize, Store, Words,
    options::{Context, Response},
    status::{self, Reason},
    steps::Checks,
};

pub(in crate::console) fn meaning(decision: &Decision) -> Words {
    let code = if decision.reason == "question" && decision.technical_plan.is_some() {
        "technical_plan"
    } else {
        decision.reason
    };
    debug_assert!(metaphor_factory::queue::DECISION_REASONS.contains(&code));
    let sentence = match code {
        "technical_plan" => "Your decision on the technical plan",
        "approval" => "Your approval of the result",
        "question" => "Your answer to a question",
        "exception" => "Your decision on an exception",
        "changes_required" => "Your decision on review findings",
        "dependency_review" => "Your review of a new dependency",
        "integration_conflict" => "Your help with a merge conflict",
        "publication" => "Publishing the result to the tracker",
        "gate_failure" => "Your decision on a failed check",
        "limit" => "Your decision on a usage limit",
        "architecture_decision" => "Your architecture decision",
        "product_plan" => "Your decision on a product plan",
        _ => "Your decision",
    };
    Words::new(code, sentence)
}

#[derive(Serialize)]
pub(super) struct OwnerDecision {
    #[serde(flatten)]
    decision: Reason,
    risk: &'static str,
    waiting_since: Option<String>,
    #[serde(flatten)]
    pub response: Response,
}

impl OwnerDecision {
    pub fn new(context: &Context<'_>, clock: &Clock) -> anyhow::Result<Self> {
        let item = context.item;
        Ok(Self {
            decision: Reason::new(
                context.config,
                context.store,
                item.item.run.id,
                meaning(item),
            )?,
            risk: item.risk,
            waiting_since: item.waiting_since.as_deref().and_then(|s| clock.time(s)),
            response: context.response()?,
        })
    }
}

#[derive(Serialize)]
struct Source {
    code: &'static str,
    label: &'static str,
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    identity: Identity,
    kind: &'static str,
    source: Source,
    decision: Reason,
    risk: &'static str,
    waiting_since: Option<String>,
    deadline: Option<String>,
    #[serde(flatten)]
    response: Response,
}

fn row(
    config: &Config,
    path: &Path,
    store: &Store,
    clock: &Clock,
    item: &Decision,
    history: Option<&metaphor_factory::estimate::rest::Remaining>,
) -> anyhow::Result<Row> {
    let run = &item.item.run;
    let audit = config.audit(store, run.id)?;
    let action = crate::console::pages::data_command(store, &audit);
    let passed = if matches!(
        item.reason,
        "approval" | "gate_failure" | "changes_required" | "dependency_review"
    ) {
        Checks::read(store, &audit, &store.events_after(run.id, 0)?, clock)?.passed
    } else {
        None
    };
    let next = if item.reason == "limit" {
        store.next_command(&audit)?
    } else {
        None
    };
    let context = Context {
        history,
        config,
        store,
        path,
        item,
        audit: &audit,
        action: &action,
        next: next.as_ref(),
        passed,
    };
    let owner = OwnerDecision::new(&context, clock)?;
    let (kind, code, label) = if item.reason == "limit" {
        ("limit_hold", "now", "Factory now")
    } else {
        ("run_decision", "run", "One run")
    };
    Ok(Row {
        identity: Identity::new(run, item.project.as_ref()),
        kind,
        source: Source { code, label },
        deadline: None,
        decision: owner.decision,
        risk: owner.risk,
        waiting_since: owner.waiting_since,
        response: owner.response,
    })
}

#[derive(Serialize)]
struct Groups {
    blocking: List<super::Value>,
    suggestions: List<Row>,
}

#[derive(Serialize)]
struct Other {
    sentence: String,
}

#[derive(Serialize)]
pub(super) struct Inbox {
    new_work: Option<status::Pause>,
    other_work: Option<Other>,
    groups: Groups,
}

pub(super) fn list(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Inbox> {
    let floor = crate::console::now::collect(config, store)?;
    let new_work = status::pause(config, floor.queue_stopped, &floor.decisions);
    let moving = floor.moving.len();
    let queued = floor.queued.len();
    let other_work = (moving + queued > 0).then(|| Other {
        sentence: format!("Moving runs: {moving}. Queued runs: {queued}."),
    });
    let mut rows = super::production::waiting(config, path, store, clock)?;
    let services = !rows.is_empty();
    if let Some(db) = store {
        let history = floor
            .decisions
            .iter()
            .any(|d| d.reason == "limit")
            .then(|| metaphor_factory::estimate::rest::Remaining::load(db));
        for item in &floor.decisions {
            rows.push((
                false,
                serde_json::to_value(row(config, path, db, clock, item, history.as_ref())?)?,
            ));
        }
    }
    if services {
        rows.sort_by(|(a, left), (b, right)| {
            b.cmp(a).then_with(|| {
                left["waiting_since"]
                    .as_str()
                    .cmp(&right["waiting_since"].as_str())
            })
        });
    }
    let blocking = List::bounded(rows.into_iter().map(|(_, item)| item).collect());
    Ok(Inbox {
        new_work,
        other_work,
        groups: Groups {
            blocking,
            suggestions: List::empty(),
        },
    })
}
