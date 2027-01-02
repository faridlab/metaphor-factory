use anyhow::Result;
use serde_json::{Value, json};

use super::{
    ChangeSets, Member, Repository, State,
    integration::{self, Step},
};

impl ChangeSets<'_> {
    /// # Errors
    /// Requires an existing set. Missing remote evidence is shown as unknown.
    pub fn show(&self, name: &str, include_record: bool) -> Result<Value> {
        self.view(name, false, include_record)
    }

    pub(super) fn report(&self, name: &str, observe_all: bool) -> Result<Value> {
        self.view(name, observe_all, false)
    }
    fn view(&self, name: &str, observe_all: bool, include_record: bool) -> Result<Value> {
        let tx = self.store.connection.unchecked_transaction()?;
        let state = self.load(name)?;
        let started: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM change_set_steps WHERE name=?1)",
            [name],
            |r| r.get(0),
        )?;
        let mut checks = Vec::new();
        for (part, _) in state.pairs() {
            for check in &part.checks {
                checks.push(self.latest(name, part, check)?);
            }
        }
        let record = self.record(&state);
        let digest = record
            .as_ref()
            .ok()
            .map(super::approval::Record::hash)
            .transpose()?;
        let approval = self.verify(&state);
        // A target can be slow to answer. An open read would block other
        // Factory processes that want to write.
        tx.commit()?;
        let mut parts = Vec::new();
        for (part, member) in state.pairs() {
            parts.push(self.part_view(name, part, member, started || observe_all)?);
        }
        let merged = parts.iter().all(|p| p["state"] == "merged");
        let partial = !merged && parts.iter().any(|p| p["state"] == "merged");
        let next = state.next(&parts, digest.as_deref(), approval.is_ok(), merged);
        let mut report = json!({"name":name,"issue":state.plan.issue,"definition":state.plan.definition,
            "closed":state.closed,"parts":parts,"checks":checks,"digest":digest,
            "approved":approval.is_ok(),"reason":approval.err().map(|e|format!("{e:#}")),
            "merged":merged,"notice":partial.then_some("Nothing was reverted. Merged parts stay merged."),"next":next});
        if include_record && let Ok(current) = record {
            report["digest_input"] = Value::String(serde_json::to_string(&current)?);
        }
        Ok(report)
    }

    fn part_view(
        &self,
        name: &str,
        part: &Repository,
        member: &Member,
        inspect: bool,
    ) -> Result<Value> {
        let facts = member.review.as_ref();
        let last = if let Some(review) = facts {
            self.last(name, review)?
        } else {
            Step::default()
        };
        let mut target = None;
        let (state, message) = match facts.filter(|_| inspect) {
            None => ("unknown", "The target has not been checked.".to_owned()),
            Some(review) => match integration::observe(self.store, part, review) {
                Err(error) => ("unknown", format!("Cannot read the target: {error}.")),
                Ok(seen) => {
                    target = Some(seen.commit.clone());
                    if seen.merged {
                        let detail = if last.error.is_some() {
                            "The change is merged but delivery reported an error."
                        } else {
                            "The target contains the reviewed commit or its tree."
                        };
                        ("merged", detail.into())
                    } else if last.published && last.state != "merged" {
                        let message = if last.error.is_some() {
                            "The published change is not merged and tracker publication needs a retry."
                        } else {
                            "A person must merge the published branch or pull request."
                        };
                        ("waiting_for_merge", message.into())
                    } else if seen.commit != review.base.as_str() {
                        ("not merged", integration::moved(&part.project))
                    } else {
                        (
                            "not merged",
                            "The target does not contain the reviewed change.".into(),
                        )
                    }
                }
            },
        };
        Ok(
            json!({"project":part.project,"edges":part.edges,"issue":member.issue,"run":member.run,
            "attempt":facts.map(|f|f.attempt),"base":facts.map(|f|&f.base),"revision":facts.map(|f|&f.revision),
            "policy":facts.map(|f|&f.policy),"approved":member.approved,"proof":member.proof,
            "target":part.integration.target,"target_commit":target,"state":state,"message":message,
            "last_state":last.state,"last_commit":last.commit,"error":last.error}),
        )
    }
}

impl State {
    fn next(&self, parts: &[Value], digest: Option<&str>, approved: bool, merged: bool) -> String {
        let name = &self.plan.name;
        if self.closed {
            return "This change set is closed.".into();
        }
        if let Some((part, _)) = self.pairs().find(|(_, m)| m.run.is_none()) {
            return format!(
                "Attach a run with changeset attach {name} {} --run ID.",
                part.project
            );
        }
        if let Some(reason) = &self.problem {
            return format!("Resolve {reason} and inspect changeset show {name}.");
        }
        let Some(hash) = digest else {
            return format!("Run the combined checks with changeset test {name}.");
        };
        for member in &self.members {
            if !member.approved
                && let Some(review) = &member.review
            {
                return format!(
                    "Approve {} with run approve {} --revision {} --operator NAME.",
                    review.project,
                    review.run,
                    review.revision.as_str()
                );
            }
        }
        if !approved {
            return format!(
                "Confirm with changeset approve {name} --digest {hash} --operator NAME."
            );
        }
        if let Some(first) = parts.iter().find(|p| p["state"] != "merged") {
            if first["state"] == "waiting_for_merge" && first["error"].is_null() {
                return format!(
                    "Merge the published change and repeat changeset integrate {name}."
                );
            }
            if first["message"]
                .as_str()
                .is_some_and(|s| s.contains("target of "))
            {
                return format!(
                    "Start a new run and use changeset attach {name} {} --run ID.",
                    first["project"].as_str().unwrap_or_default()
                );
            }
        }
        if parts.iter().any(|p| !p["error"].is_null()) {
            return format!("Resolve the delivery error and repeat changeset integrate {name}.");
        }
        if merged {
            return format!(
                "All parts are merged. End the set with changeset close {name} --operator NAME. Releases and version pins are a separate owner decision."
            );
        }
        format!("Continue with changeset integrate {name}.")
    }
}
