//! Private evidence for each review and a text-free summary for the run.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::approval::{ApprovalError, ReviewInput};
use crate::review::{Dismissal, Findings, RecordedFinding};
use crate::run::RunId;
use crate::store::{Store, append_event};

pub(crate) fn identity(id: &str) -> &str {
    id.split_once('-')
        .filter(|(base, n)| base.len() == 64 && n.parse::<u32>().is_ok())
        .map_or(id, |(base, _)| base)
}

// Record the offers before starting the provider. A crash or malformed answer
// cannot buy a second judgment. Each event detail fits three SHA-256 IDs.
pub(crate) fn reserve(db: &Connection, attempt: i64, ids: &[String]) -> rusqlite::Result<()> {
    for group in ids.chunks(3) {
        append_event(db, attempt, "settle_ids", Some(&group.join(" ")))?;
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Ledger {
    pub messages: Vec<crate::team::Checked>,
    pub sensitive: BTreeSet<String>,
    pub fixed: Vec<RecordedFinding>,
    pub reasons: BTreeMap<String, String>,
    pub choices: BTreeMap<String, String>,
    pub dismissed: Vec<Dismissal>,
    pub revisions: BTreeMap<String, String>,
}

impl Ledger {
    pub(crate) fn load(db: &Connection, run: RunId) -> Result<Self, ApprovalError> {
        let mut ledger = Self::default();
        let mut query = db.prepare(
            "SELECT finding_id, o.status, sensitive, document FROM finding_outcomes o
             JOIN attempts a ON a.id=o.attempt_id WHERE a.run_id=?1 ORDER BY attempt_id",
        )?;
        let mut rows = query.query([run.get()])?;
        let mut carried = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            if row.get::<_, bool>(2)? {
                ledger.sensitive.insert(identity(&id).to_owned());
            }
            let text: String = row.get(3)?;
            let status: String = row.get(1)?;
            if status == "dismissed" {
                carried.insert(id, serde_json::from_str(&text)?);
            } else {
                carried.remove(&id);
                let document: Document = serde_json::from_str(&text)?;
                if status == "open"
                    && let Some(reason) = document.owner_choice
                {
                    ledger.choices.insert(id.clone(), reason);
                } else {
                    ledger.choices.remove(&id);
                }
                ledger.revisions.insert(id, document.revision);
            }
        }
        ledger.dismissed = carried.into_values().collect();
        Ok(ledger)
    }

    pub(crate) fn save(
        &self,
        db: &Connection,
        run: RunId,
        input: &ReviewInput<'_>,
        review: &Findings,
    ) -> Result<(), ApprovalError> {
        for message in &self.messages {
            message.save(db, run)?;
        }
        let attempt = input.result.id;
        let revision = input.handoff.details().tested.as_str();
        let mut insert = db.prepare(
            "INSERT INTO finding_outcomes(attempt_id,finding_id,status,sensitive,document)
             VALUES(?1,?2,?3,?4,?5) ON CONFLICT(attempt_id,finding_id) DO NOTHING",
        )?;
        for (status, row) in review
            .structured()
            .filter(|f| !f.is_reuse())
            .map(|f| ("open", f))
            .chain(self.fixed.iter().map(|f| ("fixed", f)))
        {
            let document = json!({"finding":row,"revision":revision,"reason":self.reasons.get(&row.id),
                "owner_choice":review.owner_choices.get(&row.id)});
            insert.execute(params![
                attempt,
                row.id,
                status,
                self.sensitive.contains(identity(&row.id)),
                document.to_string()
            ])?;
        }
        for item in &review.dismissed {
            let added = insert.execute(params![
                attempt,
                item.finding.id,
                "dismissed",
                false,
                serde_json::to_string(item)?
            ])?;
            if added == 1 && item.judge_attempt == attempt {
                crate::history::dismissed(db, run, input.policy, item)?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub struct Document {
    pub finding: RecordedFinding,
    pub revision: String,
    pub owner_choice: Option<String>,
    pub reason: Option<String>,
}

#[derive(Default, Serialize)]
pub struct Totals {
    pub raised: u32,
    pub fixed: u32,
    pub dismissed: u32,
    pub accepted: u32,
    pub rejected: u32,
    pub open: u32,
    pub not_checked_again: u32,
    pub sensitive: Vec<Sensitive>,
}

#[derive(Serialize)]
pub struct Sensitive {
    pub id: String,
    pub severity: String,
    pub status: String,
}

impl std::fmt::Display for Totals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Findings  raised {}  fixed {}  dismissed {}  accepted {}  rejected {}  open {}  not checked again {}",
            self.raised,
            self.fixed,
            self.dismissed,
            self.accepted,
            self.rejected,
            self.open,
            self.not_checked_again
        )
    }
}

// Only explicit resolutions are fixes. An empty later review after a fresh
// start can leave earlier findings without a resolution.
const LATEST: &str = "
    WITH newest AS (
        SELECT finding_id, max(attempt_id) AS attempt_id FROM finding_outcomes
        JOIN attempts a ON a.id=attempt_id WHERE a.run_id=?1 GROUP BY finding_id
    ), last_review AS (
        SELECT max(id) AS last FROM attempts a WHERE run_id=?1 AND (
            EXISTS(SELECT 1 FROM reviews r WHERE r.attempt_id=a.id)
            OR EXISTS(SELECT 1 FROM attempt_events e WHERE e.attempt_id=a.id AND e.name='round_reviewed')
            OR EXISTS(SELECT 1 FROM finding_outcomes o WHERE o.attempt_id=a.id))
    )
    SELECT o.finding_id, o.sensitive, json_extract(o.document,'$.finding.severity'),
        CASE WHEN o.status!='open' THEN o.status
             WHEN d.disposition IS NOT NULL THEN d.disposition
             WHEN o.attempt_id<last THEN 'not_checked_again'
             ELSE 'open' END AS outcome, o.document
    FROM newest JOIN finding_outcomes o USING(finding_id,attempt_id)
    LEFT JOIN finding_decisions d USING(finding_id,attempt_id)
    CROSS JOIN last_review ORDER BY o.finding_id";

pub(crate) fn totals(
    db: &Connection,
    version: u32,
    run: RunId,
) -> rusqlite::Result<Option<Totals>> {
    let mut totals = Totals::default();
    if version >= crate::store::SETTLE_VERSION {
        let mut query = db.prepare(LATEST)?;
        let mut rows = query.query([run.get()])?;
        while let Some(row) = rows.next()? {
            let status: String = row.get(3)?;
            match status.as_str() {
                "fixed" => totals.fixed += 1,
                "dismissed" => totals.dismissed += 1,
                "accepted" => totals.accepted += 1,
                "rejected" => totals.rejected += 1,
                "not_checked_again" => totals.not_checked_again += 1,
                "open" => totals.open += 1,
                _ => return Err(rusqlite::Error::InvalidQuery),
            }
            totals.raised += 1;
            if row.get::<_, bool>(1)? {
                totals.sensitive.push(Sensitive {
                    id: row.get(0)?,
                    severity: row.get(2)?,
                    status,
                });
            }
        }
    }
    // A clean receipt needs no event, so older reviews can show zero too.
    // Any untracked finding, in this review or an earlier round, rules it out.
    if totals.raised == 0
        && (version < crate::store::REVIEW_FINDINGS_VERSION
            || !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM reviews r WHERE r.run_id=?1 AND r.findings=
                     (SELECT count(*) FROM review_findings f WHERE f.attempt_id=r.attempt_id))
                 AND NOT EXISTS(SELECT 1 FROM review_findings f JOIN attempts a ON a.id=f.attempt_id
                                WHERE a.run_id=?1 AND f.id NOT GLOB 'reuse-*')",
                [run.get()],
                |r| r.get::<_, bool>(0),
            )?)
    {
        return Ok(None);
    }
    Ok(Some(totals))
}

#[derive(Default)]
pub struct Details {
    pub open: Vec<Document>,
    pub dismissed: Vec<Dismissal>,
    pub sensitive: Vec<(String, RecordedFinding)>,
}

impl Store {
    /// Private text for the local console. Never include it in the audit.
    /// # Errors
    /// Returns an error for unreadable or malformed local evidence.
    pub fn finding_details(&self, run: RunId) -> Result<Details, ApprovalError> {
        let mut details = Details::default();
        if crate::store::schema_version(&self.connection)? < crate::store::SETTLE_VERSION {
            return Ok(details);
        }
        let mut query = self.connection.prepare(LATEST)?;
        let mut rows = query.query([run.get()])?;
        while let Some(row) = rows.next()? {
            let status: String = row.get(3)?;
            let text: String = row.get(4)?;
            if status == "dismissed" {
                details.dismissed.push(serde_json::from_str(&text)?);
            } else {
                let document: Document = serde_json::from_str(&text)?;
                if row.get::<_, bool>(1)? {
                    details
                        .sensitive
                        .push((status.clone(), document.finding.clone()));
                }
                if status == "open" {
                    details.open.push(document);
                }
            }
        }
        Ok(details)
    }
}
