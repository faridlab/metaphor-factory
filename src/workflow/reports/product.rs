//! The product analyst supplies scope and gate names. Only the operator's
//! policy supplies commands. The independent reader can link only search hits.
use super::{
    Adapter, BTreeMap, BTreeSet, Deserialize, DitError, Files, InvalidReport, Path, PathBuf,
    Policy, Scanner, Serialize, Session, Value, WorkflowError, check_strings, digest, json, paths,
    safe_path,
};
use crate::dit::Search;
use crate::{prompts, provider::Role};
use plan::Plan;

mod actions;
mod plan;
mod search;
pub(super) use actions::{tasks, verify_links};

pub(super) const MAX_CANDIDATES: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Product {
    pub(super) documents: Vec<String>,
    allowed_paths: Vec<PathBuf>,
    #[serde(default = "default_rounds")]
    max_question_rounds: u8,
}

fn default_rounds() -> u8 {
    2
}

impl Product {
    pub(super) fn valid(&self) -> bool {
        paths(&self.documents)
            && !self.allowed_paths.is_empty()
            && self.allowed_paths.iter().all(|p| {
                p.to_str().is_some_and(safe_path)
                    && crate::worktree::approve_path(p, &self.allowed_paths).is_ok()
            })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Response {
    Questions(Vec<Question>),
    Plan(Plan),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Question {
    #[serde(rename = "question")]
    text: String,
    reason: String,
    options: Vec<String>,
    recommendation: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Review {
    verdicts: Vec<Verdict>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Classification {
    Same,
    Related,
    New,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Verdict {
    id: String,
    #[serde(rename = "match")]
    classification: Classification,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    reason: String,
}

pub(super) fn start(
    session: &Session<'_>,
    files: &Files,
    requirement: &str,
    author: &mut impl Adapter,
    critic: &mut impl Adapter,
    search: &dyn Search,
) -> Result<(Value, Option<String>), WorkflowError> {
    if requirement.trim().is_empty() || requirement.contains('\0') {
        return Err(InvalidReport);
    }
    let mut report = json!({"kind":"product","run":session.run.get(),"requirement":requirement,"owner_decisions":[]});
    round(session, files, &mut report, author, critic, search)?;
    Ok((report, None))
}

fn request(
    policy: &Policy,
    product: &Product,
    files: &Files,
    requirement: &Value,
    decisions: &Value,
    remaining: usize,
) -> Value {
    let gates: Vec<_> = policy
        .document
        .gates
        .iter()
        .map(crate::gates::Gate::name)
        .collect();
    json!({"requirement":requirement,"files":files,"allowed_paths":product.allowed_paths,
        "gates":gates,"owner_decisions":decisions,"question_rounds_left":remaining})
}

/// The first data of a role. Before a run there are no tasks to compare.
pub(super) fn preview(
    policy: &Policy,
    product: &Product,
    files: &Files,
    role: Role,
    requirement: &str,
) -> Value {
    match role {
        Role::Implement => request(
            policy,
            product,
            files,
            &json!(requirement),
            &json!([]),
            product.max_question_rounds.into(),
        ),
        Role::Review => json!({"tasks":[],"candidates":{},"omitted_matches":{}}),
    }
}

fn round(
    session: &Session<'_>,
    files: &Files,
    report: &mut Value,
    author: &mut impl Adapter,
    critic: &mut impl Adapter,
    search: &dyn Search,
) -> Result<(), WorkflowError> {
    let doc = &session.policy.document;
    let product = doc.product.as_ref().ok_or(InvalidReport)?;
    let used = report["owner_decisions"]
        .as_array()
        .ok_or(InvalidReport)?
        .len();
    let remaining = usize::from(product.max_question_rounds)
        .checked_sub(used)
        .ok_or(InvalidReport)?;
    let data = request(
        session.policy,
        product,
        files,
        &report["requirement"],
        &report["owner_decisions"],
        remaining,
    );
    let (response, _) =
        session.ask::<Response>(author, super::PRODUCT_PAIR[0], prompts::PRODUCT, &data)?;
    match response {
        Response::Questions(questions) => {
            if remaining == 0
                || !(1..=5).contains(&questions.len())
                || questions.iter().any(|q| {
                    !(2..=5).contains(&q.options.len())
                        || !(1..=q.options.len()).contains(&q.recommendation)
                        || q.options
                            .iter()
                            .map(|s| s.trim())
                            .collect::<BTreeSet<_>>()
                            .len()
                            != q.options.len()
                })
            {
                return Err(InvalidReport);
            }
            report["questions"] = json!(questions);
        }
        Response::Plan(mut plan) => {
            plan.validate(session)?;
            let policies = plan.policies(session.policy)?;
            let scanner = Scanner::new(session.store.state_dir()?, &[]);
            scanner.check("product policies", &serde_json::to_string(&policies)?)?;
            let (candidates, omitted) = search::candidates(&plan, search)?;
            check_strings(&candidates, scanner)?;
            let comparison =
                json!({"tasks":plan.tasks,"candidates":candidates,"omitted_matches":omitted});
            let (review, _) = session.ask::<Review>(
                critic,
                super::PRODUCT_PAIR[1],
                prompts::COMPARE,
                &comparison,
            )?;
            review.classify(&plan, &candidates, report)?;
            report["policies"] = json!(policies);
            report["document"] = json!(plan.document()?);
            report["plan"] = json!(plan);
            report["candidates"] = candidates;
            report["verdicts"] = review.for_owner(&omitted);
            report["omitted_matches"] = omitted;
        }
    }
    Ok(())
}

impl Review {
    fn for_owner(&self, omitted: &Value) -> Value {
        let mut rows = json!(self.verdicts);
        for (index, verdict) in self.verdicts.iter().enumerate() {
            if verdict.classification == Classification::New && omitted[&verdict.id] != 0 {
                rows[index]["provisional"] = json!(true);
                rows[index]["caution"] = json!(
                    "Only the selected matches were reviewed. An omitted issue may already cover this task."
                );
            }
        }
        rows
    }

    fn classify(
        &self,
        plan: &Plan,
        candidates: &Value,
        report: &mut Value,
    ) -> Result<(), WorkflowError> {
        if self.verdicts.len() != plan.tasks.len() {
            return Err(InvalidReport);
        }
        let mut drafts = BTreeMap::new();
        let mut links = json!({});
        for task in &plan.tasks {
            let verdict = self
                .verdicts
                .iter()
                .find(|v| v.id == task.id)
                .ok_or(InvalidReport)?;
            match (&verdict.classification, &verdict.handle) {
                (Classification::New, None) => {}
                (class, Some(handle)) if *class != Classification::New => {
                    let hit = candidates[&task.id].get(handle).ok_or(InvalidReport)?;
                    if *class == Classification::Same {
                        links[&task.id] = hit.clone();
                        continue;
                    }
                }
                _ => return Err(InvalidReport),
            }
            if !task.evidenced() {
                drafts.insert(task.id.as_str(), "missing evidence");
            } else if task
                .dependencies
                .iter()
                .any(|id| drafts.contains_key(id.as_str()))
            {
                drafts.insert(task.id.as_str(), "depends on a draft");
            }
        }
        report["drafts"] = json!(drafts);
        report["links"] = links;
        Ok(())
    }
}

// Bind the entire owner-visible proposal, including comparisons and executable
// policies. Subsequent receipts cannot change what the owner approved.
pub(super) fn hash(report: &Value) -> Result<String, WorkflowError> {
    let mut data = report.clone();
    let fields = data.as_object_mut().ok_or(InvalidReport)?;
    for key in ["hash", "decision", "issues"] {
        fields.remove(key);
    }
    Ok(digest(&serde_json::to_vec(&data)?))
}

pub(super) fn seal(report: &mut Value) -> Result<(), WorkflowError> {
    report["hash"] = json!(hash(report)?);
    Ok(())
}
