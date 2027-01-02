use super::{Clock, Config, Decision, Identity, Path, Serialize, Store, Words, command};

pub(in crate::console) fn meaning(decision: &Decision) -> Words {
    let code = if decision.technical_plan.is_some() {
        "technical_plan"
    } else {
        decision.reason
    };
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
    pub decision: Words,
    pub risk: &'static str,
    pub waiting_since: Option<String>,
    pub command: String,
}

impl OwnerDecision {
    pub fn new(item: &Decision, path: &Path, clock: &Clock) -> Self {
        let number = item.item.run.id.get();
        Self {
            decision: meaning(item),
            risk: item.risk,
            waiting_since: item.waiting_since.as_deref().and_then(|s| clock.time(s)),
            command: command(path, &format!("console show {number} --findings")),
        }
    }
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    identity: Identity,
    decision: &'static str,
    sentence: &'static str,
    risk: &'static str,
    waiting_since: Option<String>,
    command: String,
}

#[derive(Serialize)]
pub(super) struct Inbox {
    decisions: Vec<Row>,
}

pub(super) fn list(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Inbox> {
    let decisions = super::decisions(config, store)?
        .iter()
        .map(|item| {
            let waiting = OwnerDecision::new(item, path, clock);
            Row {
                identity: Identity::new(&item.item.run, item.project.as_ref()),
                decision: waiting.decision.code,
                sentence: waiting.decision.sentence,
                risk: waiting.risk,
                waiting_since: waiting.waiting_since,
                command: waiting.command,
            }
        })
        .collect();
    Ok(Inbox { decisions })
}
