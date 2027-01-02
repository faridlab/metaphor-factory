//! Bind the explanation, operator choice and observed merge to the same review.

use std::path::Path;

use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use super::Reading;
use crate::{
    approval::{ApprovalError, ReviewInput},
    git,
    handoff::Revision,
    run::RunId,
    secret_scan::Scanner,
    store::{EXPLANATION_VERSION, Store, schema_version},
};

#[derive(Clone, Copy, clap::ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Choice {
    Answered,
    ExplanationRequested,
    Skipped,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::ExplanationRequested => "explanation-requested",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Serialize)]
pub struct ReadingAudit {
    questions: u32,
    choice: Option<String>,
}

impl Reading {
    pub(crate) fn save(
        &self,
        db: &Connection,
        input: &ReviewInput<'_>,
    ) -> Result<(), ApprovalError> {
        // A bug reproduction or a repair may have introduced the line before the final commit.
        let handoff = input.handoff.details();
        let range = format!("{}..{}", handoff.base.as_str(), handoff.tested.as_str());
        let history = git::text(input.checkout, &["rev-list", "--first-parent", &range])?;
        let commits = history.lines().collect::<Vec<_>>();
        db.execute(
            "INSERT INTO run_explanations(attempt_id,document,commits) VALUES(?1,?2,?3)",
            params![
                input.result.id,
                serde_json::to_string(self)?,
                serde_json::to_string(&commits)?
            ],
        )?;
        Ok(())
    }
}

impl Store {
    pub(crate) fn reading_audit(
        &self,
        run: RunId,
        version: u32,
    ) -> rusqlite::Result<Option<ReadingAudit>> {
        if version < EXPLANATION_VERSION {
            return Ok(None);
        }
        self.connection
            .query_row(
                "SELECT json_array_length(e.document,'$.questions'),e.choice
             FROM run_explanations e JOIN reviews r USING(attempt_id) WHERE r.run_id=?1",
                [run.get()],
                |row| {
                    Ok(ReadingAudit {
                        questions: row.get(0)?,
                        choice: row.get(1)?,
                    })
                },
            )
            .optional()
    }

    // The approval row owns the operator and time. Both writes share a transaction.
    pub(crate) fn record_reading(
        &self,
        save: bool,
        attempt: i64,
        choice: Option<Choice>,
        operator: &str,
    ) -> Result<Option<String>, ApprovalError> {
        let stored: Option<(String, Option<String>, Option<String>)> = self
            .connection
            .query_row(
                "SELECT e.document,e.choice,a.operator FROM run_explanations e
             LEFT JOIN approvals a USING(attempt_id) WHERE e.attempt_id=?1",
                [attempt],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((document, previous, owner)) = stored else {
            return if choice.is_some() {
                Err(ApprovalError::NoReading)
            } else {
                Ok(None)
            };
        };
        let reading: Reading = serde_json::from_str(&document)?;
        if reading.questions.is_empty() {
            if choice.is_some() {
                return Err(ApprovalError::NoReading);
            }
        } else {
            let choice = choice
                .ok_or_else(|| ApprovalError::ReadingRequired(reading.questions.join("\n")))?;
            if let Some(saved) = previous {
                if saved != choice.label() || owner.as_deref() != Some(operator) {
                    return Err(ApprovalError::ReadingDecided);
                }
            } else if save {
                self.connection.execute(
                    "UPDATE run_explanations SET choice=?2 WHERE attempt_id=?1",
                    params![attempt, choice.label()],
                )?;
            }
        }
        let reason = reading.explanation.map(|claims| claims.why);
        if let Some(text) = &reason {
            Scanner::new(self.state_dir()?, &[]).check("public reason", text)?;
        }
        Ok(reason)
    }

    /// Read the current review's explanation and questions before approval.
    ///
    /// # Errors
    /// Returns an error for an unknown run or unreadable evidence.
    pub fn explain_run(&self, run: RunId) -> Result<Value> {
        let task = self.run(run)?.task;
        let record: Option<(String, String)> = if schema_version(&self.connection)?
            >= EXPLANATION_VERSION
        {
            self.connection.query_row(
                "SELECT r.revision,e.document FROM reviews r JOIN run_explanations e USING(attempt_id)
                 WHERE r.run_id=?1",
                [run.get()],
                |row| Ok((row.get(0)?,row.get(1)?)),
            ).optional()?
        } else {
            None
        };
        let Some((revision, document)) = record else {
            return Ok(json!({"run":run,"message":"No explanation recorded for this run."}));
        };
        let mut view: Value = serde_json::from_str(&document)?;
        view["run"] = json!(run);
        view["revision"] = json!(revision);
        view["tracker"] = json!(task.tracker());
        view["issue"] = json!(task.issue());
        Ok(view)
    }

    /// Look up a line in the operator's checkout using only confirmed merges.
    ///
    /// # Errors
    /// Returns an error if Git cannot blame the line or local history cannot be read.
    pub fn explain_line(&self, root: &Path, path: &str, line: u32) -> Result<Value> {
        ensure!(
            line > 0 && super::relative(path),
            "expected a relative file and a positive line number"
        );
        let range = format!("{line},{line}");
        let blame = git::output(
            root,
            &[
                "blame",
                "--no-textconv",
                "--porcelain",
                "-L",
                &range,
                "--",
                path,
            ],
        )?;
        let hash = blame.split(|&c| c == b' ').next().unwrap_or_default();
        let revision = Revision::try_from(std::str::from_utf8(hash)?.to_owned())?;
        let id: Option<i64> = if schema_version(&self.connection)? >= EXPLANATION_VERSION {
            self.connection
                .query_row(
                    "SELECT r.run_id FROM run_explanations e JOIN reviews r USING(attempt_id)
                 WHERE e.merged_at IS NOT NULL AND (e.merge_revision=?1 OR EXISTS
                    (SELECT 1 FROM json_each(e.commits) WHERE value=?1))
                 ORDER BY e.merged_at DESC, e.attempt_id DESC LIMIT 1",
                    [revision.as_str()],
                    |row| row.get(0),
                )
                .optional()?
        } else {
            None
        };
        let Some(id) = id else {
            return Ok(
                json!({"run":null,"revision":revision,"message":"No run with a recorded merge for this line."}),
            );
        };
        let run = RunId::new(id)?;
        let mut view = self.explain_run(run)?;
        let history = crate::integration::moved::audit(
            &self.connection,
            schema_version(&self.connection)?,
            run,
        )?;
        if let Some(record) = history.last().filter(|record| record["outcome"] == "kept") {
            view["review_coverage"] = record["reason"].clone();
        }
        view["blamed_revision"] = json!(revision);
        Ok(view)
    }

    /// Count recent merges and answered reviews by area without individual data.
    ///
    /// # Errors
    /// Returns an error for a zero period or unreadable history.
    pub fn unread(&self, days: u32) -> Result<Vec<Value>> {
        ensure!(days > 0, "--days must be positive");
        if schema_version(&self.connection)? < EXPLANATION_VERSION {
            return Ok(Vec::new());
        }
        let mut query = self.connection.prepare(
            "SELECT area.value,count(*),sum(e.choice='answered')
             FROM run_explanations e, json_each(e.document,'$.areas') area
             WHERE e.merged_at BETWEEN unixepoch()-86400*?1 AND unixepoch()
             GROUP BY area.value ORDER BY count(*) DESC, area.value",
        )?;
        let rows = query.query_map([days], |row| {
            Ok(json!({
                "area": row.get::<_,String>(0)?,
                "merged": row.get::<_,i64>(1)?,
                "answered": row.get::<_,i64>(2)?
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
