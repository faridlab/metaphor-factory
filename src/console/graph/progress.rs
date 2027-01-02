use metaphor_factory::{
    audit::RunAudit, run::RunStatus, store::Store, workflow::definition::Snapshot,
};

use super::{Diagram, Html, Node, identity};
use crate::console::status;

pub(in crate::console) fn run(h: &mut Html, store: &Store, audit: &RunAudit) {
    let Ok(saved) = store.workflow_snapshot(audit) else {
        h.note("Saved workflow evidence unavailable.");
        return;
    };
    let data = if saved.plan.is_null() {
        &saved.workflow["definition"]
    } else {
        &saved.plan
    };
    let Ok(mut graph) = Diagram::read(data) else {
        if let Some(reason) = audit.limit_hold.as_ref().or(saved.hold.as_ref()) {
            h.note(format_args!("Dispatch hold · {reason}"));
        } else if audit.run.status == RunStatus::ReportReady {
            h.note("The exact workflow version for this report is unavailable.");
        }
        return;
    };
    h.heading("Saved workflow");
    if !saved.workflow.is_null() {
        h.note(identity(&saved.workflow));
    }
    if saved.plan.is_null() {
        h.note("Only the definition was recorded. Policy expansion is unavailable.");
    }
    graph.progress(h, audit, &saved);
    graph.draw(h);
}

impl Diagram {
    fn progress(&mut self, h: &mut Html, audit: &RunAudit, saved: &Snapshot) {
        use RunStatus::{
            Approved, AwaitingApproval, ChangesRequired, Checking, GateHeld, Implementing,
            NeedsInput, Reviewing, TrackerHeld,
        };
        let status = audit.run.status;
        let failure = self.mark_receipts(audit, saved);
        let find = |kind: &str| self.steps.iter().position(|s| s.kind == kind);
        let next = || self.steps.iter().position(|s| s.state == "Pending");
        let mut reason = None;
        let cursor = match status {
            Approved if status::invalid(audit) && !saved.integrated => {
                reason = Some("approval is not valid");
                find("human_approval")
            }
            Approved => find("integrate").or(Some(self.steps.len())),
            AwaitingApproval => {
                reason = Some("owner approval required");
                find("human_approval")
            }
            ChangesRequired => {
                reason = Some("blocking review findings");
                find("review")
            }
            TrackerHeld => {
                reason = Some("tracker update pending");
                find("tracker")
            }
            GateHeld | NeedsInput => {
                let (index, message) = self.hold(audit, saved, failure);
                reason = Some(message);
                index.or_else(next)
            }
            Reviewing if audit.technical_plan.is_none() && find("plan").is_some() => find("plan"),
            Reviewing => find("review"),
            Implementing => next()
                .filter(|&i| {
                    self.steps[i].baseline.is_some()
                        || matches!(
                            self.steps[i].kind.as_str(),
                            "plan" | "describe" | "reproduce"
                        )
                })
                .or_else(|| find("implement")),
            Checking if self.steps.iter().any(|node| node.state == "Current") => None,
            Checking if audit.review.is_some() => {
                find("completion_check").or_else(|| find("tracker"))
            }
            Checking => next(),
            _ => None,
        };
        if let Some(index) = cursor {
            for node in &mut self.steps[..index] {
                if node.state == "Pending" {
                    node.state = "Finished";
                }
            }
            if let Some(node) = self.steps.get_mut(index) {
                if let Some(message) = reason {
                    node.state = "Waiting";
                    h.note(format_args!(
                        "Held at {} · {} · {message}",
                        node.id,
                        node.name.as_deref().unwrap_or(&node.kind)
                    ));
                } else if status != Approved {
                    node.state = "Current";
                }
            }
        } else if let Some(message) = reason {
            h.note(format_args!(
                "Held at {} · {message}",
                status::label(audit).replace('_', " ")
            ));
        }
    }

    fn mark_receipts<'a>(
        &mut self,
        audit: &RunAudit,
        saved: &'a Snapshot,
    ) -> Option<(usize, &'a str)> {
        let status = audit.run.status;
        let mut failure = None;
        for (index, node) in self.steps.iter_mut().enumerate() {
            node.state = "Pending";
            if status == RunStatus::ReportReady {
                node.state = "Finished";
            } else if saved.integrated && node.kind == "human_approval" && status::invalid(audit) {
                node.state = "Not valid";
            } else if let Some(mode) = &node.baseline {
                if let Some(result) = audit
                    .baseline
                    .iter()
                    .find(|b| Some(&b.name) == node.name.as_ref())
                {
                    node.state = "Finished";
                    if mode == "must_pass" && result.outcome != "passed" {
                        failure.get_or_insert((index, "required baseline did not pass"));
                    }
                }
            } else if let Some((outcome, reason)) = node.receipt(saved) {
                match outcome.as_str() {
                    "skipped" => node.state = "Skipped",
                    "passed" => node.state = "Finished",
                    "running" => node.state = "Current",
                    "failed" | "unavailable" if failure.is_none() => {
                        failure = Some((index, reason.as_deref().unwrap_or(outcome)));
                    }
                    _ => {}
                }
                if let Some(note) = reason {
                    node.notes.push(note.clone());
                }
            } else if node.finished(audit, saved) {
                node.state = "Finished";
            }
        }
        failure
    }

    fn hold<'a>(
        &self,
        audit: &'a RunAudit,
        saved: &'a Snapshot,
        failure: Option<(usize, &'a str)>,
    ) -> (Option<usize>, &'a str) {
        let find = |kind: &str| self.steps.iter().position(|s| s.kind == kind);
        if audit
            .technical_plan
            .as_ref()
            .is_some_and(|p| p.decision == "pending")
        {
            return (find("plan"), "technical plan needs owner approval");
        }
        if audit.run.status == RunStatus::NeedsInput
            || audit.questions.iter().any(|q| q.answered_at.is_none())
        {
            return (find("implement"), "owner answer required");
        }
        if saved.dependency_hold {
            return (
                find("dependency_review"),
                "dependency change needs owner review",
            );
        }
        if let Some((index, reason)) = failure {
            return (Some(index), reason);
        }
        let role = audit.attempts.last().and_then(|a| a.role.as_deref());
        let message = audit.limit_hold.as_deref().or(saved.hold.as_deref());
        if role == Some("review") {
            return (
                find("review"),
                message.unwrap_or("review held for an owner decision"),
            );
        }
        let check = self
            .steps
            .iter()
            .position(|s| s.state == "Pending" && s.kind.ends_with("_gate"));
        (
            if message.is_none() { check } else { None },
            message.unwrap_or("gate held · no detailed reason recorded"),
        )
    }
}

impl Node {
    fn finished(&self, audit: &RunAudit, saved: &Snapshot) -> bool {
        match self.kind.as_str() {
            "plan" => audit
                .technical_plan
                .as_ref()
                .is_some_and(|plan| matches!(plan.decision.as_str(), "approved" | "automatic")),
            "integrate" => saved.integrated,
            "implement" => audit.run.status == RunStatus::Checking,
            "reproduce" => audit
                .bugfix
                .as_ref()
                .is_some_and(|proof| proof["before"].is_object()),
            "prove" => audit
                .bugfix
                .as_ref()
                .is_some_and(|proof| proof["after"].is_object()),
            "describe" | "compare" => audit.refactor.as_ref().is_some_and(|proof| {
                let stage = if self.kind == "describe" {
                    "base"
                } else {
                    "final"
                };
                proof["gates"][self.name.as_deref().unwrap_or_default()][stage].is_object()
            }),
            _ => false,
        }
    }

    fn receipt<'a>(&self, saved: &'a Snapshot) -> Option<&'a (String, Option<String>)> {
        let key = match self.kind.as_str() {
            "browser_gate" | "migration_gate" | "hidden_gate" => &self.id,
            "native_gate" | "orcargo_gate" | "ci_gate" | "morse_gate" | "extension_gate"
            | "completion_check" => self.name.as_ref()?,
            _ => return None,
        };
        saved.gates.get(key)
    }
}
