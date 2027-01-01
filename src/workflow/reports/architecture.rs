use super::{
    Adapter, BTreeSet, Deserialize, Files, InvalidReport, Role, RunStatus, Serialize, Session,
    Value, WorkflowError, json, location_error,
};
use std::fmt::Write as _;

const FORMAT: &str = r#"Compare 2 to 8 distinct choices. Return {"options":[{"id":"short-name","description":"...","cost":"...","risk":"...","tasks":["short backlog task"]}],"assumption":"the deciding assumption","recommendation":"one option id","evidence":[{"file":"...","line":1}]}. Include 1 to 16 tasks per option and cite the supplied files."#;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    options: Vec<Choice>,
    assumption: String,
    recommendation: String,
    evidence: Vec<Link>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    id: String,
    description: String,
    cost: String,
    risk: String,
    tasks: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Link {
    file: String,
    line: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Critique {
    challenge: String,
    reason: String,
}

impl Proposal {
    fn validate(
        &mut self,
        files: &Files,
        stage: &str,
        refused: &mut Vec<Value>,
    ) -> Result<(), WorkflowError> {
        let mut seen = BTreeSet::new();
        let mut descriptions = BTreeSet::new();
        if !(2..=8).contains(&self.options.len())
            || self.options.iter().any(|option| {
                !crate::model_policy::valid_id(&option.id)
                    || !seen.insert(option.id.to_ascii_lowercase())
                    || !descriptions.insert(option.description.trim().to_lowercase())
                    || !(1..=16).contains(&option.tasks.len())
                    || option.tasks.iter().any(|task| task.len() > 200)
                    || option.tasks.iter().collect::<BTreeSet<_>>().len() != option.tasks.len()
            })
            || !self
                .options
                .iter()
                .any(|option| option.id == self.recommendation)
            || !(1..=64).contains(&self.evidence.len())
        {
            return Err(InvalidReport);
        }
        self.evidence.retain(|link| {
            if let Some(reason) = location_error(files, &link.file, link.line) {
                refused
                    .push(json!({"stage":stage,"file":link.file,"line":link.line,"reason":reason}));
                return false;
            }
            true
        });
        if self.evidence.is_empty() {
            return Err(InvalidReport);
        }
        Ok(())
    }

    fn draft(&self, template: &str, task: &str, critique: &Critique, revision: &str) -> String {
        let mut text = format!("{task}\n\nRevision `{revision}`\n");
        for option in &self.options {
            let _ = writeln!(
                text,
                "\n## {}\n\n{}\n\nCost — {}\n\nRisk — {}",
                option.id, option.description, option.cost, option.risk
            );
        }
        let _ = writeln!(
            text,
            "\nDeciding assumption — {}\n\nChallenge — {} {}\n\nRecommendation — {}\n",
            self.assumption, critique.challenge, critique.reason, self.recommendation
        );
        for link in &self.evidence {
            let _ = writeln!(
                text,
                "- [{}#L{}](<{}#L{}>)",
                link.file, link.line, link.file, link.line
            );
        }
        template.replacen("{{report}}", &text, 1)
    }
}

pub(super) fn review(
    session: &Session<'_>,
    files: &Files,
    task: &str,
    template: &str,
    author: &mut impl Adapter,
    critic: &mut impl Adapter,
) -> Result<(Value, Option<String>), WorkflowError> {
    if template.matches("{{report}}").count() != 1 {
        return Err(InvalidReport);
    }
    session
        .store
        .set_status(session.run, RunStatus::Reviewing)?;
    let mut context = json!({"task":task,"files":files});
    let mut refused = Vec::new();
    let (mut proposal, _): (Proposal, _) =
        session.ask(author, Role::Implement, "lead-architect", FORMAT, &context)?;
    proposal.validate(files, "proposal", &mut refused)?;
    context["proposal"] = json!(proposal);
    let (critique, _) = session.ask::<Critique>(critic, Role::Review, "architecture-critic",
        r#"Challenge the assumption that decides the proposal. Return {"challenge":"...","reason":"..."}."#,&context)?;
    context["critique"] = json!(critique);
    let (mut final_report, _): (Proposal, _) = session.ask(
        author,
        Role::Implement,
        "lead-architect",
        &format!("Reconsider the proposal in light of the critique. {FORMAT}"),
        &context,
    )?;
    final_report.validate(files, "report", &mut refused)?;
    let draft = final_report.draft(template, task, &critique, session.revision.as_str());
    let mut report = json!(final_report);
    report["refused"] = json!(refused);
    report["kind"] = json!("architecture");
    report["question"] = json!(task);
    report["proposal"] = json!(proposal);
    report["critique"] = json!(critique);
    Ok((report, Some(draft)))
}
