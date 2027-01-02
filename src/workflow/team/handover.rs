use super::{
    BTreeMap, BTreeSet, Message, Round, State, StoreError, Value, WorkflowError, json, line,
    prompts, resume, visible,
};
use crate::{context::Context, store::RecordedAttempt, team::safe};
use std::path::Path;

fn staged_file(root: &Path, path: &str) -> bool {
    if path.contains(['\\', ':']) || path.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return false;
    }
    let mut current = root.to_owned();
    for part in path.split('/') {
        current.push(part);
        if current.is_symlink() {
            return false;
        }
    }
    current.is_file()
        && crate::git::text(root, &["ls-files", "--stage", "-z", "--", path])
            .is_ok_and(|out| out.starts_with("100") && out.ends_with(&format!(" 0\t{path}\0")))
}

#[derive(Default)]
struct Check {
    coverage: BTreeMap<String, Value>,
    fixes: BTreeMap<String, Value>,
    missing: Vec<String>,
}

impl Check {
    fn criteria(
        &mut self,
        data: &Value,
        expected: &BTreeSet<String>,
        gates: &BTreeSet<&str>,
        root: &Path,
    ) {
        let mut seen = BTreeSet::new();
        for key in ["covered", "not_tested"] {
            let Some(rows) = data[key].as_array() else {
                self.missing.push(format!("Missing {key} array"));
                continue;
            };
            for row in rows {
                let Some(id) = row["criterion"].as_str().filter(|s| expected.contains(*s)) else {
                    self.missing.push("Unknown criterion".into());
                    continue;
                };
                if !seen.insert(id) {
                    self.coverage.remove(id);
                    self.missing.push(format!("Duplicate criterion {id}"));
                    continue;
                }
                let valid = if key == "not_tested" {
                    row["reason"].is_string()
                } else if let Some(name) = row["gate"].as_str() {
                    gates.contains(name)
                } else {
                    row["test"]
                        .as_str()
                        .is_some_and(|path| staged_file(root, path))
                };
                if valid && row.as_object().is_some_and(|o| o.len() == 2) {
                    self.coverage.insert(id.to_owned(), row.clone());
                } else {
                    let issue = if row.get("gate").is_some() {
                        "Unknown gate or invalid coverage"
                    } else if key == "covered" {
                        "Expected a regular test file in the commit"
                    } else {
                        "Missing reason"
                    };
                    self.missing.push(format!("{issue} for {id}"));
                }
            }
        }
        for id in expected {
            if !self.coverage.contains_key(id) {
                self.missing.push(format!("Missing criterion {id}"));
                self.coverage.insert(id.clone(), Value::Null);
            }
        }
    }

    fn repairs(&mut self, data: &Value, expected: &BTreeSet<String>) {
        let mut seen = BTreeSet::new();
        for key in ["fixed", "not_fixed"] {
            let Some(rows) = data[key].as_array() else {
                self.missing.push(format!("Missing {key} array"));
                continue;
            };
            for row in rows {
                let finding = if key == "fixed" {
                    row.as_str()
                } else {
                    row["finding"].as_str()
                };
                let Some(id) = finding.filter(|s| expected.contains(*s)) else {
                    self.missing.push("Unknown finding".into());
                    continue;
                };
                if !seen.insert(id) {
                    self.fixes.remove(id);
                    self.missing.push(format!("Duplicate finding {id}"));
                    continue;
                }
                if key == "fixed"
                    || (row["reason"].is_string() && row.as_object().is_some_and(|o| o.len() == 2))
                {
                    self.fixes.insert(id.to_owned(), row.clone());
                }
            }
        }
        for id in expected {
            if !self.fixes.contains_key(id) {
                self.missing.push(format!("Missing finding {id}"));
                self.fixes.insert(id.clone(), Value::Null);
            }
        }
    }

    fn reason(&self) -> String {
        let mut text = String::new();
        for part in &self.missing {
            if text.len() + part.len() > 1980 {
                text.push_str(" …");
                break;
            }
            if !text.is_empty() {
                text.push_str(". ");
            }
            text.push_str(part);
        }
        text
    }
}

impl Round<'_> {
    fn inspect_handover(&self, output: &str, repair: bool) -> Result<Check, WorkflowError> {
        let scanner = self.input.scanner();
        scanner.check("implementation report", output)?;
        let raw: Value = serde_json::from_str(output).unwrap_or_default();
        let mut check = Check::default();
        let data = if raw["handover"].is_object()
            && raw["handover"].to_string().len() <= 32 * 1024
            && safe(&raw["handover"], scanner)?
        {
            &raw["handover"]
        } else {
            check
                .missing
                .push("Expected a handover object with short, single-line text".into());
            &Value::Null
        };
        let saved: String = self
            .store
            .connection
            .query_row(
                "SELECT criteria FROM run_acceptance WHERE run_id=?1",
                [self.input.run.get()],
                |r| r.get(0),
            )
            .map_err(StoreError::from)?;
        let mut criteria: crate::acceptance::Criteria = serde_json::from_str(&saved)?;
        self.store
            .select_slice_criteria(self.input.run, &mut criteria)?;
        let policy = &self.input.policy.document;
        check.criteria(
            data,
            &criteria.into_keys().collect(),
            &visible(policy),
            self.checkout.path(),
        );
        if repair {
            let previous = self
                .history
                .previous
                .as_ref()
                .ok_or(WorkflowError::ReviewMismatch)?;
            let expected = previous
                .structured()
                .filter(|row| {
                    row.blocks(policy.review.blocking_severity)
                        && !previous.owner_choices.contains_key(&row.id)
                })
                .map(|row| row.id.clone())
                .collect();
            check.repairs(data, &expected);
        }
        Ok(check)
    }

    pub(in crate::workflow) fn check_handover(
        &self,
        base: &Context,
        step: &mut resume::Progress,
        report: &RecordedAttempt,
    ) -> Result<Option<Context>, WorkflowError> {
        let doc = &self.input.policy.document;
        let Some(settings) = &doc.team else {
            return Ok(None);
        };
        let repair = matches!(step.repair, Some((resume::Repair::Review, _)));
        let check = self.inspect_handover(report.output(), repair)?;
        let state = step.team.as_mut().ok_or(WorkflowError::Policy)?;
        let reason = check.reason();
        let retry = !reason.is_empty() && state.used < u32::from(settings.handover_returns);
        let evidence = json!({"coverage":check.coverage,"repairs":check.fixes});
        state.pending.push(Message {
            attempt: Some(report.id),
            kind: "handover",
            sender: "implementer".into(),
            receiver: "tester".into(),
            topic: "handover".into(),
            reason: "Implementation report submitted.".into(),
            evidence: evidence.clone(),
            settled: None,
        });
        state.pending.push(Message {
            attempt: None,
            kind: if reason.is_empty() {
                "agreement"
            } else {
                "objection"
            },
            sender: "tester".into(),
            receiver: "implementer".into(),
            topic: "handover".into(),
            reason: if reason.is_empty() {
                "All requested entries are present.".into()
            } else {
                reason.clone()
            },
            evidence: json!({"report_attempt":report.id}),
            settled: (!retry).then_some("evidence"),
        });
        if retry {
            let detail = line(&json!({"previous_handover":evidence,"missing":reason}));
            let next = doc
                .prompts
                .extend(base, prompts::TEAM_RETURN, &[("data", &detail)])?;
            state.used += 1;
            step.scope_repair = true;
            step.save(self)?;
            step.team.as_mut().ok_or(WorkflowError::Policy)?.clear();
            return Ok(Some(next));
        }
        state.coverage = check.coverage;
        if repair {
            state.repairs = check.fixes;
            for id in state.repairs.values().filter_map(Value::as_str) {
                state.pending.push(Message {
                    attempt: Some(report.id),
                    kind: "promise",
                    sender: "implementer".into(),
                    receiver: "reviewer".into(),
                    topic: format!("finding:{id}"),
                    reason: "Reported fixed. Check in the next review.".into(),
                    evidence: json!({"finding":id}),
                    settled: None,
                });
            }
        }
        Ok(None)
    }
}

impl State {
    pub(super) fn tester(
        &self,
        doc: &super::PolicyDocument,
        plan: &crate::workflow::review_passes::Plan<'_>,
    ) -> Value {
        let tested = &plan.handoff.details().tested;
        let gates = visible(doc);
        let passed: BTreeSet<_> = plan
            .gates
            .iter()
            .filter(|r| {
                r.revision == *tested
                    && r.skipped.is_none()
                    && r.outcome == crate::handoff::GateOutcome::Passed
                    && gates.contains(r.name.as_str())
            })
            .map(|r| r.name.as_str())
            .collect();
        let skipped: Vec<_> = gates.difference(&passed).collect();
        let mut criteria = BTreeMap::new();
        for (id, row) in &self.coverage {
            let entry = if let Some(gate) = row["gate"].as_str() {
                if passed.contains(gate) {
                    json!({"covered":gate})
                } else {
                    json!({"not tested":"No passing receipt on the tested revision.","gate":gate})
                }
            } else if let Some(path) = row["test"].as_str() {
                json!({"named":path})
            } else if let Some(reason) = row["reason"].as_str() {
                json!({"not tested":reason})
            } else {
                json!("not stated")
            };
            criteria.insert(id, entry);
        }
        let repairs: BTreeMap<_, _> = self
            .repairs
            .iter()
            .map(|(id, claim)| {
                let status = if claim.is_null() {
                    json!("not stated")
                } else if claim.is_string() {
                    json!("reported fixed")
                } else {
                    json!({"not fixed":claim["reason"]})
                };
                (id, status)
            })
            .collect();
        json!({"revision":tested,"passed":passed,"did_not_run":skipped,"criteria":criteria,"repairs":repairs})
    }
}

#[cfg(test)]
mod tests {
    use super::staged_file;
    #[test]
    fn only_regular_index_entries_qualify() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        crate::workflow::scripted::initialize(&source)?;
        std::os::unix::fs::symlink("answer", source.join("alias"))?;
        std::fs::write(source.join("untracked"), "contents")?;
        crate::git::output(&source, &["add", "alias"])?;
        assert!(staged_file(&source, "answer"));
        assert!(!staged_file(&source, "alias"));
        assert!(!staged_file(&source, "untracked"));
        Ok(())
    }
}
