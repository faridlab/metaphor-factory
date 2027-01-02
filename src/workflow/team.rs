//! Typed handover state and review observations. The transcript is output only.
use super::{PolicyDocument, Round, StoreError, WorkflowError, hidden, prompts, resume};
use crate::team::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod disputes;
mod handover;
pub(super) use disputes::Discussion;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    #[serde(default = "one")]
    handover_returns: u8,
    #[serde(default)]
    topics: BTreeMap<String, String>,
}

fn one() -> u8 {
    1
}

impl Settings {
    pub(super) fn plan(&self) -> Value {
        json!({"handover_returns":self.handover_returns,"topics":self.topics,
            "max_extra_calls":{"implementer":self.handover_returns,
            "review":"No more than remediation.settle_calls, already counted."}})
    }
}

pub(super) fn validate(doc: &PolicyDocument) -> Result<(), WorkflowError> {
    if let Some(settings) = &doc.team {
        if doc.is_report() {
            return Err(WorkflowError::Catalogue(
                "team is unavailable for report workflows",
            ));
        }
        if !doc.review.require_criteria {
            return Err(WorkflowError::Catalogue(
                "team requires review.require_criteria",
            ));
        }
        if settings.handover_returns > 2 {
            return Err(WorkflowError::Catalogue(
                "team.handover_returns must be 0, 1 or 2",
            ));
        }
        if settings.topics.iter().any(|(category, name)| {
            !crate::team::plain(category) || !doc.parallel.reviewers.contains(name)
        }) {
            return Err(WorkflowError::Catalogue(
                "team.topics must map categories to named parallel.reviewers",
            ));
        }
    }
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct State {
    pub(super) used: u32,
    coverage: BTreeMap<String, Value>,
    repairs: BTreeMap<String, Value>,
    #[serde(skip)]
    pending: Vec<Message>,
}

impl State {
    pub(super) fn initial(round: &Round<'_>) -> Result<Option<Self>, WorkflowError> {
        if round.input.policy.document.team.is_none() {
            return Ok(None);
        }
        let used = round
            .store
            .connection
            .query_row(
                "SELECT coalesce(json_extract(inputs,'$.returns'),0)
             FROM run_checkpoints WHERE run_id=?1",
                [round.input.run.get()],
                |r| r.get(0),
            )
            .map_err(StoreError::from)?;
        Ok(Some(Self {
            used,
            ..Self::default()
        }))
    }

    pub(super) fn record(
        &self,
        round: &Round<'_>,
        tx: &rusqlite::Connection,
    ) -> Result<(), WorkflowError> {
        for message in &self.pending {
            message.record(tx, round.input.run, round.input.scanner())?;
        }
        Ok(())
    }

    pub(super) fn clear(&mut self) {
        self.pending.clear();
    }
}

fn visible(doc: &PolicyDocument) -> BTreeSet<&str> {
    doc.gates
        .iter()
        .map(crate::gates::Gate::name)
        .chain(doc.browser.as_ref().map(|_| super::browser::NAME))
        .chain(doc.migrations.as_ref().map(|_| super::migrations::NAME))
        .filter(|name| *name != hidden::NAME)
        .collect()
}

pub(super) fn line(data: &Value) -> String {
    data.to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{85}', "\\u0085")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

pub(super) fn carry(
    db: &rusqlite::Connection,
    id: crate::run::RunId,
    inputs: &mut Value,
) -> Result<(), StoreError> {
    use rusqlite::OptionalExtension;
    // A new dispatch replaces progress. Preserve the debit even if it stops
    // before the first new worktree checkpoint.
    let used = db
        .query_row(
            "SELECT coalesce(json_extract(progress,'$[0].team.used'),
                         json_extract(inputs,'$.returns'),0)
         FROM run_checkpoints WHERE run_id=?1",
            [id.get()],
            |r| r.get::<_, u32>(0),
        )
        .optional()?
        .unwrap_or_default();
    if used > 0 {
        inputs["returns"] = json!(used);
    }
    Ok(())
}

impl super::Policy {
    pub(super) fn team_request(
        &self,
        base: &crate::context::Context,
        repairing: bool,
    ) -> Result<Option<crate::context::Context>, WorkflowError> {
        let doc = &self.document;
        if doc.team.is_none() {
            return Ok(None);
        }
        let repair = if repairing {
            "Include fixed (finding IDs) and not_fixed (rows with finding and reason). List each supplied blocker once."
        } else {
            ""
        };
        Ok(Some(doc.prompts.extend(
            base,
            prompts::TEAM_REQUEST,
            &[("gates", &line(&json!(visible(doc)))), ("repair", repair)],
        )?))
    }
}

// Repair history is included before grouping. Keep optional claims out of it.
pub(super) fn without_handover(output: &str) -> Result<String, WorkflowError> {
    let Ok(mut value) = serde_json::from_str::<Value>(output) else {
        return Ok(output.to_owned());
    };
    if let Some(map) = value.as_object_mut() {
        map.remove("handover");
    }
    Ok(serde_json::to_string(&value)?)
}
