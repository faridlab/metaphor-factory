mod closed;

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;

use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::run::RunId;
use crate::secret_scan::Scanner;
use crate::store::{Store, StoreError};

// Add agent questions here when there is a durable question and resolution.
// The queue's manual "question" hold has no agent question attached to it.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Report,
    Approval,
    Plan,
    Question,
    Held,
    Limit,
    Stop,
    Integration,
    Queue,
    WatchStopped(bool),
    Blind(bool),
    Incident(bool),
    IncidentClosed(bool),
    Proposed(bool),
    Stopped(bool),
    Hotfix(bool, &'static str),
}

impl Kind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Report => "report_ready",
            Self::Approval => "approval",
            Self::Plan => "plan_approval",
            Self::Question => "question",
            Self::Held => "run_held",
            Self::Limit => "provider_limit",
            Self::Stop => "emergency_stop",
            Self::Integration => "integration_failed",
            Self::Queue => "queue_failed",
            Self::WatchStopped(_) => "watch_stopped",
            Self::Blind(_) => "watch_blind",
            Self::Incident(_) => "incident",
            Self::IncidentClosed(_) => "incident_closed",
            Self::Proposed(_) => "recovery_proposed",
            Self::Stopped(_) => "recovery_stopped",
            Self::Hotfix(_, kind) => kind,
        }
    }

    pub(super) fn urgent(self) -> bool {
        matches!(
            self,
            Self::Stop
                | Self::WatchStopped(true)
                | Self::Blind(true)
                | Self::Incident(true)
                | Self::IncidentClosed(true)
                | Self::Proposed(true)
                | Self::Stopped(true)
                | Self::Hotfix(true, _)
        )
    }

    pub(crate) fn sentence(self) -> &'static str {
        match self {
            Self::Report => "Local report ready.",
            Self::Approval => "Approval needed.",
            Self::Plan => "Plan approval needed.",
            Self::Question => "Answer needed.",
            Self::Held => "Run held.",
            Self::Limit => "Provider limit reached.",
            Self::Stop => "Emergency stop.",
            Self::Integration => "Integration failed.",
            Self::Queue => "Queue finished with failures.",
            Self::WatchStopped(_) => "Watcher stopped.",
            Self::Blind(_) => "Watcher is blind.",
            Self::Incident(_) => "Incident open.",
            Self::IncidentClosed(_) => "Healthy again",
            Self::Proposed(_) => "Recovery step waits for approval.",
            Self::Stopped(_) => "Recovery stopped. A person is needed.",
            Self::Hotfix(_, "hotfix_approval") => "Production hotfix needs Touch ID.",
            Self::Hotfix(_, "hotfix_main") => "Production hotfix needs confirmation in main.",
            Self::Hotfix(..) => "Hotfix needs a person.",
        }
    }
}

pub(super) struct Fact {
    pub kind: Kind,
    pub run: i64,
    pub text: String,
}

type Facts = BTreeMap<String, Fact>;

fn project(name: &str) -> String {
    let leaf = name.rsplit('/').next().unwrap_or_default();
    let clean: String = leaf.chars().filter(|c| !c.is_control()).collect();
    if clean.is_empty()
        || clean == ".."
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c))
        || Scanner::default().check("project", &clean).is_err()
    {
        return "project".into();
    }
    clean.chars().take(48).collect()
}

// Only the identity of an open failure survives. No error, branch or receipt is copied.
fn outcome(db: &Connection, operation: &str, run: i64, success: bool) -> rusqlite::Result<()> {
    let sql = if success {
        "DELETE FROM operation_failures WHERE operation=?1 AND run_id=?2"
    } else {
        "INSERT INTO operation_failures(operation,run_id)
         SELECT ?1,?2 WHERE ?2=0 OR EXISTS(SELECT 1 FROM runs WHERE id=?2)
         ON CONFLICT(operation,run_id) DO NOTHING"
    };
    db.execute(sql, (operation, run))?;
    Ok(())
}

impl Store {
    /// Remember an unsuccessful delivery until a successful retry.
    ///
    /// # Errors
    /// Returns an error if the outcome cannot be saved.
    pub fn record_integration_result(&self, id: RunId, success: bool) -> rusqlite::Result<()> {
        outcome(&self.connection, "integration", id.get(), success)
    }

    /// Save the outcomes together at the end of a queue pass.
    ///
    /// # Errors
    /// Returns an error if the outcomes cannot be saved.
    pub fn record_queue_result(
        &self,
        results: &[(RunId, bool)],
        intake: Option<bool>,
    ) -> rusqlite::Result<()> {
        if results.is_empty() && intake.is_none() {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        for &(id, success) in results {
            outcome(&tx, "queue", id.get(), success)?;
        }
        if let Some(success) = intake {
            outcome(&tx, "queue", 0, success)?;
        }
        tx.commit()
    }

    pub(super) fn facts(&self, now: i64) -> anyhow::Result<Facts> {
        let mut facts = Facts::new();
        let state = self.state_dir()?;
        if crate::safety::reason(state).is_some() {
            let generation = state
                .join(crate::safety::FLAG)
                .symlink_metadata()
                .map_or_else(
                    |_| "unknown".into(),
                    |m| format!("{}-{}-{}", m.ino(), m.ctime(), m.ctime_nsec()),
                );
            global(&mut facts, Kind::Stop, &generation);
        }
        let db = &self.connection;
        let grouped = provider_limits(db, &mut facts)?;
        let mut query = db.prepare(
            "SELECT r.id, r.issue,
                CASE WHEN approved.run_id IS NOT NULL THEN 'approved'
                     WHEN r.status='registered' AND v.attempt_id IS NOT NULL
                          AND NOT EXISTS (SELECT 1 FROM attempt_events e
                            WHERE e.attempt_id=v.attempt_id AND e.name IN ('round_reviewed','ci_required'))
                     THEN CASE WHEN coalesce(v.blocking_findings,v.findings)=0
                          THEN 'awaiting_approval' ELSE 'changes_required' END
                     ELSE r.status END,
                COALESCE(c.project, CASE WHEN json_valid(q.request) THEN
                    json_extract(q.request,'$.spec.target.project') END, ''),
                COALESCE(c.workspace, CASE WHEN json_valid(q.request) THEN
                    json_extract(q.request,'$.spec.target.workspace') END, ''),
                q.hold_reason, p.attempt_id, l.run_id IS NOT NULL,
                COALESCE(c.waiting_since, ''), c.conflict_at, i.id, f.id,
                COALESCE((SELECT max(e.id) FROM attempt_events e
                    WHERE e.attempt_id=v.attempt_id AND e.name='approval_requested'),v.attempt_id,0),
                COALESCE(a.id,0)
             FROM runs r
             LEFT JOIN attempts a ON a.id=(SELECT max(id) FROM attempts WHERE run_id=r.id)
             LEFT JOIN approvals approved ON approved.run_id=r.id AND approved.attempt_id=a.id
             LEFT JOIN run_controls c ON c.run_id=r.id
             LEFT JOIN queue_entries q ON q.run_id=r.id
             LEFT JOIN reviews v ON v.run_id=r.id AND v.attempt_id=a.id
             LEFT JOIN technical_plans p ON p.run_id=r.id AND p.decision='pending'
             LEFT JOIN limit_holds l ON l.run_id=r.id AND l.released=0
             LEFT JOIN operation_failures i ON i.run_id=r.id AND i.operation='integration'
             LEFT JOIN operation_failures f ON f.run_id=r.id AND f.operation='queue'
             WHERE r.status IN ('awaiting_approval','changes_required','gate_held','tracker_held','interrupted','not_reproduced','needs_input','report_ready')
                OR (r.status='registered' AND (q.hold_reason IS NOT NULL OR v.attempt_id IS NOT NULL))
                OR c.conflict_at IS NOT NULL OR i.id IS NOT NULL OR f.id IS NOT NULL")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id = RunId::new(row.get(0)?)?;
            match self.ensure_current(id) {
                Err(StoreError::Superseded(_)) => continue,
                result => result?,
            }
            if row.get_ref(2)?.as_str().ok() == Some("report_ready") {
                if let Some(summary) = self.report_summary(id)? {
                    report_fact(&mut facts, id.get(), &summary);
                }
            } else {
                if let Some(root)=self.hotfix_root(id)?
                    && db.query_row("SELECT cancelled IS NOT NULL OR completed IS NOT NULL FROM hotfixes WHERE run=?1",
                        [root],|r|r.get::<_,bool>(0))? {
                    continue;
                }
                add_run(&mut facts, row, id.get(), grouped.contains(&id.get()))?;
            }
        }
        let intake: Option<i64> = db.query_row(
            "SELECT max(id) FROM operation_failures WHERE operation='queue' AND run_id=0",
            [],
            |row| row.get(0),
        )?;
        if let Some(id) = intake {
            global(&mut facts, Kind::Queue, &id.to_string());
        }
        watch(db, &mut facts, now)?;
        closed::collect(db, &mut facts, now)?;
        recovery(db, &mut facts)?;
        if crate::store::schema_version(db)? >= crate::store::HOTFIX_VERSION {
            hotfix(db, &mut facts)?;
        }
        Ok(facts)
    }
}

fn report_fact(facts: &mut Facts, run: i64, summary: &serde_json::Value) {
    let text = if summary["kind"] == "security" {
        let count = summary["open_high"].as_u64().unwrap_or_default();
        if count == 0 {
            return;
        }
        let noun = if count == 1 { "finding" } else { "findings" };
        format!("{count} high-severity {noun} pending.")
    } else if summary["decision"].is_null() {
        format!(
            "{} metaphor-factory run report show {run}",
            Kind::Report.sentence()
        )
    } else {
        return;
    };
    facts.insert(
        format!("report_ready:{run}"),
        Fact {
            kind: Kind::Report,
            run,
            text,
        },
    );
}

fn global(facts: &mut Facts, kind: Kind, generation: &str) {
    facts.insert(
        format!("{}:{generation}", kind.name()),
        Fact {
            kind,
            run: 0,
            text: format!("{} metaphor-factory queue status", kind.sentence()),
        },
    );
}

fn provider_limits(
    db: &Connection,
    facts: &mut Facts,
) -> rusqlite::Result<std::collections::BTreeSet<i64>> {
    let mut grouped = std::collections::BTreeSet::new();
    if crate::store::schema_version(db)? >= crate::store::WAIT_VERSION {
        let mut query = db.prepare(
            "SELECT w.provider,w.since,l.run_id FROM provider_waits w
             LEFT JOIN limit_waits l USING(provider) WHERE ended_at IS NULL",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let provider: String = row.get(0)?;
            let since: i64 = row.get(1)?;
            let account = match provider.as_str() {
                "codex" => "Codex",
                "claude" => "Claude",
                "generic" => "Generic provider",
                _ => "Provider",
            };
            facts.entry(format!("provider_limit:{provider}:{since}")).or_insert_with(|| Fact {
                kind: Kind::Limit,
                run: 0,
                text: format!("{account} rate limited since Unix time {since}. metaphor-factory queue status"),
            });
            if let Some(id) = row.get::<_, Option<i64>>(2)? {
                grouped.insert(id);
            }
        }
    }
    Ok(grouped)
}

fn add_run(
    facts: &mut Facts,
    row: &rusqlite::Row<'_>,
    run: i64,
    grouped: bool,
) -> rusqlite::Result<()> {
    let issue: u32 = row.get(1)?;
    let status: String = row.get(2)?;
    let name = row.get_ref(3)?.as_str().unwrap_or_default();
    let workspace = row.get_ref(4)?.as_str().unwrap_or_default();
    let name = project(if name == "." { workspace } else { name });
    let mut add = |kind: Kind, source: String| {
        facts.insert(
            format!("{}:{run}:{source}", kind.name()),
            Fact {
                kind,
                run,
                text: format!(
                    "{name} #{issue} {} metaphor-factory run audit {run}",
                    kind.sentence()
                ),
            },
        );
    };
    let hold: Option<String> = row.get(5)?;
    let plan: Option<i64> = row.get(6)?;
    let waiting: String = row.get(8)?;
    let attempt: i64 = row.get(13)?;
    match (status.as_str(), plan, hold.as_deref()) {
        ("awaiting_approval", _, _) => add(Kind::Approval, row.get::<_, i64>(12)?.to_string()),
        ("needs_input", _, _) => add(Kind::Question, attempt.to_string()),
        ("gate_held", Some(id), _) => add(Kind::Plan, id.to_string()),
        ("gate_held", _, _) if grouped && row.get::<_, bool>(7)? => (),
        ("registered", _, Some("rate_limited")) if grouped => (),
        ("gate_held", _, _) if row.get::<_, bool>(7)? => {
            add(Kind::Limit, format!("{attempt}:{waiting}"));
        }
        ("registered", _, Some("rate_limited")) => add(Kind::Limit, attempt.to_string()),
        (
            "gate_held" | "tracker_held" | "interrupted" | "changes_required" | "not_reproduced",
            _,
            _,
        )
        | ("registered", _, Some(_)) => add(Kind::Held, format!("{status}:{attempt}:{waiting}")),
        _ => {}
    }
    if let Some(id) = row.get::<_, Option<i64>>(10)? {
        add(Kind::Integration, id.to_string());
    } else if let Some(time) = row.get::<_, Option<String>>(9)? {
        add(Kind::Integration, time);
    }
    if let Some(id) = row.get::<_, Option<i64>>(11)?
        && !matches!(
            status.as_str(),
            "approved" | "cancelled" | "recovered" | "awaiting_approval" | "report_ready"
        )
    {
        add(Kind::Queue, id.to_string());
    }
    Ok(())
}

pub(crate) fn heartbeat(db: &Connection, now: i64) -> rusqlite::Result<Option<(i64, bool)>> {
    use rusqlite::OptionalExtension;
    db.query_row(
        "SELECT beat,?1>beat+stale_after FROM watcher WHERE off_at IS NULL",
        [now],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

fn watch(db: &Connection, facts: &mut Facts, now: i64) -> rusqlite::Result<()> {
    let Some((beat, stopped)) = heartbeat(db, now)? else {
        return Ok(());
    };
    let mut production = false;
    let mut targets = db
        .prepare("SELECT name,production,json_extract(state,'$.blind_since') FROM watch_targets")?;
    let mut rows = targets.query([])?;
    while let Some(row) = rows.next()? {
        let urgent: bool = row.get(1)?;
        production |= urgent;
        if let Some(since) = row.get::<_, Option<i64>>(2)? {
            let name: String = row.get(0)?;
            let kind = Kind::Blind(urgent);
            facts.insert(
                format!("watch_blind:{name}:{since}"),
                Fact {
                    kind,
                    run: 0,
                    text: format!(
                        "{} {} metaphor-factory watch status",
                        project(&name),
                        kind.sentence()
                    ),
                },
            );
        }
    }
    if stopped {
        let kind = Kind::WatchStopped(production);
        facts.insert(
            format!("watch_stopped:{beat}"),
            Fact {
                kind,
                run: 0,
                text: format!("{} metaphor-factory watch status", kind.sentence()),
            },
        );
    }
    let mut incidents = db.prepare(
        "SELECT id,target,production,json_extract(details,'$.recovered_at') IS NOT NULL
        FROM incidents WHERE closed_at IS NULL",
    )?;
    let mut rows = incidents.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let name: String = row.get(1)?;
        let kind = Kind::Incident(row.get(2)?);
        let sentence = if row.get(3)? {
            "Incident settling."
        } else {
            kind.sentence()
        };
        facts.insert(
            format!("incident:{id}"),
            Fact {
                kind,
                run: 0,
                text: format!(
                    "{} {sentence} metaphor-factory watch show {id}",
                    project(&name)
                ),
            },
        );
    }
    Ok(())
}

fn recovery(db: &Connection, facts: &mut Facts) -> rusqlite::Result<()> {
    let mut query=db.prepare("SELECT i.id,i.target,i.production OR t.production,r.state='proposed'
        FROM recoveries r JOIN incidents i ON r.incident=i.id JOIN watch_targets t ON t.name=i.target
        WHERE i.closed_at IS NULL AND json_extract(i.details,'$.recovered_at') IS NULL
        AND r.state IN ('proposed','stopped')
        AND NOT EXISTS(SELECT 1 FROM notices WHERE fact='recovery_'||r.state||':'||i.id
            AND closed_at IS NOT NULL AND state IN ('sent','reminded','unknown'))")?;
    let mut rows = query.query([])?;
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let name: String = r.get(1)?;
        let urgent = r.get(2)?;
        let kind = if r.get(3)? {
            Kind::Proposed(urgent)
        } else {
            Kind::Stopped(urgent)
        };
        facts.insert(
            format!("{}:{id}", kind.name()),
            Fact {
                kind,
                run: 0,
                text: format!(
                    "{} {} metaphor-factory recovery show {id}",
                    project(&name),
                    kind.sentence()
                ),
            },
        );
    }
    Ok(())
}

fn hotfix(db: &Connection, facts: &mut Facts) -> rusqlite::Result<()> {
    let mut stmt=db.prepare("SELECT h.incident,h.target,i.production OR coalesce(t.production,0),e.stage,
        coalesce(json_extract(h.main,'$.state'),'waiting')!='included',e.id,(SELECT max(id) FROM hotfix_runs WHERE root=h.run)
        FROM hotfixes h JOIN incidents i ON h.incident=i.id LEFT JOIN watch_targets t ON t.name=h.target
        JOIN hotfix_events e ON e.id=(SELECT max(id) FROM hotfix_events WHERE run=h.run)
        WHERE h.cancelled IS NULL AND h.completed IS NULL")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let urgent: bool = row.get(2)?;
        let name: String = row.get(1)?;
        let run: i64 = row.get(6)?;
        let has_run_notice = facts.values().any(|fact| fact.run == run);
        let kind = Kind::Hotfix(
            urgent,
            match row.get::<_, String>(3)?.as_str() {
                "production-approval" => "hotfix_approval",
                "needs-owner" if has_run_notice => continue,
                "needs-owner" | "ineffective" => "hotfix_owner",
                "restored" | "measuring" if urgent && row.get::<_, bool>(4)? => "hotfix_main",
                _ => continue,
            },
        );
        let key = format!("{}:{id}:{}", kind.name(), row.get::<_, i64>(5)?);
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM notices WHERE fact=?1 AND closed_at IS NOT NULL AND state IN ('sent','reminded','unknown'))",[&key],|r|r.get::<_,bool>(0))?{
            facts.insert(key,Fact{kind,run:0,text:format!("{} {} metaphor-factory hotfix show {id}",project(&name),kind.sentence())});
        }
    }
    Ok(())
}
