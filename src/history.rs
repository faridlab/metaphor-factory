//! Append-only evidence. Private text lives separately from the public chain.

use rusqlite::{Connection, OptionalExtension, Result, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

#[cfg(unix)]
use crate::run::RunId;

#[cfg(unix)]
mod actions;
#[cfg(unix)]
mod mcp;
#[cfg(unix)]
pub use mcp::{McpAction, McpCall, McpCounts, McpDraft, record_mcp};
mod reader;
#[cfg(unix)]
mod refusals;
mod retention;
#[cfg(all(test, unix))]
mod tests;

#[cfg(all(unix, test))]
use actions::observe;
#[cfg(unix)]
pub use actions::{Configuration, deployment_name, enrol, failed_command, run_start, stopped};
#[cfg(unix)]
pub(crate) use actions::{
    Delivery, approval, comment, control, delivery, deploy, dismissed, finding, pause, publish,
    reconcile, recovery, release, report, restart, resume, return_issue, solution, switch, tracker,
    watch_off,
};
#[cfg(unix)]
pub(crate) use reader::same_comment;
pub use reader::{export, verify};
#[cfg(unix)]
pub use refusals::Refused;
#[cfg(unix)]
pub(crate) use refusals::verification_error;
#[cfg(unix)]
pub(crate) use retention::Cleanup;
pub use retention::Retention;
#[cfg(all(test, unix))]
use retention::retain;

const ZERO: &str = "0000000000000000000000000000000000000000000000000000000000000000";

pub(crate) fn digest(text: &str) -> String {
    crate::prompts::digest(text.as_bytes())
}

fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[cfg(unix)]
fn identifier(value: &str) -> String {
    if (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && crate::secret_scan::Scanner::default()
            .check("identifier", value)
            .is_ok()
    {
        value.into()
    } else {
        format!("sha256-{}", &digest(value)[..12])
    }
}

#[derive(Serialize)]
struct Row {
    seq: i64,
    at: i64,
    actor: String,
    action: String,
    target: String,
    decision: String,
    reason: String,
    policy: Option<String>,
    details: Option<String>,
    previous: String,
    hash: String,
}

impl Row {
    fn read(row: &rusqlite::Row<'_>) -> Result<Self> {
        Ok(Self {
            seq: row.get(0)?,
            at: row.get(1)?,
            actor: row.get(2)?,
            action: row.get(3)?,
            target: row.get(4)?,
            decision: row.get(5)?,
            reason: row.get(6)?,
            policy: row.get(7)?,
            details: row.get(8)?,
            previous: row.get(9)?,
            hash: row.get(10)?,
        })
    }

    fn digest(&self) -> String {
        digest(
            &json!([
                "metaphor-factory history",
                1,
                self.seq,
                self.at,
                self.actor,
                self.action,
                self.target,
                self.decision,
                self.reason,
                self.policy,
                self.details,
                self.previous
            ])
            .to_string(),
        )
    }
}

fn history_error(message: &'static str) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(message.into())
}

const INVALID_TIP: &str = "protected history has no valid last entry. Run audit verify";

fn latest(db: &Connection) -> Result<Row> {
    let last = db
        .query_row(
            "SELECT * FROM history_entries ORDER BY seq DESC LIMIT 1",
            [],
            Row::read,
        )
        .optional()?
        .ok_or_else(|| history_error(INVALID_TIP))?;
    if last.seq < 1 || !last.valid() || !is_hash(&last.previous) {
        return Err(history_error(INVALID_TIP));
    }
    let first = db
        .query_row(
            "SELECT * FROM history_entries ORDER BY seq LIMIT 1",
            [],
            Row::read,
        )
        .optional()?;
    if first.is_none_or(|row| row.seq != 1 || !row.valid()) {
        return Err(history_error(
            "protected history has no valid first entry. Run audit verify",
        ));
    }
    Ok(last)
}

#[derive(Clone)]
pub(crate) struct Entry {
    actor: &'static str,
    action: &'static str,
    target: String,
    decision: &'static str,
    reason: &'static str,
    policy: Option<String>,
    data: Option<Value>,
    project: Option<String>,
    removal: Option<String>,
}

#[cfg(unix)]
pub(crate) fn automatic_release(db: &Connection, id: RunId) -> Result<()> {
    append(db, &Entry::factory_run("limit-release", id))
}

impl Entry {
    #[cfg(unix)]
    pub(crate) fn registry(action: &'static str, details: Value) -> Self {
        let mut entry = Self::factory(action, "registry");
        entry.actor = "operator";
        entry.details(details)
    }

    #[cfg(unix)]
    pub(crate) fn space_removal(space: &crate::spaces::Registration, details: Value) -> Self {
        let mut entry = Self::registry("space-remove", details);
        entry.target = format!("space:{}:{}", digest(&space.workspace), space.identity);
        entry
    }

    #[cfg(unix)]
    pub(crate) fn change_set(name: &str) -> Self {
        let mut entry = Self::factory("change-set-approval", "factory");
        entry.actor = "operator";
        entry.target = format!("change-set:{}", identifier(name));
        entry.decision("approved")
    }

    fn factory(action: &'static str, target: &'static str) -> Self {
        Self {
            actor: "factory",
            action,
            target: target.into(),
            decision: "recorded",
            reason: "requested",
            policy: None,
            data: None,
            project: None,
            removal: None,
        }
    }

    #[cfg(unix)]
    pub(crate) fn run(action: &'static str, id: RunId) -> Self {
        let mut entry = Self::factory_run(action, id);
        entry.actor = "operator";
        entry
    }

    #[cfg(unix)]
    pub(crate) fn factory_run(action: &'static str, id: RunId) -> Self {
        let mut entry = Self::factory(action, "factory");
        entry.target = format!("run:{}", id.get());
        entry
    }

    #[cfg(unix)]
    pub(crate) fn revision(mut self, revision: &str) -> Self {
        self.target.push('@');
        self.target.push_str(&identifier(revision));
        self
    }

    #[cfg(unix)]
    pub(crate) fn policy(mut self, value: &str) -> Self {
        self.policy = Some(if is_hash(value) {
            value.into()
        } else {
            digest(value)
        });
        self
    }

    #[cfg(unix)]
    pub(crate) fn decision(mut self, value: &'static str) -> Self {
        self.decision = value;
        self
    }

    #[cfg(unix)]
    pub(crate) fn details(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    #[cfg(unix)]
    pub(crate) fn service(
        action: &'static str,
        name: &str,
        revision: &str,
        reason: &'static str,
    ) -> Self {
        let mut event = Self::factory(action, "factory");
        if matches!(action, "recovery-rule" | "recovery-approval") {
            event.actor = "operator";
        }
        event.target = format!("deployment:{}", identifier(name));
        event.reason = reason;
        event.revision(revision)
    }

    fn document(&self, db: &Connection) -> Result<Option<(Option<String>, String)>> {
        let Some(data) = &self.data else {
            return Ok(None);
        };
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt)
            .map_err(|_| history_error("cannot generate a random salt for protected history"))?;
        let mut project = self.project.clone();
        #[cfg(unix)]
        if project.is_none()
            && let Some(id) = self
                .target
                .strip_prefix("run:")
                .and_then(|s| s.split('@').next())
        {
            project = db
                .query_row(
                    &format!(
                        "SELECT {} FROM runs r LEFT JOIN queue_entries q ON q.run_id=r.id
                LEFT JOIN run_controls x ON x.run_id=r.id WHERE r.id=?1",
                        crate::queue::TARGET_COLUMNS
                    ),
                    [id],
                    |r| {
                        let workspace: Option<String> = r.get(0)?;
                        let name: Option<String> = r.get(1)?;
                        Ok(workspace.zip(name).map(|(w, p)| format!("{w}/{p}")))
                    },
                )
                .optional()?
                .flatten();
        }
        let mut document = json!({"salt":salt,"project":project,"fields":data});
        #[cfg(unix)]
        if crate::secret_scan::Scanner::default()
            .check("history", &document.to_string())
            .is_err()
        {
            if project.as_deref().is_some_and(|p| {
                crate::secret_scan::Scanner::default()
                    .check("project", p)
                    .is_err()
            }) {
                project = None;
            }
            let mut fields = data.as_object().cloned().unwrap_or_default();
            fields.retain(|_, value| value.is_number() || value.is_boolean() || value.is_null());
            document = json!({"salt":salt,"project":project,"fields":fields,
                "note":"secret detected, text omitted"});
        }
        Ok(Some((project, document.to_string())))
    }
}

pub(crate) fn immediate(db: &Connection) -> Result<Transaction<'_>> {
    Transaction::new_unchecked(db, TransactionBehavior::Immediate)
}

pub(crate) fn initialize(db: &Connection, version: u32, existing: bool) -> Result<()> {
    if version < crate::store::HISTORY_VERSION
        && db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM history_entries)",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        let mut event = Entry::factory("history-started", "factory");
        event.reason = if existing || version != 0 {
            "earlier-actions-not-covered"
        } else {
            "new-database"
        };
        append(db, &event)?;
    }
    Ok(())
}

pub(crate) fn append(db: &Connection, event: &Entry) -> Result<()> {
    let tx = if db.is_autocommit() {
        Some(immediate(db)?)
    } else {
        // A deferred reader must obtain the reserved lock before reading the tip.
        db.execute("UPDATE history_refusals SET count=count WHERE 0", [])?;
        None
    };
    if matches!(event.action, "local-branch" | "target-push") && event.decision == "started" {
        flush(db, "integrate")?;
    }
    flush(db, event.action)?;
    insert(db, event)?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(())
}

fn flush(db: &Connection, action: &'static str) -> Result<()> {
    if let Some(count) = db
        .query_row(
            "SELECT count FROM history_refusals WHERE action=?",
            [action],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        let mut summary = Entry::factory(action, "factory");
        summary.target = if action.starts_with("mcp-") {
            format!("calls:{count}")
        } else {
            format!("refusals:{count}")
        };
        summary.reason = "limit-reached";
        insert(db, &summary)?;
        db.execute("DELETE FROM history_refusals WHERE action=?", [action])?;
    }
    Ok(())
}

fn insert(db: &Connection, event: &Entry) -> Result<()> {
    let (seq, previous) = if event.action == "history-started" {
        (1, ZERO.to_owned())
    } else {
        let last = latest(db)?;
        (
            last.seq
                .checked_add(1)
                .ok_or_else(|| history_error(INVALID_TIP))?,
            last.hash,
        )
    };
    let private = event.document(db)?;
    let mut row = Row {
        seq,
        previous,
        at: db.query_row("SELECT unixepoch()", [], |r| r.get(0))?,
        actor: event.actor.into(),
        action: event.action.into(),
        target: event.target.clone(),
        decision: event.decision.into(),
        reason: event.reason.into(),
        policy: event.policy.clone(),
        details: private
            .as_ref()
            .map(|(_, text)| digest(text))
            .or_else(|| event.removal.clone()),
        hash: String::new(),
    };
    row.hash = row.digest();
    db.execute(
        "INSERT INTO history_entries VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        params![
            row.seq,
            row.at,
            row.actor,
            row.action,
            row.target,
            row.decision,
            row.reason,
            row.policy,
            row.details,
            row.previous,
            row.hash
        ],
    )?;
    if let Some((project, text)) = private {
        db.execute(
            "INSERT INTO history_details(seq,project,document) VALUES(?,?,?)",
            params![seq, project, text],
        )?;
    }
    Ok(())
}

#[cfg(unix)]
fn refusal(db: &Connection, event: &Entry, code: Option<&'static str>) -> Result<()> {
    let tx = immediate(db)?;
    let full: bool = tx.query_row(
        "SELECT count(*)>=10 FROM history_entries WHERE action=? AND at>unixepoch()-86400
        AND decision IN ('refused','failed') AND reason!='effect-result'",
        [event.action],
        |r| r.get(0),
    )?;
    if full {
        tx.execute(
            "INSERT INTO history_refusals VALUES(?,1,unixepoch())
            ON CONFLICT(action) DO UPDATE SET count=count+1",
            [event.action],
        )?;
    } else {
        let mut failed = event.clone();
        failed.decision = if code.is_some() { "refused" } else { "failed" };
        failed.reason = code.unwrap_or("command-error");
        append(&tx, &failed)?;
    }
    tx.commit()
}

#[cfg(unix)]
pub(crate) fn effect<T, E: From<rusqlite::Error>>(
    db: &Connection,
    event: &Entry,
    work: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    begin(db, event)?;
    let result = work();
    let recorded = finish(db, event, result.is_ok(), None);
    preserve(result, recorded)
}

#[cfg(unix)]
fn begin(db: &Connection, event: &Entry) -> Result<()> {
    if !db.is_autocommit() {
        return Err(history_error(
            "cannot start an external action before the history transaction commits",
        ));
    }
    append(db, &event.clone().decision("started"))
}

#[cfg(unix)]
fn finish(db: &Connection, event: &Entry, success: bool, details: Option<Value>) -> Result<()> {
    let mut outcome = event
        .clone()
        .decision(if success { "succeeded" } else { "failed" });
    outcome.reason = "effect-result";
    outcome.data = details;
    append(db, &outcome)
}

#[cfg(unix)]
fn preserve<T, E: From<F>, F: std::fmt::Display>(
    result: Result<T, E>,
    recorded: Result<(), F>,
) -> Result<T, E> {
    if let Err(error) = recorded {
        if result.is_ok() {
            return Err(error.into());
        }
        crate::commands::diagnostic(format!("warning: could not record action result: {error}"));
    }
    result
}
