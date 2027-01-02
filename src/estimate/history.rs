use super::{BTreeMap, Selection, Target, Value, json};
use crate::store::{CHECKPOINT_VERSION, REPORTS_VERSION, STEPS_VERSION, schema_version};
use rusqlite::Connection;

pub(super) const MINIMUM: usize = 5;

#[derive(Default)]
pub(super) struct History {
    pub runs: BTreeMap<i64, Record>,
}

pub(super) struct Record {
    pub id: i64,
    status: String,
    pub workflow: Option<String>,
    pub pending: bool,
    pub hold: Option<String>,
    report: Option<String>,
    pub project: Option<String>,
    pub calls: Vec<Call>,
    gates: Vec<Interval>,
    open: BTreeMap<(bool, String), i64>,
    broken: bool,
}

pub(super) struct Call {
    pub role: String,
    pub profile: Option<String>,
    pub model: Option<Selection>,
    pub start: Option<i64>,
    end: Option<i64>,
    running: bool,
    timeout: Option<i64>,
    #[cfg(unix)]
    pub tokens: Option<u128>,
    pub round: Option<u8>,
    #[cfg(unix)]
    pub cost: Option<f64>,
}

type Interval = (i64, i64);

impl Call {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let role: String = row.get(1)?;
        // Report calls share one stored role. Default prompts have no
        // template receipt, but the built-in report agent is always recorded.
        let identity: Option<String> = row.get(10)?;
        let profile = match identity.as_deref() {
            Some("lead-architect" | "product-analyst" | "security-engineer" | "implement") => {
                Some("implement".to_owned())
            }
            Some("architecture-critic" | "domain-expert" | "finding-critic" | "review") => {
                Some("review".to_owned())
            }
            _ => None,
        };
        #[cfg(unix)]
        let input: Option<i64> = row.get(6)?;
        #[cfg(unix)]
        let output: Option<i64> = row.get(7)?;
        let provider: Option<String> = row.get(2)?;
        let requested = row.get(3)?;
        let model = provider.map(|provider| Selection {
            provider,
            model: requested,
        });
        Ok(Self {
            role,
            round: row.get(13)?,
            profile,
            model,
            start: row.get(4)?,
            end: row.get(5)?,
            running: row.get(12)?,
            #[cfg(unix)]
            tokens: input
                .zip(output)
                .map(|(a, b)| u128::from(a.unsigned_abs()) + u128::from(b.unsigned_abs())),
            #[cfg(unix)]
            cost: row.get(8)?,
            timeout: row.get(9)?,
        })
    }

    fn interval(&self, now: Option<i64>) -> Option<Interval> {
        let start = self.start?;
        let end = match self.end {
            Some(end) => end,
            None if self.running => now?.min(self.deadline(start)),
            None => return None,
        };
        (end >= start).then_some((start, end))
    }

    fn deadline(&self, start: i64) -> i64 {
        start.saturating_add(self.timeout.unwrap_or(3600))
    }
}

/// Return the stable check name shared by progress events and gate decisions.
#[must_use]
pub fn gate_name(name: &str) -> &str {
    // CI progress and skipped or reused gates append a result to the name.
    name.strip_suffix(')')
        .and_then(|s| s.rsplit_once(" ("))
        .filter(|(_, suffix)| {
            matches!(
                *suffix,
                "skipped" | "reused" | "waiting" | "passed" | "failed" | "unavailable" | "outdated"
            )
        })
        .map_or(name, |(base, _)| base)
}

impl Record {
    #[cfg(unix)]
    pub fn tokens(&self) -> Option<u128> {
        self.calls.iter().map(|c| c.tokens).sum()
    }

    #[cfg(unix)]
    pub fn provider_seconds(&self) -> Option<u64> {
        self.calls
            .iter()
            .map(|c| {
                let (from, until) = c.interval(None)?;
                Some(until.min(c.deadline(from)).abs_diff(from))
            })
            .sum()
    }

    #[cfg(unix)]
    pub fn cost(&self, role: &str) -> Option<f64> {
        self.calls
            .iter()
            .filter(|c| c.role == role)
            .try_fold(0.0, |sum, call| Some(sum + call.cost?))
    }

    fn gate(&mut self, event: &str, summary: Option<&str>, at: Option<i64>) {
        let (Some(name), Some(time)) = (summary, at) else {
            self.broken = true;
            return;
        };
        // Some browser skips and resume cache hits record only a finish.
        let no_work = name.ends_with(" (skipped)") || name.ends_with(" (reused)");
        let name = gate_name(name);
        let key = (event.starts_with("baseline"), name.to_owned());
        if event.ends_with("_started") {
            self.broken |= self.open.insert(key, time).is_some();
        } else if let Some(from) = self.open.remove(&key) {
            self.broken |= time < from;
            self.gates.push((from, time));
        } else if !no_work {
            self.broken = true;
        }
    }

    pub fn active(&self, since: Option<i64>, now: Option<i64>) -> Option<u64> {
        if self.broken || (self.calls.is_empty() && self.gates.is_empty() && self.open.is_empty()) {
            return None;
        }
        let mut intervals = self.gates.clone();
        for &start in self.open.values() {
            let end = now?;
            if end < start {
                return None;
            }
            intervals.push((start, end));
        }
        for call in &self.calls {
            intervals.push(call.interval(now)?);
        }
        intervals.sort_unstable();
        let mut cursor = since.unwrap_or(i64::MIN);
        let mut seconds = 0;
        for (start, end) in intervals {
            if end > cursor {
                seconds += end.abs_diff(cursor.max(start));
                cursor = end;
            }
        }
        Some(seconds)
    }

    fn matches(&self, target: &Target) -> bool {
        if self.workflow.as_ref() != Some(&target.workflow)
            && self.report.as_ref() != Some(&target.digest)
        {
            return false;
        }
        if self
            .calls
            .iter()
            .any(|c| c.running || (c.role == "report" && c.profile.is_none()))
        {
            return false;
        }
        let mut seen = false;
        for (role, selection) in &target.models {
            let mut found = false;
            for call in &self.calls {
                let key = call.profile.as_ref().unwrap_or(&call.role);
                if key == role {
                    if call.model.as_ref() != Some(selection) {
                        return false;
                    }
                    found = true;
                }
            }
            let skipped_review = self.status == "not_reproduced" && role == "review";
            if !found && self.result() && !skipped_review {
                return false;
            }
            seen |= found;
        }
        seen
    }

    fn result(&self) -> bool {
        matches!(
            self.status.as_str(),
            "approved"
                | "awaiting_approval"
                | "changes_required"
                | "report_ready"
                | "not_reproduced"
        )
    }
}

pub(super) struct Sample<'a> {
    pub basis: Value,
    pub records: Vec<&'a Record>,
}

impl History {
    pub fn load(db: &Connection) -> rusqlite::Result<Self> {
        let version = schema_version(db)?;
        let mut history = Self::default();
        if version < CHECKPOINT_VERSION {
            return Ok(history);
        }
        let reports = if version >= REPORTS_VERSION {
            "local_reports"
        } else {
            "(SELECT NULL run_id,NULL document)"
        };
        let mut query = db.prepare(&format!(
            r#"SELECT r.id,r.status,
            json_extract(json_extract(c.inputs,'$."workflow definition"'),'$.id'),
            json_extract(p.document,'$.workflow'),
            EXISTS(SELECT 1 FROM technical_plans t WHERE t.run_id=r.id AND t.decision='pending'),q.hold_reason
            FROM runs r LEFT JOIN run_checkpoints c ON c.run_id=r.id
            LEFT JOIN {reports} p ON p.run_id=r.id LEFT JOIN queue_entries q ON q.run_id=r.id"#
        ))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            history.runs.insert(
                id,
                Record {
                    id,
                    status: row.get(1)?,
                    workflow: row.get(2)?,
                    report: row.get(3)?,
                    pending: row.get(4)?,
                    hold: row.get(5)?,
                    calls: Vec::new(),
                    project: None,
                    gates: Vec::new(),
                    open: BTreeMap::new(),
                    broken: false,
                },
            );
        }
        let mut query = db.prepare(
            "SELECT a.run_id,coalesce(a.role,''),m.provider,nullif(m.requested_model,'unknown'),
            unixepoch(a.started_at),unixepoch(a.finished_at),u.input_tokens,u.output_tokens,u.cost_usd,t.timeout_seconds,
            CASE WHEN a.role='report' THEN (SELECT CASE e.name WHEN 'agent' THEN json_extract(d.summary,'$.id')
               ELSE json_extract(d.summary,'$.role') END FROM attempt_events e JOIN event_details d ON e.id=d.event_id
               WHERE e.attempt_id=a.id AND e.name IN ('agent','prompt_template') AND json_valid(d.summary)
               ORDER BY e.name DESC,e.id LIMIT 1) END,
            u.project,a.status='running',
            (SELECT CAST(substr(e.name,7) AS INTEGER) FROM attempt_events e
             WHERE e.attempt_id=a.id AND e.name GLOB 'round_[0-9]*' LIMIT 1)
            FROM attempts a LEFT JOIN attempt_models m ON m.attempt_id=a.id
            LEFT JOIN attempt_usage u ON u.attempt_id=a.id LEFT JOIN attempt_timeouts t ON t.attempt_id=a.id
            WHERE a.status!='not_started' ORDER BY a.id")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            if let Some(run) = history.runs.get_mut(&row.get::<_, i64>(0)?) {
                let call = Call::read(row)?;
                if call.role != "compatibility" && run.project.is_none() {
                    run.project = row.get(11)?;
                }
                run.calls.push(call);
            }
        }
        if version >= STEPS_VERSION {
            history.steps(
            db,
            "SELECT s.run_id,s.name,w.summary,unixepoch(w.observed_at)
                FROM initial_steps s JOIN initial_waits w USING(run_id,position)
                WHERE s.name IN ('gate_started','gate_finished','baseline_started','baseline_finished')
                ORDER BY s.run_id,s.position")?;
        }
        history.steps(
            db,
            "SELECT a.run_id,e.name,d.summary,unixepoch(e.observed_at)
            FROM attempt_events e JOIN attempts a ON a.id=e.attempt_id
            LEFT JOIN event_details d ON d.event_id=e.id
            WHERE e.name IN ('gate_started','gate_finished','baseline_started','baseline_finished')
            ORDER BY e.id",
        )?;
        Ok(history)
    }

    fn steps(&mut self, db: &Connection, sql: &str) -> rusqlite::Result<()> {
        let mut query = db.prepare(sql)?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            if let Some(run) = self.runs.get_mut(&row.get::<_, i64>(0)?) {
                run.gate(
                    &row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?.as_deref(),
                    row.get(3)?,
                );
            }
        }
        Ok(())
    }

    pub fn sample(&self, target: &Target, current: Option<i64>) -> Sample<'_> {
        let candidates: Vec<_> = self
            .runs
            .values()
            .rev()
            .filter(|run| current != Some(run.id) && run.matches(target))
            .collect();
        let local = |run: &Record| target.project.is_some() && target.project == run.project;
        let same = candidates
            .iter()
            .filter(|run| run.result() && local(run))
            .take(MINIMUM)
            .count()
            == MINIMUM;
        let mut records = Vec::new();
        let mut failed = 0;
        let mut stopped = 0;
        for run in candidates {
            if same && !local(run) {
                continue;
            }
            match run.status.as_str() {
                "failed" => failed += 1,
                "cancelled" | "interrupted" | "recovered" | "gate_held" | "tracker_held" => {
                    stopped += 1;
                }
                _ if run.result() => records.push(run),
                _ => continue,
            }
            if records.len() == 50 {
                break;
            }
        }
        let projects = (records.len() >= MINIMUM).then_some(if same { "same" } else { "all" });
        let basis = json!({"workflow":target.workflow,"models":target.models,"projects":projects,
            "runs":records.len(),"minimum_runs":MINIMUM,
            "oldest_run":records.last().map(|r|r.id),"newest_run":records.first().map(|r|r.id),
            "left_out":{"failed":failed,"stopped_early":stopped}});
        Sample { basis, records }
    }
}
