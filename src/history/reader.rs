use std::{collections::BTreeMap, io::Write, path::Path};

use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use super::{Row, ZERO, digest, is_hash};

fn read(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("BEGIN")?;
    ensure!(
        crate::store::schema_version(&db)? >= crate::store::HISTORY_VERSION,
        "this database predates protected history. Open it with a writing command to upgrade"
    );
    Ok(db)
}

fn reference(text: &str) -> Option<(i64, &str)> {
    let (number, hash) = text.split_once(':')?;
    let seq = number.parse::<i64>().ok()?;
    (seq > 0 && !number.starts_with(['+', '0']) && is_hash(hash)).then_some((seq, hash))
}

#[cfg(unix)]
pub(crate) fn same_comment(a: &str, b: &str) -> bool {
    fn strip(line: &str) -> &str {
        let line = line.trim();
        if let Some((body, suffix)) = line.rsplit_once(" History ")
            && suffix.strip_suffix('.').and_then(reference).is_some()
        {
            return body;
        }
        line
    }
    strip(a) == strip(b)
}

impl Row {
    fn start(&self) -> bool {
        self.seq == 1
            && self.previous == ZERO
            && self.actor == "factory"
            && self.action == "history-started"
            && self.target == "factory"
            && self.decision == "recorded"
            && matches!(
                self.reason.as_str(),
                "new-database" | "earlier-actions-not-covered"
            )
            && self.policy.is_none()
            && self.details.is_none()
    }

    pub(super) fn valid(&self) -> bool {
        let code = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_lowercase() || c == b'-' || c.is_ascii_digit())
        };
        (self.seq != 1 || self.start())
            && matches!(self.actor.as_str(), "factory" | "operator")
            && matches!(
                self.decision.as_str(),
                "recorded"
                    | "started"
                    | "succeeded"
                    | "failed"
                    | "approved"
                    | "accepted"
                    | "rejected"
                    | "refused"
            )
            && code(&self.action)
            && code(&self.reason)
            && self
                .target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b":@._-".contains(&b))
            && self.policy.as_deref().is_none_or(is_hash)
            && self.details.as_deref().is_none_or(is_hash)
            && self.hash == self.digest()
    }

    fn private_status(
        &self,
        db: &Connection,
        record: &rusqlite::Row<'_>,
    ) -> Result<Option<&'static str>> {
        let present: bool = record.get(11)?;
        let document: Option<String> = record.get(12)?;
        let removal: Option<i64> = record.get(13)?;
        let covered: bool = record.get(14)?;
        let Some(expected) = &self.details else {
            return Ok(present.then_some("unexpected details"));
        };
        if self.action == "details-removed" {
            let list: String = db.query_row(
                "SELECT json_group_array(seq) FROM
                (SELECT seq FROM history_details WHERE removed_by=? ORDER BY seq)",
                [self.seq],
                |r| r.get(0),
            )?;
            return Ok((present || list == "[]" || digest(&list) != *expected)
                .then_some("removal list changed"));
        }
        if let Some(text) = document {
            let project: Option<String> = record.get(15)?;
            let fields: Value = serde_json::from_str(&text).unwrap_or_default();
            return Ok((removal.is_some()
                || digest(&text) != *expected
                || fields["project"] != json!(project))
            .then_some("details changed"));
        }
        Ok((!covered || removal.is_none_or(|id| id <= self.seq)).then_some("details missing"))
    }
}

/// Stream public fields as JSON lines.
///
/// # Errors
/// Returns an error for a missing history, invalid link or failed output.
pub fn export(path: &Path, mut out: impl Write) -> Result<()> {
    let db = read(path)?;
    let mut query = db.prepare("SELECT * FROM history_entries ORDER BY seq")?;
    let mut previous = ZERO.to_owned();
    let mut seq = 1;
    for item in query.query_map([], Row::read)? {
        let row = item?;
        ensure!(
            row.seq == seq && row.previous == previous && row.valid(),
            "invalid history at {seq}"
        );
        serde_json::to_writer(&mut out, &row)?;
        writeln!(out)?;
        previous = row.hash;
        seq += 1;
    }
    ensure!(seq > 1, "missing history start");
    Ok(())
}

#[derive(Default)]
struct Inspection {
    count: i64,
    newest: Value,
    wrong: Option<Value>,
    removed: i64,
    pending: BTreeMap<(String, String), Vec<i64>>,
}

impl Inspection {
    fn problem(&mut self, seq: i64, problem: &str) {
        self.wrong
            .get_or_insert_with(|| json!({"seq":seq,"problem":problem}));
    }

    fn track(&mut self, row: &Row) {
        let key = (row.action.clone(), row.target.clone());
        if row.decision == "started" {
            self.pending.entry(key).or_default().push(row.seq);
        } else if row.reason == "effect-result"
            && let Some(stack) = self.pending.get_mut(&key)
        {
            stack.pop();
            if stack.is_empty() {
                self.pending.remove(&key);
            }
        }
    }

    fn scan(&mut self, db: &Connection, refs: &BTreeMap<i64, &str>) -> Result<()> {
        let mut query = db.prepare(
            "SELECT e.*, d.seq IS NOT NULL, d.document, d.removed_by,
            m.action IS 'details-removed', d.project FROM history_entries e
            LEFT JOIN history_details d ON e.seq=d.seq
            LEFT JOIN history_entries m ON d.removed_by=m.seq ORDER BY e.seq",
        )?;
        let mut rows = query.query([])?;
        let mut previous = ZERO.to_owned();
        while let Some(record) = rows.next()? {
            let row = Row::read(record)?;
            self.count += 1;
            if row.seq != self.count {
                self.problem(self.count.min(row.seq), "sequence gap or insertion");
            } else if row.previous != previous {
                self.problem(row.seq, "previous hash changed");
            } else if !row.valid() {
                self.problem(row.seq, "entry changed");
            } else if refs.get(&row.seq).is_some_and(|hash| *hash != row.hash) {
                self.problem(row.seq, "reference mismatch");
            } else if let Some(problem) = row.private_status(db, record)? {
                self.problem(row.seq, problem);
            }
            if record.get::<_, Option<i64>>(13)?.is_some() {
                self.removed += 1;
            }
            if self.wrong.is_none() {
                self.track(&row);
            }
            self.newest = json!({"seq":row.seq,"hash":is_hash(&row.hash).then_some(&row.hash)});
            previous = row.hash;
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn intact(db: &Connection) -> Result<()> {
    let mut report = Inspection::default();
    report.scan(db, &BTreeMap::new())?;
    ensure!(
        report.count > 0 && report.wrong.is_none(),
        "invalid protected history"
    );
    Ok(())
}

/// Verify a single read snapshot against optional external sequence and hash pairs.
///
/// # Errors
/// Returns an error for invalid references or an inaccessible history.
pub fn verify(path: &Path, references: &[String]) -> Result<Value> {
    let mut refs = BTreeMap::new();
    for text in references {
        let (seq, hash) = reference(text).ok_or_else(|| anyhow::anyhow!("expected SEQ:HASH"))?;
        ensure!(
            refs.insert(seq, hash).is_none_or(|value| value == hash),
            "conflicting references for {seq}"
        );
    }
    let db = read(path)?;
    let mut report = Inspection::default();
    report.scan(&db, &refs)?;
    let state = if report.wrong.is_some() {
        "changed"
    } else if refs.keys().any(|seq| *seq > report.count) {
        report.problem(report.count + 1, "end missing");
        "cut"
    } else if report.count == 0 {
        report.problem(1, "missing history start");
        "changed"
    } else {
        "intact"
    };
    let mut unfinished = Vec::new();
    for ((action, target), stack) in report.pending {
        for seq in stack {
            unfinished.push(
                json!({"action":action,"target":target,"seq":seq,"problem":"result unknown"}),
            );
        }
    }
    let mut query =
        db.prepare("SELECT action,count,since FROM history_refusals ORDER BY action")?;
    let counts = query
        .query_map([], |r| {
            Ok(json!({
                "action":r.get::<_,String>(0)?,
                "count":r.get::<_,i64>(1)?,
                "since":r.get::<_,i64>(2)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"state":state,"entries":report.count,"newest":report.newest,"first_wrong":report.wrong,
        "unfinished":unfinished,"unwritten_refusals":counts,"removed_details":report.removed,
        "not_detected":"Without an outside reference a cut end or rebuilt chain can go undetected. References cover only their prefix."}),
    )
}
