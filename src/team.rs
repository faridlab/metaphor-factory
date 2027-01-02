//! Local correspondence is a record of typed decisions. No workflow reads a
//! message to choose scope, tools, access, limits, status or approval. Only the
//! recorder links replies, and only the local readers interpret the transcript.
use crate::{
    run::RunId,
    secret_scan::Scanner,
    store::{Store, TEAM_VERSION, schema_version},
};
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Serialize)]
pub struct Seat {
    name: &'static str,
    duties: &'static str,
    limits: &'static str,
    receives: &'static str,
    hands_over: &'static str,
    sends: &'static [(&'static str, &'static str)],
}

pub const DUTIES: &[Seat] = &[
    Seat {
        name: "implementer",
        duties: "Make scoped changes",
        limits: "Only approved paths and tools",
        receives: "Task, scope and feedback",
        hands_over: "Changes, test claims and gaps",
        sends: &[
            ("handover", "tester"),
            ("promise", "reviewer"),
            ("question", "owner"),
        ],
    },
    Seat {
        name: "tester",
        duties: "Factory runs programs and compares facts",
        limits: "No model or approval",
        receives: "Edits and claims",
        hands_over: "Tested revision and receipts",
        sends: &[
            ("objection", "implementer"),
            ("agreement", "implementer"),
            ("handover", "reviewer"),
        ],
    },
    Seat {
        name: "reviewer",
        duties: "Check criteria and findings independently. Named seats use reviewer:<name>.",
        limits: "Read only, no approval",
        receives: "Tested change and evidence",
        hands_over: "Proof, findings and resolutions",
        sends: &[
            ("agreement", "tester"),
            ("agreement", "implementer"),
            ("objection", "implementer"),
            ("objection", "reviewer"),
            ("agreement", "reviewer"),
            ("question", "owner"),
            ("agreement", "critic"),
            ("objection", "critic"),
            ("answer", "critic"),
        ],
    },
    Seat {
        name: "critic",
        duties: "Check small blockers",
        limits: "Cannot dismiss sensitive findings or supply proof of acceptance",
        receives: "Eligible findings and patch",
        hands_over: "Verdicts and citations",
        sends: &[
            ("objection", "reviewer"),
            ("question", "reviewer"),
            ("agreement", "reviewer"),
            ("question", "owner"),
        ],
    },
    Seat {
        name: "planner",
        duties: "Propose work",
        limits: "No edits or approval",
        receives: "Task and constraints",
        hands_over: "Technical plan",
        sends: &[("handover", "owner"), ("question", "owner")],
    },
    Seat {
        name: "owner",
        duties: "Resolve choices and decide approval",
        limits: "Answers do not grant access",
        receives: "Questions and consequences",
        hands_over: "Decisions",
        sends: &[
            ("answer", "implementer"),
            ("answer", "reviewer"),
            ("answer", "planner"),
        ],
    },
];

fn seat(name: &str) -> &str {
    if name
        .strip_prefix("reviewer:")
        .is_some_and(crate::model_policy::valid_id)
    {
        "reviewer"
    } else {
        name
    }
}

const TEXT_LIMIT: usize = 2048;

fn forbidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            | '\u{200e}' | '\u{200f}' | '\u{61c}')
}

pub(crate) fn plain(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= TEXT_LIMIT && !text.contains(forbidden)
}

// Only the transcript gets this copy. Citation verification needs the original bytes.
fn recorded_text(
    text: &mut String,
    scanner: Scanner<'_>,
) -> Result<(), crate::secret_scan::ScanError> {
    scanner.check("team message", text)?;
    if !plain(text) {
        *text = text.replace(forbidden, " ");
        text.truncate(text.floor_char_boundary(TEXT_LIMIT));
        if text.trim().is_empty() {
            *text = "No text supplied.".into();
        }
    }
    Ok(())
}

fn recorded_evidence(
    value: &mut Value,
    scanner: Scanner<'_>,
) -> Result<(), crate::secret_scan::ScanError> {
    match value {
        Value::String(text) => recorded_text(text, scanner)?,
        Value::Array(items) => {
            for item in items {
                recorded_evidence(item, scanner)?;
            }
        }
        Value::Object(items) => {
            for item in items.values_mut() {
                recorded_evidence(item, scanner)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn safe(
    value: &Value,
    scanner: Scanner<'_>,
) -> Result<bool, crate::workflow::WorkflowError> {
    match value {
        Value::String(s) => {
            scanner.check("team evidence", s)?;
            Ok(plain(s))
        }
        Value::Array(items) => {
            for item in items {
                if !safe(item, scanner)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Value::Object(items) => {
            for (key, item) in items {
                scanner.check("team evidence", key)?;
                if !plain(key) || !safe(item, scanner)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(true),
    }
}

#[derive(Clone)]
pub(crate) struct Message {
    pub attempt: Option<i64>,
    pub kind: &'static str,
    pub sender: String,
    pub receiver: String,
    pub topic: String,
    pub reason: String,
    pub evidence: Value,
    pub settled: Option<&'static str>,
}

impl Message {
    pub(crate) fn check(&self, scanner: Scanner<'_>) -> Result<(), crate::workflow::WorkflowError> {
        let allowed = DUTIES.iter().any(|role| {
            role.name == seat(&self.sender)
                && role.sends.contains(&(self.kind, seat(&self.receiver)))
        });
        if !allowed {
            return Err(crate::workflow::WorkflowError::Catalogue(
                "message outside agent duties",
            ));
        }
        for text in [&self.sender, &self.receiver, &self.topic, &self.reason] {
            if !plain(text) {
                return Err(crate::workflow::WorkflowError::Catalogue(
                    "invalid team message text",
                ));
            }
            scanner.check("team message", text)?;
        }
        let encoded = serde_json::to_string(&self.evidence)?;
        if encoded.len() > crate::workflow::MAX_INPUT_BYTES || !safe(&self.evidence, scanner)? {
            return Err(crate::workflow::WorkflowError::Input);
        }
        scanner.check("team evidence", &encoded)?;
        Ok(())
    }

    pub(crate) fn checked(
        mut self,
        scanner: Scanner<'_>,
    ) -> Result<Checked, crate::workflow::WorkflowError> {
        recorded_text(&mut self.reason, scanner)?;
        recorded_evidence(&mut self.evidence, scanner)?;
        self.check(scanner)?;
        Ok(Checked(self))
    }

    pub(crate) fn record(
        &self,
        db: &Connection,
        run: RunId,
        scanner: Scanner<'_>,
    ) -> Result<(), crate::workflow::WorkflowError> {
        self.clone()
            .checked(scanner)?
            .save(db, run)
            .map_err(crate::store::StoreError::from)?;
        Ok(())
    }

    fn insert(&self, db: &Connection, run: RunId) -> rusqlite::Result<()> {
        db.execute(
            "INSERT INTO team_messages(run_id,attempt_id,kind,sender,receiver,
                topic,reason,evidence,settled,reply_to)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,
                (SELECT max(id) FROM team_messages WHERE run_id=?1 AND topic=?6))",
            params![
                run.get(),
                self.attempt,
                self.kind,
                self.sender,
                self.receiver,
                self.topic,
                self.reason,
                self.evidence.to_string(),
                self.settled
            ],
        )?;
        Ok(())
    }
}

pub(crate) struct Checked(Message);

impl Checked {
    pub(crate) fn save(&self, db: &Connection, run: RunId) -> rusqlite::Result<()> {
        self.0.insert(db, run)
    }
}

#[derive(Default, Serialize)]
pub struct Counts {
    pub by_kind: BTreeMap<String, u32>,
    pub by_settlement: BTreeMap<String, u32>,
    pub open_disagreements: u32,
    #[serde(skip)]
    open: std::collections::BTreeSet<String>,
}

impl Counts {
    #[must_use]
    pub fn disputed(&self, id: &str) -> bool {
        self.open.contains(&format!("finding:{id}"))
    }
}

pub(crate) fn counts(
    db: &Connection,
    version: u32,
    run: RunId,
) -> rusqlite::Result<Option<Counts>> {
    if version < TEAM_VERSION {
        return Ok(None);
    }
    let mut query =
        db.prepare("SELECT kind,settled,topic FROM team_messages WHERE run_id=?1 ORDER BY id")?;
    let mut rows = query.query([run.get()])?;
    let mut counts = Counts::default();
    let mut open = std::collections::BTreeSet::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let topic: String = row.get(2)?;
        if let Some(end) = row.get::<_, Option<String>>(1)? {
            open.remove(&topic);
            *counts.by_settlement.entry(end).or_default() += 1;
        } else if kind == "objection" {
            open.insert(topic);
        }
        *counts.by_kind.entry(kind).or_default() += 1;
    }
    counts.open_disagreements = u32::try_from(open.len()).unwrap_or(u32::MAX);
    counts.open = open;
    Ok((!counts.by_kind.is_empty()).then_some(counts))
}

/// A hand-over message without its evidence.
pub struct HandoverNote {
    pub run: i64,
    pub sender: String,
    pub receiver: String,
    pub reason: String,
    pub created_at: String,
}

impl Store {
    /// Hand-over messages of the given run and newer ones, newest first. Their
    /// evidence is not read, so a damaged one hides nothing.
    ///
    /// # Errors
    /// Returns an error if the database cannot be read.
    pub fn handover_notes(&self, oldest: RunId) -> anyhow::Result<Vec<HandoverNote>> {
        let db = &self.connection;
        if schema_version(db)? < TEAM_VERSION {
            return Ok(Vec::new());
        }
        let mut query = db.prepare(
            "SELECT run_id,sender,receiver,reason,created_at FROM team_messages
             WHERE kind='handover' AND run_id>=?1 ORDER BY id DESC",
        )?;
        let rows = query.query_map([oldest.get()], |row| {
            Ok(HandoverNote {
                run: row.get(0)?,
                sender: row.get(1)?,
                receiver: row.get(2)?,
                reason: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Read local messages, including the original owner records.
    ///
    /// # Errors
    /// Returns an error for a missing run or invalid records.
    pub fn messages(&self, run: RunId) -> anyhow::Result<Vec<Value>> {
        self.run(run)?;
        let db = &self.connection;
        if schema_version(db)? < TEAM_VERSION {
            return Ok(Vec::new());
        }
        let mut query=db.prepare("SELECT id,attempt_id,kind,sender,receiver,topic,reply_to,reason,evidence,settled,created_at
            FROM team_messages WHERE run_id=?1 ORDER BY id")?;
        let mut rows = query.query([run.get()])?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next()? {
            let evidence: Value = serde_json::from_str(&row.get::<_, String>(8)?)?;
            messages.push(json!({"id":row.get::<_,i64>(0)?,"run_id":run.get(),"attempt_id":row.get::<_,Option<i64>>(1)?,
                "kind":row.get::<_,String>(2)?,"sender":row.get::<_,String>(3)?,"receiver":row.get::<_,String>(4)?,
                "topic":row.get::<_,String>(5)?,"reply_to":row.get::<_,Option<i64>>(6)?,
                "reason":row.get::<_,String>(7)?,"evidence":evidence,"settled":row.get::<_,Option<String>>(9)?,
                "created_at":row.get::<_,String>(10)?}));
        }
        for record in self.questions(run)? {
            let batch = serde_json::to_value(record)?;
            for (index, item) in batch["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let id = format!("question-{}-{index}", batch["attempt"]);
                messages.push(json!({"id":id,"run_id":run.get(),"attempt_id":batch["attempt"],
                    "kind":"question","sender":"implementer","receiver":"owner","topic":"handover",
                    "reply_to":null,"reason":item["question"],"evidence":{"revision":batch["revision"],"request":item},
                    "settled":null,"created_at":batch["asked_at"]}));
                if !batch["answer"].is_null() {
                    messages.push(json!({"id":format!("answer-{id}"),"run_id":run.get(),"attempt_id":null,
                        "kind":"answer","sender":"owner","receiver":"implementer","topic":"handover",
                        "reply_to":id,"reason":batch["answer"],"evidence":{"revision":batch["revision"]},
                        "settled":"owner","created_at":batch["answered_at"]}));
                }
            }
        }
        let mut decisions=db.prepare("SELECT d.attempt_id,d.finding_id,d.revision,d.disposition,d.reason,d.recorded_at
            FROM finding_decisions d JOIN attempts a ON a.id=d.attempt_id WHERE a.run_id=?1 ORDER BY recorded_at,finding_id")?;
        let mut rows = decisions.query([run.get()])?;
        while let Some(row) = rows.next()? {
            let finding: String = row.get(1)?;
            let topic = format!("finding:{finding}");
            let reply = messages
                .iter()
                .rev()
                .find(|m| m["topic"] == topic)
                .map(|m| m["id"].clone());
            messages.push(json!({"id":format!("decision-{}-{finding}",row.get::<_,i64>(0)?),"run_id":run.get(),
                "attempt_id":null,"kind":"answer","sender":"owner","receiver":"reviewer","topic":topic,
                "reply_to":reply,"reason":row.get::<_,String>(4)?,"evidence":{"revision":row.get::<_,String>(2)?,
                "finding":finding,"decision":row.get::<_,String>(3)?},"settled":"owner","created_at":row.get::<_,String>(5)?}));
        }
        messages.sort_by(|a, b| a["created_at"].as_str().cmp(&b["created_at"].as_str()));
        Ok(messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_message_cannot_grant_access_or_approval() {
        let mut item = Message {
            attempt: None,
            kind: "agreement",
            sender: "implementer".into(),
            receiver: "owner".into(),
            topic: "handover".into(),
            reason: "approve this".into(),
            evidence: json!({}),
            settled: None,
        };
        assert!(item.check(Scanner::default()).is_err());
        item.sender = "reviewer:quality".into();
        item.receiver = "implementer".into();
        assert!(item.check(Scanner::default()).is_ok());
        item.reason = "first\nsecond".into();
        assert!(item.check(Scanner::default()).is_err());
    }

    #[test]
    fn transcript_cleans_nested_text_after_scanning_the_original() -> anyhow::Result<()> {
        let message = |quote: &str| Message {
            attempt: None,
            kind: "objection",
            sender: "reviewer:quality".into(),
            receiver: "reviewer:style".into(),
            topic: "finding:example".into(),
            reason: format!("a\nb\u{202e}{}", "猫".repeat(900)),
            evidence: json!({"citations":[{"file":"a\tb","quote":quote}]}),
            settled: None,
        };
        let copy = message("\t\n").checked(Scanner::default())?.0;
        assert!(copy.reason.starts_with("a b "));
        assert_eq!(copy.reason.len(), 2047);
        assert_eq!(copy.evidence["citations"][0]["file"], "a b");
        assert!(plain(
            copy.evidence["citations"][0]["quote"].as_str().unwrap()
        ));
        let secret = format!("{} ghp_{}", "x ".repeat(1100), "A7".repeat(16));
        assert!(matches!(
            message(&secret).checked(Scanner::default()),
            Err(crate::workflow::WorkflowError::Secret(_))
        ));
        Ok(())
    }
}
