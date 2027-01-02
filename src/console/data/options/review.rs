use super::{Choice, Context, Response, SIGNED, screen};
use metaphor_factory::{
    audit::PlanAudit, finding_decisions::OpenFinding, findings::FindingSummary, handoff::Revision,
};

pub(super) fn hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(in crate::console::data) fn finding_id(text: &str) -> bool {
    if text == "change-size" {
        return true;
    }
    if let Some(id) = text.strip_prefix("ac-") {
        return hash(id)
            || id
                .parse::<u32>()
                .is_ok_and(|n| n > 0 && n.to_string() == id);
    }
    let id = text
        .strip_prefix("interface-")
        .or_else(|| text.strip_prefix("reuse-"))
        .unwrap_or(text);
    id.split_once('-').map_or_else(
        || hash(id),
        |(base, index)| {
            hash(base)
                && index
                    .parse::<u32>()
                    .is_ok_and(|n| n >= 2 && n.to_string() == index)
        },
    )
}

impl Context<'_> {
    pub(super) fn plan(&self) -> Response {
        let mut result = Response::new(
            "Should work follow this technical plan?",
            "Implementation waits for a plan decision.",
        );
        if let Some(topics) = self
            .audit
            .technical_plan
            .as_ref()
            .and_then(PlanAudit::topic_names)
        {
            result.question = format!("This plan touches {topics}. Should work follow it?");
        }
        let id = self.audit.run.id.get();
        result
            .options
            .push(self.read("Read the plan first", &format!("console show {id}")));
        match self.action {
            Ok(Some(args)) => {
                result.options.push(self.action(
                    "Approve the plan",
                    "Confirms the plan digest and permits a fresh dispatch.",
                    args,
                ));
                result.options.push(self.action(
                    "Reject the plan",
                    "Rejecting the plan cancels the run. This cannot be undone.",
                    &format!("{args} --reject"),
                ));
            }
            Err(reason) => result.options.push(Choice::refused("Approve", reason)),
            Ok(None) => result.note("The plan cannot be verified."),
        }
        result
    }

    fn finding(&self, row: &OpenFinding) -> Vec<Choice> {
        let run = self.audit.run.id.get();
        let title = screen(&row.summary);
        let mut choices = Vec::new();
        for (verb, label, sentence) in [
            (
                "accept",
                "Accept the risk",
                "Records that you accept the risk without changing the work.",
            ),
            (
                "reject",
                "Reject as wrong",
                "Records that the finding does not apply without changing the work.",
            ),
        ] {
            if verb == "reject" && !row.can_reject() {
                continue;
            }
            let mut args = format!(
                "run finding {verb} {run} {} --revision {} {SIGNED}",
                row.id, row.revision
            );
            let mut text = sentence.to_owned();
            if row.requires_confirmation() {
                args.push_str(r#" --confirm-finding "$FINDING_SUMMARY""#);
                text.push_str(" Set FINDING_SUMMARY to the finding summary, word for word.");
            }
            choices.push(self.action(format!("{label}: {title}"), text, &args));
        }
        choices
    }

    pub(super) fn review(&self) -> Response {
        let run = self.audit.run.id;
        let dependency = self.item.reason == "dependency_review";
        let mut result = match self.item.reason {
            "dependency_review" => Response::new(
                "Should the dependency change be accepted?",
                "The dependency hold prevents further checks.",
            ),
            "changes_required" => Response::new(
                "Which findings require changes?",
                "The review prevents approval.",
            ),
            _ => Response::new(
                "Is the reviewed change approved?",
                "The tested revision awaits approval.",
            ),
        };
        let revision = self.item.item.tested_revision.as_deref();
        let open = revision.and_then(|rev| self.store.undecided_findings(run, rev).ok());
        let rows = open.as_deref().unwrap_or_default();
        result.options.push(self.read(
            "Read the findings first",
            &format!("console show {} --findings", run.get()),
        ));
        if self
            .audit
            .team
            .as_ref()
            .is_some_and(|team| team.open_disagreements > 0)
        {
            result.recommend_last("An open disagreement is recorded for this run.".into());
        } else if !rows.is_empty() {
            result.recommend_last(format!(
                "Open findings recorded for this revision: {}.",
                rows.len()
            ));
        } else if self.passed == Some(false) {
            result.recommend_last("A recorded check failed.".into());
        }
        for row in rows.iter().take(10) {
            result.rows.push(FindingSummary {
                id: row.id.clone(),
                severity: row.severity.clone(),
                title: row.summary.clone(),
                status: "open".into(),
            });
            if finding_id(&row.id) && row.checkout_exists() {
                let choices = self.finding(row);
                result.options.extend(choices.iter().cloned());
                result.findings.insert(row.id.clone(), choices);
            }
        }
        if rows.len() > 10 {
            result.note(format!(
                "{} more open findings are not listed here.",
                rows.len() - 10
            ));
        }
        if !dependency {
            self.approval(&mut result, open.is_some() && rows.is_empty());
        }
        if self.item.reason == "changes_required" {
            self.register(&mut result, true);
        }
        result
    }

    fn approval(&self, result: &mut Response, no_open: bool) {
        let run = self.audit.run.id;
        let refusal = match self.action {
            Ok(Some(args)) => {
                result.options.push(self.action(
                    "Approve",
                    "Records approval of this exact tested revision. Confirm it at the terminal.",
                    args,
                ));
                if self.passed == Some(true) && no_open {
                    result.recommend_last(
                        "The recorded checks passed and no finding is open.".into(),
                    );
                }
                return;
            }
            Err(reason) => reason.clone(),
            Ok(None) => self
                .item
                .item
                .tested_revision
                .clone()
                .and_then(|v| Revision::try_from(v).ok())
                .and_then(|revision| self.store.check_approval(run, revision).err())
                .map_or_else(
                    || "The review requires changes before approval.".into(),
                    |error| crate::console::pages::refusal(&error),
                ),
        };
        result.options.push(Choice::refused("Approve", refusal));
    }
}
