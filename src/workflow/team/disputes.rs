use super::{BTreeMap, BTreeSet, Message, Round, Value, WorkflowError, json, line, prompts};
use crate::outcomes::{Ledger, identity};
use crate::review::{
    Findings, Judgment, Proof, RecordedFinding, ResolutionStatus, ReviewOutput, Severity, Verdict,
};
use crate::workflow::{MAX_INPUT_BYTES, review_passes::Plan};

struct Opinion {
    attempt: i64,
    blocks: bool,
    citation: Value,
}

#[derive(Default)]
pub(in crate::workflow) struct Discussion {
    tester: Option<Value>,
    extra: String,
    omitted: Vec<String>,
    opinions: BTreeMap<(String, bool), BTreeMap<String, Opinion>>,
    disputes: BTreeSet<String>,
    records: Vec<Message>,
    objections: BTreeMap<String, Value>,
    owners: BTreeMap<String, String>,
    confirmations: BTreeMap<String, bool>,
}

fn named(name: &str) -> String {
    format!("reviewer:{name}")
}

fn reporter(row: &RecordedFinding) -> String {
    row.reviewers
        .first()
        .map_or_else(|| "reviewer".to_owned(), |name| named(name))
}

fn business_question(row: &RecordedFinding, choice: Option<&str>) -> String {
    // Leave room for both quotations and the question in a single message.
    let text = &row.details.failure_scenario;
    let consequence = &text[..text.floor_char_boundary(900)];
    if let Some(explanation) = choice {
        let explanation = &explanation[..explanation.floor_char_boundary(900)];
        return format!(
            "One reviewer warns, “{consequence}” This is a choice only you can make. The agent explains, “{explanation}” Which option should the team use?"
        );
    }
    format!(
        "One reviewer warns, “{consequence}” The reviewers disagree about whether this can happen. Should the team make a change first, or can you accept that risk?"
    )
}

impl Discussion {
    pub(in crate::workflow) fn new(
        round: &Round<'_>,
        plan: &Plan<'_>,
    ) -> Result<Self, WorkflowError> {
        let Some(state) = plan.team else {
            return Ok(Self::default());
        };
        let doc = &round.input.policy.document;
        let tester = state.tester(doc, plan);
        let extra = doc
            .prompts
            .render(prompts::TEAM_REVIEW, &[("data", &line(&tester))])?;
        Ok(Self {
            tester: Some(tester),
            extra,
            ..Self::default()
        })
    }

    pub(in crate::workflow) fn prompt_bytes(&self) -> usize {
        self.extra.len()
    }

    pub(in crate::workflow) fn append(
        &mut self,
        round: &Round<'_>,
        prompt: &mut String,
        reserved: usize,
        label: Option<&str>,
    ) {
        if self.tester.is_none() {
            return;
        }
        let end = prompt.len();
        if end + reserved + self.extra.len() <= MAX_INPUT_BYTES {
            prompt.push_str(&self.extra);
            if round.input.scanner().check("review prompt", prompt).is_ok() {
                return;
            }
            prompt.truncate(end);
        }
        self.omitted.push(label.unwrap_or("review").to_owned());
    }

    pub(in crate::workflow) fn observe(
        &mut self,
        name: &str,
        attempt: i64,
        report: &ReviewOutput,
        threshold: Severity,
    ) {
        if self.tester.is_none() {
            return;
        }
        let mut seen = BTreeMap::new();
        for item in &report.findings {
            let mut row = RecordedFinding::from_report(item.clone(), |_| false);
            row.distinguish(&mut seen);
            self.compare(
                name,
                attempt,
                &row.id,
                false,
                row.blocks(threshold),
                json!({"file":item.file,"line":item.line,"severity":item.severity}),
            );
        }
        for row in report.resolutions.iter().flatten() {
            self.compare(
                name,
                attempt,
                &row.id,
                true,
                row.status == ResolutionStatus::StillOpen,
                json!({"resolution":row.status}),
            );
        }
    }

    fn compare(
        &mut self,
        name: &str,
        attempt: i64,
        id: &str,
        resolution: bool,
        blocks: bool,
        evidence: Value,
    ) {
        let opinions = self
            .opinions
            .entry((id.to_owned(), resolution))
            .or_default();
        if let Some((other, previous)) = opinions
            .iter()
            .find(|(who, position)| who.as_str() != name && position.blocks != blocks)
            && self.disputes.insert(id.to_owned())
        {
            let reason = if resolution {
                "One reviewer reports a fix. Another still sees the problem."
            } else {
                "Only one reviewer considers this serious enough to block the change."
            };
            self.records.push(Message {
                attempt: Some(attempt),
                kind: "objection",
                sender: named(name),
                receiver: named(other),
                topic: format!("finding:{id}"),
                reason: reason.into(),
                evidence: json!({"finding":id,"citation":evidence,"previous_attempt":previous.attempt,
                    "previous_citation":previous.citation}),
                settled: None,
            });
        }
        opinions.insert(
            name.to_owned(),
            Opinion {
                attempt,
                blocks,
                citation: evidence,
            },
        );
    }

    pub(in crate::workflow) fn carried(&self, id: &str) -> bool {
        self.disputes.contains(id) && self.opinions.contains_key(&(id.to_owned(), true))
    }

    fn reviewed(&mut self, plan: &Plan<'_>, attempt: i64, review: &Findings, more: bool) {
        let Some(mut tester) = self.tester.take() else {
            return;
        };
        if !self.omitted.is_empty() {
            tester["omitted_from"] = json!(self.omitted);
        }
        let reason = if self.omitted.is_empty() {
            "Checked gate receipts on the tested revision."
        } else {
            "Optional handover omitted from listed prompts to preserve grouping, size or safety."
        };
        self.records.insert(
            0,
            Message {
                attempt: None,
                kind: "handover",
                sender: "tester".into(),
                receiver: "reviewer".into(),
                topic: "handover".into(),
                reason: reason.into(),
                evidence: tester,
                settled: None,
            },
        );
        if let Some(state) = plan.team {
            for (id, claim) in &state.coverage {
                if claim.is_null()
                    && let Some(row) = review.criteria.get(id)
                {
                    let (kind, receiver, reason, end) = match (&row.evidence, more) {
                        (Proof::NotProven {}, true) => (
                            "objection",
                            "implementer",
                            "The reviewer could not confirm this requirement.".into(),
                            "topic_owner",
                        ),
                        (Proof::NotProven {}, false) => {
                            let text = &row.text[..row.text.floor_char_boundary(1800)];
                            (
                                "question",
                                "owner",
                                format!(
                                    "The reviewer could not confirm “{text}”. Should the team show how it works or should the requirement change?"
                                ),
                                "owner",
                            )
                        }
                        _ => (
                            "agreement",
                            "tester",
                            "The reviewer supplied the missing proof.".into(),
                            "topic_owner",
                        ),
                    };
                    self.records.push(Message {
                        attempt: Some(attempt),
                        kind,
                        sender: "reviewer".into(),
                        receiver: receiver.into(),
                        topic: format!("criterion:{id}"),
                        reason,
                        evidence: json!({"criterion":id,"proof":row.evidence}),
                        settled: Some(end),
                    });
                }
            }
        }
    }

    fn promises(&mut self, plan: &Plan<'_>, attempt: i64, ledger: &Ledger) {
        let Some(state) = plan.team else {
            return;
        };
        for id in state.repairs.values().filter_map(Value::as_str) {
            let kept = ledger.fixed.iter().any(|f| f.id == id);
            self.records.push(Message {
                attempt: Some(attempt),
                kind: if kept { "agreement" } else { "objection" },
                sender: "reviewer".into(),
                receiver: "implementer".into(),
                topic: format!("finding:{id}"),
                reason: if kept {
                    "The review confirmed the promised fix."
                } else {
                    "The promised fix is still open."
                }
                .into(),
                evidence: json!({"finding":id,"fixed":kept}),
                settled: (!self.disputes.contains(id)).then_some("topic_owner"),
            });
        }
    }

    pub(in crate::workflow) fn critic(
        &mut self,
        round: &Round<'_>,
        review: &Findings,
        attempt: i64,
        verdicts: &BTreeMap<String, Verdict>,
    ) {
        let Some(settings) = &round.input.policy.document.team else {
            return;
        };
        for row in review.structured() {
            let Some(v) = verdicts.get(&row.id) else {
                continue;
            };
            if v.judgment == Judgment::Defect {
                continue;
            }
            let id = &row.id;
            self.disputes.insert(id.clone());
            let owner = settings
                .topics
                .get(&row.details.category)
                .map_or_else(|| reporter(row), |name| named(name));
            self.owners.insert(id.clone(), owner);
            let citations: Vec<_> = v.evidence.iter().take(4).collect();
            let evidence = json!({"finding":id,"citations":citations,"verdict":v.judgment});
            self.records.push(Message {
                attempt: Some(attempt),
                kind: "objection",
                sender: "critic".into(),
                receiver: reporter(row),
                topic: format!("finding:{id}"),
                reason: v.reason.clone(),
                evidence: evidence.clone(),
                settled: None,
            });
            if v.judgment == Judgment::NotADefect && !v.reason.trim().is_empty() {
                self.objections.insert(
                    id.clone(),
                    json!({"objection":v.reason,"evidence":evidence}),
                );
            }
        }
    }

    pub(in crate::workflow) fn referrals(
        &self,
        review: &Findings,
        ledger: &Ledger,
    ) -> BTreeMap<String, Value> {
        let mut cases = BTreeMap::new();
        for row in review.structured() {
            if let Some(objection) = self.objections.get(&row.id)
                && !ledger.sensitive.contains(identity(&row.id))
                && !review.owner_choices.contains_key(&row.id)
            {
                cases.insert(
                    row.id.clone(),
                    json!({"finding":row,"focus":self.owners[&row.id],
                    "critic":objection,"failed_check":ledger.reasons.get(&row.id)}),
                );
            }
        }
        cases
    }

    pub(in crate::workflow) fn referred(&mut self, cases: &BTreeMap<String, Value>, attempt: i64) {
        for (id, case) in cases {
            self.records.push(Message {
                attempt: None,
                kind: "question",
                sender: "critic".into(),
                receiver: self.owners[id].clone(),
                topic: format!("finding:{id}"),
                reason: "The evidence did not check out. Does the problem remain?".into(),
                evidence: json!({"finding":id,"check":case["failed_check"],"requested_attempt":attempt}),
                settled: None,
            });
        }
    }

    pub(in crate::workflow) fn answered(
        &mut self,
        ids: &BTreeSet<String>,
        attempt: i64,
        verdicts: &BTreeMap<String, Verdict>,
    ) {
        for id in ids {
            let verdict = verdicts.get(id);
            let confirmed = verdict
                .is_some_and(|v| v.judgment == Judgment::Defect && !v.reason.trim().is_empty());
            self.confirmations.insert(id.clone(), confirmed);
            let mut evidence = json!({"finding":id,"verdict":verdict});
            if let Some(citations) = evidence
                .pointer_mut("/verdict/evidence")
                .and_then(Value::as_array_mut)
            {
                citations.truncate(4);
            }
            let reason = verdict.map_or("No usable explanation.", |v| v.reason.as_str());
            self.records.push(Message {
                attempt: Some(attempt),
                kind: "answer",
                sender: self.owners[id].clone(),
                receiver: "critic".into(),
                topic: format!("finding:{id}"),
                reason: reason.into(),
                evidence,
                settled: None,
            });
        }
    }

    pub(in crate::workflow) fn finish(
        mut self,
        round: &Round<'_>,
        plan: &Plan<'_>,
        attempt: i64,
        review: &Findings,
        ledger: &mut Ledger,
        more: bool,
    ) -> Result<(), WorkflowError> {
        if plan.team.is_none() {
            return Ok(());
        }
        self.reviewed(plan, attempt, review, more);
        let observations = std::mem::take(&mut self.records);
        self.promises(plan, attempt, ledger);
        self.records.extend(observations);
        for id in &self.disputes {
            let dismissal = review.dismissed.iter().find(|d| d.finding.id == *id);
            let confirmation = self.confirmations.get(id).copied();
            if let Some(item) = dismissal {
                let end = if confirmation.is_some() {
                    "topic_owner"
                } else {
                    "evidence"
                };
                self.records.push(Message {
                    attempt: None,
                    kind: "agreement",
                    sender: "reviewer".into(),
                    receiver: "critic".into(),
                    topic: format!("finding:{id}"),
                    reason: "Factory verified the cited lines on the tested revision.".into(),
                    evidence: json!({"finding":id,"citations":item.evidence}),
                    settled: Some(end),
                });
                continue;
            }
            let choice = review.owner_choices.get(id).map(String::as_str);
            let sensitive = ledger.sensitive.contains(identity(id));
            let (end, reason) = if (choice.is_some()
                || (confirmation == Some(false) && !more && !sensitive))
                && let Some(row) = review.structured().find(|row| row.id == *id)
            {
                ("owner", business_question(row, choice))
            } else if confirmation == Some(true) && !sensitive {
                (
                    "topic_owner",
                    "The responsible reviewer confirmed the problem.".into(),
                )
            } else {
                ("strictest", "The stricter assessment stands.".into())
            };
            self.records.push(Message {
                attempt: None,
                kind: if end == "owner" {
                    "question"
                } else {
                    "agreement"
                },
                sender: "reviewer".into(),
                receiver: if end == "owner" {
                    "owner"
                } else {
                    "implementer"
                }
                .into(),
                topic: format!("finding:{id}"),
                reason,
                evidence: json!({"finding":id,"check":ledger.reasons.get(id)}),
                settled: Some(end),
            });
        }
        let revision = &plan.handoff.details().tested;
        let artifact = round
            .review_directory()
            .strip_prefix(round.artifacts)
            .map_err(|_| WorkflowError::Policy)?
            .join("handoff.json");
        for mut record in self.records {
            record.evidence["revision"] = json!(revision);
            record.evidence["artifact"] = json!(artifact);
            ledger.messages.push(record.checked(round.input.scanner())?);
        }
        Ok(())
    }
}
