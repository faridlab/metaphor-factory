//! Local patterns in recorded reviews. A match describes wording, not causation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::num::NonZeroU32;

use anyhow::{Context, Result, ensure};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::dit::Tracker;
use crate::run::TaskRef;
use crate::secret_scan::Scanner;
use crate::store::{FINDINGS_VERSION, Store, schema_version};

const MIN_CASES: usize = 3;
const MIN_RUNS: usize = 3;

#[derive(Serialize)]
pub struct Group {
    pub id: String,
    pub tracker: String,
    pub category: String,
    pub severity: String,
    pub cause: String,
    pub cases: usize,
    pub suggestion: Suggestion,
    pub evidence: Vec<Evidence>,
    pub last_seen: String,
    pub rule: Option<Comparison>,
    pub proposal: Option<String>,
}

#[derive(Serialize)]
pub struct Evidence {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<String>,
    pub issue: u32,
    pub issue_ref: Option<String>,
    pub run: i64,
    pub attempt: i64,
    pub finding: String,
    pub date: String,
}

impl std::fmt::Display for Evidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.issue)?;
        for fingerprint in &self.faults {
            write!(f, " · fault {fingerprint}")?;
        }
        if let Some(reference) = &self.issue_ref {
            write!(f, " [[{reference}]]")?;
        }
        write!(
            f,
            " · run {} · attempt {} · finding {} · {}",
            self.run, self.attempt, self.finding, self.date
        )
    }
}

#[derive(Serialize)]
pub struct Comparison {
    pub introduced: String,
    pub before: Period,
    pub after: Period,
    pub warning: Option<&'static str>,
}

#[derive(Serialize)]
pub struct Period {
    pub cases: usize,
    pub reviewed_runs: usize,
}

#[derive(Serialize)]
pub struct Suggestion {
    pub kind: &'static str,
    pub text: &'static str,
}

fn suggestion(category: &str) -> Suggestion {
    let (kind, text) = match category {
        "correctness" | "test" | "testing" | "security" | "style" | "weakened-check" => (
            "automatic check",
            "Add a regression check for the repeated finding.",
        ),
        "documentation" | "acceptance_criterion" | "implementation_claim" => (
            "template",
            "Add a prompt for supporting evidence to the task template.",
        ),
        _ => (
            "rule line",
            "Ask reviewers to check this pattern in one line of the project rules.",
        ),
    };
    Suggestion { kind, text }
}

// Within one tracker require the exact category, severity and ordered title
// words. Drop paths, numbers, quoted code and identifier-like tokens (internal
// capitals, underscores or other code punctuation). Keep acronyms such as TLS,
// contractions, hyphenated words and word order. Skip comparisons and titles with fewer than
// two words other than articles and common prepositions. Never fuzzy-match.
fn normalized_cause(title: &str) -> Option<String> {
    let mut words = Vec::new();
    let mut code = false;
    for token in crate::review::identity_summary(title).split_whitespace() {
        let quoted = code || token.contains('`');
        if !token.matches('`').count().is_multiple_of(2) {
            code = !code;
        }
        if quoted {
            continue;
        }
        if token.contains(['=', '<', '>']) {
            return None;
        }
        let word = token
            .trim_end_matches(['.', ',', ':', ';', '!', '?'])
            .trim_matches(['(', ')', '[', ']', '"']);
        let acronym = word.len() > 1 && word.bytes().all(|byte| byte.is_ascii_uppercase());
        if !token.contains("()")
            && word
                .split(['-', '\'', '’'])
                .all(|part| !part.is_empty() && part.chars().all(char::is_alphabetic))
            && (acronym || !word.chars().skip(1).any(char::is_uppercase))
        {
            words.push(word.to_lowercase());
        }
    }
    let meaningful = words
        .iter()
        .filter(|word| {
            !matches!(
                word.as_str(),
                "a" | "an" | "the" | "in" | "at" | "on" | "of" | "to" | "for" | "from" | "with"
            )
        })
        .count();
    (meaningful >= 2 && !code).then(|| words.join(" "))
}

#[derive(Default)]
struct Matches {
    issues: BTreeSet<u32>,
    identities: BTreeSet<String>,
    evidence: Vec<Evidence>,
    last_seen: String,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    tracker: String,
    category: String,
    severity: String,
    cause: String,
}

impl Key {
    fn id(&self) -> Result<String> {
        let mut id = String::new();
        let parts = [&self.tracker, &self.category, &self.severity, &self.cause];
        for byte in Sha256::digest(serde_json::to_vec(&parts)?) {
            write!(id, "{byte:02x}")?;
        }
        Ok(id)
    }
}

#[derive(Default)]
struct History {
    summaries: Vec<FindingSummary>,
    groups: BTreeMap<Key, Matches>,
    reviews: BTreeMap<String, BTreeSet<(String, i64)>>,
    findings_left_out: usize,
}

#[derive(Serialize)]
pub struct Report {
    pub groups: Vec<Group>,
    pub findings_left_out: usize,
}

pub struct FindingSummary {
    pub status: String,
    pub id: String,
    pub severity: String,
    pub title: String,
}

fn invalid_finding(
    tracker: &str,
    issue: NonZeroU32,
    category: &str,
    title: &str,
    finding: &str,
) -> bool {
    TaskRef::new(tracker.to_owned(), issue).is_err()
        || category.len() > 96
        || category.chars().any(char::is_control)
        || finding.is_empty()
        || finding.len() > 96
        || !finding
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || [tracker, category, title, finding]
            .into_iter()
            .any(|field| Scanner::default().check("review finding", field).is_err())
}

fn history(db: &Connection, version: u32, attempt: Option<i64>) -> Result<History> {
    let mut history = History::default();
    if version < 7 {
        return Ok(history);
    }
    // A later review replaces the run's receipt but leaves earlier findings.
    // Count clean receipts too, and exclude attempts with no recorded review.
    let rejected = if version >= 9 {
        "OR EXISTS (SELECT 1 FROM finding_decisions d WHERE d.attempt_id=a.id
          AND d.finding_id=f.id AND d.disposition='rejected')"
    } else {
        ""
    };
    let mut query = db.prepare(&format!(
        "SELECT r.tracker, r.issue, r.id, a.id, date(coalesce(a.finished_at,a.started_at)) AS day,
                coalesce(c.issue_id,q.issue_id), f.id, f.category, f.severity, f.summary,
                f.status='rejected' {rejected}, f.status
         FROM attempts a JOIN runs r ON r.id=a.run_id
         LEFT JOIN run_coordination c ON c.run_id=r.id
         LEFT JOIN queue_entries q ON q.run_id=r.id
         LEFT JOIN review_findings f ON f.attempt_id=a.id
         LEFT JOIN reviews v ON v.attempt_id=a.id
         WHERE (?1 IS NULL OR a.id=?1) AND a.role='review' AND a.status='completed' AND (v.run_id IS NOT NULL OR f.id IS NOT NULL)
         ORDER BY day, r.id, a.id, f.id"
    ))?;
    let mut rows = query.query([attempt])?;
    while let Some(row) = rows.next()? {
        let tracker: String = row.get(0)?;
        let run = row.get(2)?;
        let date: Option<String> = row.get(4)?;
        if let Some(date) = &date {
            history
                .reviews
                .entry(tracker.clone())
                .or_default()
                .insert((date.clone(), run));
        }
        if matches!(row.get_ref(6)?, ValueRef::Null) || row.get::<_, bool>(10)? {
            continue;
        }
        let (Some(date), Ok(issue), Ok(finding), Ok(category), Ok(severity), Ok(title)) = (
            date,
            row.get::<_, NonZeroU32>(1),
            row.get::<_, String>(6),
            row.get::<_, String>(7),
            row.get::<_, String>(8),
            row.get::<_, String>(9),
        ) else {
            history.findings_left_out += 1;
            continue;
        };
        if invalid_finding(&tracker, issue, &category, &title, &finding) {
            history.findings_left_out += 1;
            continue;
        }
        if attempt.is_some() {
            history.summaries.push(FindingSummary {
                status: row.get(11)?,
                id: finding,
                severity,
                title,
            });
            continue;
        }
        let Some(cause) = normalized_cause(&title) else {
            continue;
        };
        let key = Key {
            tracker,
            category,
            severity,
            cause,
        };
        let matches = history.groups.entry(key).or_default();
        matches.last_seen.clone_from(&date);
        // Count the first occurrence only. A later repeat still resets inactivity.
        let first_number = matches.issues.insert(issue.get());
        let identity: Option<String> = row.get(5)?;
        let issue_ref = identity.as_deref().and_then(crate::dit::short_reference);
        let first_identity = identity.is_none_or(|id| matches.identities.insert(id));
        if first_number && first_identity {
            matches.evidence.push(Evidence {
                faults: crate::faults::run_links(db, version, run)?
                    .into_iter()
                    .map(|link| link.fingerprint)
                    .collect(),
                issue: issue.get(),
                issue_ref,
                run,
                attempt: row.get(3)?,
                finding,
                date,
            });
        }
    }
    Ok(history)
}

fn compare(
    introduced: String,
    evidence: &[Evidence],
    reviews: &BTreeSet<(String, i64)>,
) -> Comparison {
    let period = |before: bool| Period {
        cases: evidence
            .iter()
            .filter(|item| (item.date < introduced) == before)
            .count(),
        reviewed_runs: reviews
            .iter()
            .filter(|(day, _)| (day < &introduced) == before)
            .map(|(_, run)| run)
            .collect::<BTreeSet<_>>()
            .len(),
    };
    let before = period(true);
    let after = period(false);
    let warning = (before.reviewed_runs < MIN_RUNS || after.reviewed_runs < MIN_RUNS)
        .then_some("too few runs to compare");
    Comparison {
        introduced,
        before,
        after,
        warning,
    }
}

impl Store {
    /// Read the non-rejected findings that pass the history secret and field checks.
    ///
    /// # Errors
    /// Returns an error if the review cannot be read.
    pub fn review_summaries(&self, attempt: i64) -> Result<Vec<FindingSummary>> {
        Ok(history(
            &self.connection,
            schema_version(&self.connection)?,
            Some(attempt),
        )?
        .summaries)
    }

    /// Read repeated groups or, with a window, recorded rules with no recent match.
    /// # Errors
    /// Returns an error for unreadable history or an invalid window.
    pub fn repeated_findings(&self, inactive_days: Option<NonZeroU32>) -> Result<Report> {
        let db = self.connection.unchecked_transaction()?;
        let version = schema_version(&db)?;
        let history = history(&db, version, None)?;
        let cutoff = inactive_days
            .map(|days| {
                db.query_row("SELECT date('now', ?1)", [format!("-{days} days")], |row| {
                    row.get::<_, String>(0)
                })
            })
            .transpose()?;
        let mut groups = Vec::new();
        for (key, matches) in history.groups {
            if cutoff.is_none() && matches.evidence.len() < MIN_CASES {
                continue;
            }
            let id = key.id()?;
            let (introduced, proposal): (Option<String>, Option<String>) =
                if version >= FINDINGS_VERSION {
                    db.query_row(
                        "SELECT (SELECT introduced FROM finding_rules WHERE group_id=?1),
                    (SELECT issue FROM finding_proposals WHERE group_id=?1)",
                        [&id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?
                } else {
                    (None, None)
                };
            if let Some(start) = &cutoff
                && (introduced.as_ref().is_none_or(|date| date > start)
                    || &matches.last_seen >= start)
            {
                continue;
            }
            let rule = introduced
                .map(|date| compare(date, &matches.evidence, &history.reviews[&key.tracker]));
            groups.push(Group {
                id,
                tracker: key.tracker,
                suggestion: if cutoff.is_some() {
                    Suggestion {
                        kind: "rule review",
                        text: "Review this rule for possible removal. Absence of matches does not establish its effect.",
                    }
                } else {
                    suggestion(&key.category)
                },
                category: key.category,
                severity: key.severity,
                cause: key.cause,
                cases: matches.evidence.len(),
                evidence: matches.evidence,
                last_seen: matches.last_seen,
                rule,
                proposal,
            });
        }
        Ok(Report {
            groups,
            findings_left_out: history.findings_left_out,
        })
    }

    fn repeated_group(&self, id: &str) -> Result<Group> {
        self.repeated_findings(None)?
            .groups
            .into_iter()
            .find(|group| group.id == id)
            .context("unknown repeated finding group")
    }

    /// Record when an owner introduced a rule, without changing the rule itself.
    /// # Errors
    /// Returns an error for an unknown group, invalid date or conflicting record.
    pub fn record_rule(&self, id: &str, date: &str) -> Result<()> {
        self.repeated_group(id)?;
        let valid: bool = self.connection.query_row(
            "SELECT coalesce(date(?1, '+0 days')=?1 AND ?1<=date('now'),0)",
            [date],
            |row| row.get(0),
        )?;
        ensure!(
            valid,
            "expected a valid UTC date through today (YYYY-MM-DD)"
        );
        let changed = self.connection.execute(
            "INSERT INTO finding_rules(group_id,introduced) VALUES (?1,?2)
             ON CONFLICT(group_id) DO UPDATE SET introduced=excluded.introduced
             WHERE introduced=excluded.introduced",
            params![id, date],
        )?;
        ensure!(changed == 1, "rule already recorded with another date");
        Ok(())
    }

    /// Preview a bounded suggestion or explicitly publish it to the group's tracker.
    /// # Errors
    /// Returns an error for missing or unsafe evidence, or a failed publication.
    pub fn propose_finding(&self, id: &str, create: bool) -> Result<String> {
        let group = self.repeated_group(id)?;
        let marker = format!("factoryfinding{id}");
        let title = format!(
            "Prevent a repeated finding about {}",
            group.cause.chars().take(100).collect::<String>()
        );
        let mut body = format!(
            "{marker}\n\n{} · {} · {} distinct issues in {}\nRepeated wording  {}\nSuggestion ({})  {}\n\nEvidence\n",
            group.category,
            group.severity,
            group.cases,
            group.tracker,
            &group.cause[..group.cause.floor_char_boundary(320)],
            group.suggestion.kind,
            group.suggestion.text
        );
        for item in &group.evidence {
            let line = format!("- {item}\n");
            if body.len() + line.len() > 3200 {
                break;
            }
            body.push_str(&line);
        }
        writeln!(
            body,
            "\nSee `metaphor-factory findings repeated` for the full group. Inspect each run with `metaphor-factory console show <run> --findings`."
        )?;
        self.proposal(&group.tracker, id, &title, &body, create)
    }

    /// Preview or explicitly create a backlog issue for each unstable test.
    ///
    /// # Errors
    /// Returns an error for missing evidence or an unavailable tracker.
    pub fn propose_unreliable(
        &self,
        run: crate::run::RunId,
        create: bool,
    ) -> anyhow::Result<String> {
        use crate::workflow::digest;

        let task = self.run(run)?.task;
        let tracker = task.tracker();
        let mut proposals = Vec::new();
        let mut query = self.connection.prepare(
            "SELECT DISTINCT gate, test.value FROM gate_decisions, json_each(tests) test
             WHERE run_id=?1 AND tests IS NOT NULL ORDER BY gate,test.value",
        )?;
        let cases = query
            .query_map([run.get()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        anyhow::ensure!(!cases.is_empty(), "no unreliable tests recorded");
        for (gate, test) in cases {
            let id = digest(&serde_json::to_vec(&("unreliable", tracker, &gate, &test))?);
            let marker = format!("factoryfinding{id}");
            let title = format!(
                "Investigate unreliable gate {}",
                gate.chars().take(100).collect::<String>()
            );
            let body = format!(
                "{marker}\n\nGate {gate} gave different results on the same revision. Test {test}. Inspect both receipts with `metaphor-factory console show {}`.",
                run.get()
            );
            proposals.push(self.proposal(tracker, &id, &title, &body, create)?);
        }
        Ok(proposals.join("\n\n"))
    }

    fn proposal(
        &self,
        tracker: &str,
        id: &str,
        title: &str,
        body: &str,
        create: bool,
    ) -> Result<String> {
        use rusqlite::OptionalExtension;
        Scanner::default().check("DIT proposal title", title)?;
        Scanner::default().check("DIT proposal body", body)?;
        if !create {
            return Ok(format!("{tracker} · backlog\n{title}\n\n{body}"));
        }
        let saved: Option<String> = self
            .connection
            .query_row(
                "SELECT issue FROM finding_proposals WHERE group_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        let issue = if let Some(issue) = saved {
            issue
        } else {
            let _scope = crate::safety::for_store(self)?;
            self.check_schedule()?;
            let marker = format!("factoryfinding{id}");
            let issue = Tracker::Registered(tracker).propose(self, &marker, title, body)?;
            self.connection.execute(
                "INSERT OR IGNORE INTO finding_proposals(group_id,issue) VALUES (?1,?2)",
                params![id, issue],
            )?;
            self.check_schedule()?;
            issue
        };
        Ok(format!("Proposal {tracker} {issue}"))
    }
}
