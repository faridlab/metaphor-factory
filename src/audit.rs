//! Read a run's allowlisted audit and resource metadata.

#[cfg(unix)]
mod progress;

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use crate::run::{Run, RunId, RunStatus};
use crate::store::{Store, StoreError, TELEMETRY_VERSION, schema_version};
#[cfg(unix)]
pub use crate::workflow::fallback::Switch as ProviderSwitch;

pub struct RunEntry {
    pub id: RunId,
    pub project: Option<(String, String)>,
    pub hold_reason: Option<String>,
    pub recorded_status: RunStatus,
    pub attempted: bool,
}

/// What the store knows about a run's place in time, apart from its audit.
#[derive(Default)]
pub struct StageRecord {
    /// Time since the recorded status last changed.
    pub status_seconds: Option<i64>,
    pub changed_at: Option<i64>,
    pub stopped_at: Option<String>,
    pub dispatched: Option<bool>,
    pub can_cancel: bool,
    /// Time since the latest approval.
    pub approval_seconds: Option<i64>,
    /// A newer run has taken over the same work.
    pub replaced: bool,
    /// Integrating the approved change is blocked by a conflict.
    pub conflict: bool,
}

#[derive(Serialize)]
pub struct RunAudit {
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::team::Counts>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub provider_switches: Vec<ProviderSwitch>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<crate::stop_reason::Stop>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<serde_json::Value>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<crate::faults::Link>,
    pub version: u32,
    pub run: Run,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p0_override_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_requested_at: Option<String>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<SlotAudit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub held_resources: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_hold: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_warning: Option<String>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limit_raises: Vec<crate::limits::Raise>,
    pub attempts: Vec<AttemptAudit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub review_pass_events: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<RoundAudit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub baseline: Vec<BaselineAudit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gate_decisions: Vec<GateDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub technical_plan: Option<PlanAudit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<serde_json::Value>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<crate::workflow::questions::Wait>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction_conflicts: Option<crate::context::rules::Report>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reading: Option<crate::explanation::ReadingAudit>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_size: Option<crate::workflow::change_size::Report>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slice: Option<crate::workflow::slices::Slice>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bugfix: Option<serde_json::Value>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refactor: Option<serde_json::Value>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<serde_json::Value>,
    pub review: Option<ReviewAudit>,
    pub approvals: Vec<ApprovalAudit>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub integration_rechecks: Vec<serde_json::Value>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub finding_decisions: Vec<crate::finding_decisions::Decision>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding_outcomes: Option<crate::outcomes::Totals>,
    pub predecessor_run: Option<i64>,
    pub dit_publication: Option<PublicationStatus>,
    pub token_usage: Option<TokenUsage>,
    pub cost: Option<Cost>,
    pub cost_complete: bool,
    pub without_cost: usize,
    pub remaining_quota: Option<u64>,
}

#[cfg(unix)]
#[derive(Serialize)]
pub struct SlotAudit {
    pub first_port: u16,
    pub last_port: u16,
    pub recovery_required: bool,
}

#[derive(Serialize)]
pub struct PlanAudit {
    pub attempt: i64,
    pub base: String,
    pub policy: String,
    pub digest: String,
    pub decision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding: Option<String>,
    #[serde(skip)]
    pub operator: Option<String>,
    pub decided_at: Option<String>,
    // Keep provider text out of audit exports. The console labels it separately.
    #[serde(skip)]
    pub document: String,
    #[serde(skip)]
    pub(crate) context_hash: String,
    #[serde(skip)]
    pub(crate) approved_binding: Option<String>,
}

impl Store {
    pub(crate) fn technical_plan(&self, id: RunId) -> rusqlite::Result<Option<PlanAudit>> {
        let version = schema_version(&self.connection)?;
        if version < crate::store::PLANNING_VERSION {
            return Ok(None);
        }
        let finding = if version >= crate::store::SIZE_VERSION {
            self.connection
                .query_row(
                    "SELECT finding FROM plan_targets WHERE run_id=?1",
                    [id.get()],
                    |row| row.get(0),
                )
                .optional()?
                .flatten()
        } else {
            None
        };
        self.connection
            .query_row(
                "SELECT attempt_id, base, policy, digest, decision, operator, decided_at,
                    document, context_hash, approved_binding FROM technical_plans WHERE run_id=?1",
                [id.get()],
                |row| {
                    Ok(PlanAudit {
                        finding,
                        attempt: row.get(0)?,
                        base: row.get(1)?,
                        policy: row.get(2)?,
                        digest: row.get(3)?,
                        decision: row.get(4)?,
                        operator: row.get(5)?,
                        decided_at: row.get(6)?,
                        document: row.get(7)?,
                        context_hash: row.get(8)?,
                        approved_binding: row.get(9)?,
                    })
                },
            )
            .optional()
    }
}

#[derive(Serialize)]
pub struct GateDecision {
    pub gate: String,
    pub revision: String,
    pub outcome: String,
    pub reason: Option<String>,
}

fn gate_decisions(
    db: &rusqlite::Connection,
    id: RunId,
    version: u32,
) -> rusqlite::Result<Vec<GateDecision>> {
    if version < crate::store::SELECTION_VERSION {
        return Ok(Vec::new());
    }
    db.prepare(
        "SELECT gate, revision, outcome, reason FROM gate_decisions WHERE run_id=?1 ORDER BY rowid",
    )?
    .query_map([id.get()], |row| {
        Ok(GateDecision {
            gate: row.get(0)?,
            revision: row.get(1)?,
            outcome: row.get(2)?,
            reason: row.get(3)?,
        })
    })?
    .collect()
}

#[derive(Serialize)]
pub struct BaselineAudit {
    pub name: String,
    pub revision: String,
    pub outcome: String,
    pub tested: Option<String>,
    pub after_change: Option<String>,
    pub fixed: bool,
}

fn read_baseline(
    db: &rusqlite::Connection,
    id: RunId,
    version: u32,
) -> rusqlite::Result<Vec<BaselineAudit>> {
    if version < crate::store::CHECKS_VERSION {
        return Ok(Vec::new());
    }
    let mut query = db.prepare(
        "SELECT name, revision, outcome, tested, after_change
         FROM gate_baselines WHERE run_id = ?1 ORDER BY rowid",
    )?;
    query
        .query_map([id.get()], |row| {
            let outcome: String = row.get(2)?;
            let after_change: Option<String> = row.get(4)?;
            Ok(BaselineAudit {
                name: row.get(0)?,
                revision: row.get(1)?,
                fixed: outcome == "failed" && after_change.as_deref() == Some("passed"),
                outcome,
                tested: row.get(3)?,
                after_change,
            })
        })?
        .collect()
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationStatus {
    Pending,
    Published,
}

#[derive(Serialize)]
pub struct AttemptAudit {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<crate::context::TemplateIdentity>,
    #[cfg(unix)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_calls: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<crate::context::AgentIdentity>,
    pub project: Option<String>,
    pub provider: Option<String>,
    pub adapter: Option<String>,
    pub tool_version: Option<String>,
    pub requested_model: Option<String>,
    pub reported_model: Option<String>,
    pub permission_profile: Option<String>,
    pub usage: Option<UsageReport>,
    pub id: i64,
    pub role: Option<String>,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_seconds: Option<i64>,
    pub event_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round: Option<u8>,
}

#[derive(Serialize)]
pub struct RoundAudit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_adapter_review: Option<String>,
    pub number: u8,
    pub attempts: Vec<i64>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_seconds: Option<i64>,
    pub revision: Option<String>,
    pub blocking_findings: Option<u32>,
    pub findings: BTreeMap<String, String>,
}

// A released provider hold can start another round 1. Use attempt boundaries,
// not the display number, to keep the two sets of receipts separate.
fn read_rounds(
    db: &Connection,
    id: RunId,
    version: u32,
    attempts: &[AttemptAudit],
) -> rusqlite::Result<Vec<RoundAudit>> {
    if version < TELEMETRY_VERSION || attempts.iter().all(|a| a.round.is_none()) {
        return Ok(Vec::new());
    }
    let mut query = db.prepare(
        "WITH starts AS (
            SELECT a.id AS first, lead(a.id) OVER (ORDER BY a.id) AS next, a.started_at
            FROM attempts a JOIN attempt_events e ON e.attempt_id=a.id
            WHERE a.run_id=?1 AND e.name='round_started'
         ), receipts AS (
            SELECT s.first, s.next, s.started_at,
                   CASE WHEN count(a.finished_at)=count(*) THEN
                     max(max(a.finished_at),max(e.observed_at)) END AS finished,
                   max(CASE WHEN e.name='round_revision' THEN d.summary END) AS revision,
                   max(CASE WHEN e.name='round_reviewed' THEN d.summary END) AS review,
                   max(CASE WHEN e.name='round_reviewed' THEN a.id END) AS reviewed_by
            FROM starts s JOIN attempts a
              ON a.run_id=?1 AND a.id>=s.first AND (s.next IS NULL OR a.id<s.next)
            JOIN attempt_events e ON e.attempt_id=a.id
            LEFT JOIN event_details d ON d.event_id=e.id
            WHERE e.name IN ('round_revision','round_reviewed') OR e.name GLOB 'round_[1-9]'
               OR (e.name IN ('gate_finished','baseline_finished') AND a.role='implement')
            GROUP BY s.first
         )
         SELECT first, next, started_at, finished,
                max(0,unixepoch(finished)-unixepoch(started_at)),
                coalesce(json_extract(review,'$.revision'),revision),
                json_extract(review,'$.blocking'), reviewed_by
         FROM receipts ORDER BY first",
    )?;
    let mut findings = db.prepare("SELECT id,severity FROM review_findings WHERE attempt_id=?1")?;
    let mut rounds = Vec::new();
    let mut rows = query.query([id.get()])?;
    while let Some(row) = rows.next()? {
        let first: i64 = row.get(0)?;
        let next: Option<i64> = row.get(1)?;
        let mut members = attempts
            .iter()
            .filter(|a| a.id >= first && next.is_none_or(|end| a.id < end) && a.round.is_some())
            .peekable();
        let Some(number) = members.peek().and_then(|a| a.round) else {
            continue;
        };
        let review: Option<i64> = row.get(7)?;
        rounds.push(RoundAudit {
            same_adapter_review: match review {
                Some(attempt) if version >= crate::store::PROFILES_VERSION => {
                    same_adapter_review(db, attempt)?
                }
                _ => None,
            },
            number,
            attempts: members.map(|a| a.id).collect(),
            started_at: row.get(2)?,
            finished_at: row.get(3)?,
            duration_seconds: row.get(4)?,
            revision: row.get(5)?,
            blocking_findings: row.get(6)?,
            findings: findings
                .query_map([review], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?,
        });
    }
    Ok(rounds)
}

#[derive(Serialize)]
pub struct ReviewAudit {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub unique_findings: BTreeMap<String, u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_adapter_review: Option<String>,
    pub attempt: i64,
    pub revision: String,
    pub environment: String,
    pub policy: String,
    pub findings: u32,
    pub blocking_findings: u32,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub criteria: BTreeMap<String, String>,
}

#[derive(Serialize)]
pub struct ApprovalAudit {
    #[cfg(unix)]
    #[serde(flatten)]
    pub presence: crate::presence::Audit,
    pub attempt: i64,
    pub revision: String,
    pub policy: String,
    pub recorded_at: String,
}

#[derive(Serialize)]
pub struct AuditEvent {
    pub version: u32,
    pub run: RunId,
    pub stage: String,
    pub source: String,
    pub summary: Option<String>,
    pub id: i64,
    pub attempt: i64,
    pub name: String,
    pub observed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
}

#[derive(Default, Serialize)]
pub struct TokenUsage {
    pub input_tokens: Option<u128>,
    pub cached_input_tokens: Option<u128>,
    pub output_tokens: Option<u128>,
    pub reasoning_tokens: Option<u128>,
}

#[derive(Serialize)]
pub struct Cost {
    pub amount: f64,
    pub currency: &'static str,
    pub source: String,
}

#[derive(Serialize)]
pub struct UsageReport {
    pub source: String,
    #[serde(flatten)]
    pub tokens: TokenUsage,
    pub cost: Option<Cost>,
}

#[derive(Serialize)]
pub struct UsageTotal {
    pub key: Option<String>,
    pub attempts: usize,
    pub reporting_attempts: usize,
    pub token_usage: Option<TokenUsage>,
    pub cost: Option<Cost>,
    pub cost_complete: bool,
    pub without_cost: usize,
}

impl Default for UsageTotal {
    fn default() -> Self {
        Self {
            key: None,
            attempts: 0,
            reporting_attempts: 0,
            token_usage: None,
            cost: None,
            cost_complete: true,
            without_cost: 0,
        }
    }
}

impl UsageTotal {
    fn add(&mut self, usage: Option<&UsageReport>) {
        self.attempts += 1;
        if usage.is_none_or(|report| report.cost.is_none()) {
            self.cost_complete = false;
            self.without_cost += 1;
        }
        let Some(usage) = usage else { return };
        self.reporting_attempts += 1;
        // Cache reads and reasoning are subsets of the input and output totals.
        let tokens = &usage.tokens;
        if tokens.input_tokens.is_some()
            || tokens.cached_input_tokens.is_some()
            || tokens.output_tokens.is_some()
            || tokens.reasoning_tokens.is_some()
        {
            let total = self.token_usage.get_or_insert_default();
            for (sum, count) in [
                (&mut total.input_tokens, tokens.input_tokens),
                (&mut total.cached_input_tokens, tokens.cached_input_tokens),
                (&mut total.output_tokens, tokens.output_tokens),
                (&mut total.reasoning_tokens, tokens.reasoning_tokens),
            ] {
                if let Some(value) = count {
                    *sum.get_or_insert_default() += value;
                }
            }
        }
        if let Some(cost) = &usage.cost {
            let total = self.cost.get_or_insert_with(|| Cost {
                amount: 0.0,
                currency: cost.currency,
                source: cost.source.clone(),
            });
            total.amount += cost.amount;
        }
    }
}

const USAGE_COLUMNS: &str = "u.source, u.input_tokens, u.cached_input_tokens, u.output_tokens,
    u.reasoning_tokens, u.cost_usd, u.cost_source";

fn read_usage(row: &rusqlite::Row<'_>, start: usize) -> rusqlite::Result<Option<UsageReport>> {
    let Some(source) = row.get(start)? else {
        return Ok(None);
    };
    let count = |index: usize| {
        row.get::<_, Option<i64>>(start + index)
            .map(|value| value.and_then(|count| u128::try_from(count).ok()))
    };
    let cost = match row.get(start + 5)? {
        Some(amount) => Some(Cost {
            amount,
            currency: "USD",
            source: row.get(start + 6)?,
        }),
        None => None,
    };
    Ok(Some(UsageReport {
        source,
        tokens: TokenUsage {
            input_tokens: count(1)?,
            cached_input_tokens: count(2)?,
            output_tokens: count(3)?,
            reasoning_tokens: count(4)?,
        },
        cost,
    }))
}

pub(crate) fn attempt_usage(
    db: &Connection,
    version: u32,
    attempt: i64,
) -> rusqlite::Result<Option<UsageReport>> {
    if version < TELEMETRY_VERSION {
        return Ok(None);
    }
    db.query_row(
        &format!("SELECT {USAGE_COLUMNS} FROM attempt_usage u WHERE attempt_id = ?1"),
        [attempt],
        |row| read_usage(row, 0),
    )
    .optional()
    .map(Option::flatten)
}

fn review_pass_events(
    db: &Connection,
    version: u32,
    run: RunId,
) -> rusqlite::Result<Vec<serde_json::Value>> {
    if version < TELEMETRY_VERSION {
        return Ok(Vec::new());
    }
    db.prepare(
        "SELECT e.attempt_id,e.name,label.summary,
             CASE WHEN e.name='review_pass_discarded' THEN d.summary END
         FROM attempts a JOIN attempt_events e ON e.attempt_id=a.id
         LEFT JOIN event_details d ON d.event_id=e.id
         LEFT JOIN attempt_events p ON p.attempt_id=a.id AND p.name='review_pass'
         LEFT JOIN event_details label ON label.event_id=p.id
         WHERE a.run_id=?1 AND e.name IN
             ('review_pass_stored','review_pass_reused','review_pass_discarded','review_passes_closed')
         ORDER BY e.id",
    )?.query_map([run.get()], |row| {
        Ok(serde_json::json!({"attempt":row.get::<_,i64>(0)?, "name":row.get::<_,String>(1)?,
            "label":row.get::<_,Option<String>>(2)?, "reason":row.get::<_,Option<String>>(3)?}))
    })?.collect()
}

impl RunAudit {
    fn read_usage(&mut self, db: &Connection, version: u32) -> Result<(), StoreError> {
        self.attempts = read_attempts(db, self.run.id, version)?;
        let mut total = UsageTotal::default();
        for attempt in &self.attempts {
            if attempt.status != "not_started" {
                total.add(attempt.usage.as_ref());
            }
        }
        self.token_usage = total.token_usage;
        self.cost = total.cost;
        self.cost_complete = total.cost_complete;
        self.without_cost = total.without_cost;
        Ok(())
    }

    #[cfg(unix)]
    fn read_resources(&mut self, store: &Store) -> Result<(), StoreError> {
        let id = self.run.id;
        let db = &store.connection;
        self.held_resources = db
            .prepare("SELECT name FROM gate_resources WHERE run_id=?1 ORDER BY name")?
            .query_map([id.get()], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let ports = db
            .query_row(
                "SELECT first_port,last_port FROM run_slots WHERE run_id=?1",
                [id.get()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if ports.is_some() || !self.held_resources.is_empty() {
            let recovery_required = !store.active_run(id)?;
            self.slot = ports.map(|(first_port, last_port)| SlotAudit {
                first_port,
                last_port,
                recovery_required,
            });
            // Pending cleanup is separate from a completed workflow's outcome.
            if recovery_required
                && (self.run.status != RunStatus::Registered || !store.restarting(id)?)
                && matches!(
                    self.run.status,
                    RunStatus::Registered
                        | RunStatus::Implementing
                        | RunStatus::Checking
                        | RunStatus::Reviewing
                        | RunStatus::Cancelling
                )
            {
                self.run.status = RunStatus::Interrupted;
            }
        }
        Ok(())
    }

    fn read_coordination(&mut self, db: &Connection, version: u32) -> Result<(), StoreError> {
        if version >= 4
            && let Some((predecessor, has_key, published)) = db
                .query_row(
                    "SELECT predecessor, publication_key IS NOT NULL, published_at IS NOT NULL
                 FROM run_coordination WHERE run_id = ?1",
                    [self.run.id.get()],
                    |row| Ok((row.get(0)?, row.get::<_, bool>(1)?, row.get::<_, bool>(2)?)),
                )
                .optional()?
        {
            self.predecessor_run = predecessor;
            if has_key {
                self.dit_publication = Some(if published {
                    PublicationStatus::Published
                } else {
                    PublicationStatus::Pending
                });
            }
        }
        Ok(())
    }

    fn read_criteria(&mut self, db: &Connection, version: u32) -> rusqlite::Result<()> {
        if version >= crate::store::ACCEPTANCE_VERSION
            && let Some(review) = &mut self.review
        {
            review.criteria = db
                .prepare(
                    "SELECT entry.key, json_extract(entry.value, '$.evidence.kind')
                         FROM run_acceptance a, json_each(a.evidence) entry
                         WHERE a.run_id=?1 AND a.attempt_id=?2",
                )?
                .query_map((self.run.id.get(), review.attempt), |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
        Ok(())
    }

    fn read_status(&mut self, store: &Store, version: u32) -> Result<(), StoreError> {
        #[cfg(unix)]
        if version >= crate::store::REPORTS_VERSION && self.run.status == RunStatus::ReportReady {
            self.report = store.report_summary(self.run.id)?;
        }
        #[cfg(unix)]
        if version >= crate::store::CHECKPOINT_VERSION {
            self.bugfix = store.bugfix_audit(self.run.id)?;
            self.refactor = store.refactor_audit(self.run.id)?;
        }
        if version >= crate::store::HEALTH_VERSION
            && let Some(review) = &self.review
        {
            self.health = store
                .connection
                .query_row(
                    "SELECT note FROM health_runs WHERE run_id=?1 AND revision=?2 AND note IS NOT NULL",
                    (self.run.id.get(), &review.revision),
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .and_then(|raw| serde_json::from_str(&raw).ok());
        }
        if version >= crate::store::LIMITS_VERSION {
            self.read_limits(store)?;
        }
        let released = version >= crate::store::LIMITS_VERSION
            && self.run.status == RunStatus::Registered
            && store.restarting(self.run.id)?;
        if !released {
            self.run.status = self.status();
        }
        if version >= crate::store::CONTROL_VERSION {
            self.read_controls(store)?;
        }
        #[cfg(unix)]
        if version >= crate::store::SLOT_VERSION {
            self.read_resources(store)?;
        }
        Ok(())
    }

    fn read_limits(&mut self, store: &Store) -> rusqlite::Result<()> {
        let db = &store.connection;
        self.limit_hold = db
            .query_row(
                "SELECT reason FROM limit_holds WHERE run_id=?1 AND released=0",
                [self.run.id.get()],
                |row| row.get(0),
            )
            .optional()?;
        self.limit_warning = db
            .query_row(
                "SELECT warning FROM limit_notices WHERE run_id=?1",
                [self.run.id.get()],
                |row| row.get(0),
            )
            .optional()?;
        #[cfg(unix)]
        {
            self.limit_raises = store.raises(self.run.id)?;
        }
        Ok(())
    }

    fn read_controls(&mut self, store: &Store) -> Result<(), StoreError> {
        if let Some((requested, priority)) = store
            .connection
            .query_row(
                "SELECT requested_at, override_at FROM run_controls WHERE run_id = ?1",
                [self.run.id.get()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
        {
            self.cancel_requested_at = requested;
            self.p0_override_at = priority;
        }
        if self.cancel_requested_at.is_some()
            && matches!(
                self.run.status,
                RunStatus::Registered
                    | RunStatus::Implementing
                    | RunStatus::Checking
                    | RunStatus::Reviewing
            )
        {
            self.run.status = RunStatus::Cancelling;
            #[cfg(unix)]
            if !store.active_run(self.run.id)? {
                self.run.status = RunStatus::Interrupted;
            }
        }
        Ok(())
    }

    fn status(&self) -> RunStatus {
        // A failed or interrupted re-check leaves the original report available.
        if self.run.status == RunStatus::ReportReady {
            return RunStatus::ReportReady;
        }
        let Some(attempt) = self.attempts.last() else {
            return self.run.status;
        };
        if self
            .approvals
            .iter()
            .any(|entry| entry.attempt == attempt.id)
        {
            return RunStatus::Approved;
        }
        match attempt.status.as_str() {
            "interrupted" => return RunStatus::Interrupted,
            "recovered" => return RunStatus::Recovered,
            _ => {}
        }
        if self.run.status != RunStatus::Registered {
            return self.run.status;
        }
        if let Some(review) = &self.review
            && review.attempt == attempt.id
        {
            return if review.blocking_findings == 0 {
                RunStatus::AwaitingApproval
            } else {
                RunStatus::ChangesRequired
            };
        }
        match (attempt.status.as_str(), attempt.role.as_deref()) {
            ("running", Some("review")) => RunStatus::Reviewing,
            ("running", _) => RunStatus::Implementing,
            ("cancelled", _) => RunStatus::Cancelled,
            ("completed", _) => RunStatus::Interrupted,
            _ => RunStatus::Failed,
        }
    }
}

fn read_attempts(db: &Connection, id: RunId, version: u32) -> rusqlite::Result<Vec<AttemptAudit>> {
    let role = if version >= 3 { "a.role" } else { "NULL" };
    let (metadata, joins) = crate::store::attempt_metadata(version);
    let (project, usage, join) = if version >= TELEMETRY_VERSION {
        (
            "u.project",
            USAGE_COLUMNS,
            "LEFT JOIN attempt_usage u ON u.attempt_id = a.id",
        )
    } else {
        ("NULL", "NULL", "")
    };
    let agent = if version >= TELEMETRY_VERSION {
        "(SELECT d.summary FROM attempt_events e JOIN event_details d ON d.event_id = e.id
          WHERE e.attempt_id = a.id AND e.name = 'agent')"
    } else {
        "NULL"
    };
    let templates = if version >= TELEMETRY_VERSION {
        "(SELECT json_group_array(json(d.summary) ORDER BY e.id)
          FROM attempt_events e JOIN event_details d ON d.event_id=e.id
          WHERE e.attempt_id=a.id AND e.name='prompt_template')"
    } else {
        "'[]'"
    };
    // Workflow events can arrive long after the attempt, for example on resume.
    // They share its cursor but do not change the provider attempt's audit.
    let mut query = db.prepare(&format!(
        "SELECT a.id, {role}, a.status, a.started_at, a.finished_at,
                MAX(0, unixepoch(a.finished_at) - unixepoch(a.started_at)),
                (SELECT COUNT(*) FROM attempt_events e WHERE e.attempt_id = a.id
                 AND name NOT IN ('gate_started', 'gate_finished', 'baseline_started', 'baseline_finished', 'resource_acquired', 'approval_requested')),
                (SELECT CAST(substr(e.name, 7) AS INTEGER) FROM attempt_events e
                 WHERE e.attempt_id = a.id AND e.name GLOB 'round_[1-9]' ORDER BY e.id LIMIT 1),
                {metadata}, {project}, {agent}, {templates}, {usage}
         FROM attempts a {joins} {join} WHERE a.run_id = ?1 ORDER BY a.id"
    ))?;
    query
        .query_map([id.get()], |row| {
            Ok(AttemptAudit {
                #[cfg(unix)]
                mcp_calls: if version >= TELEMETRY_VERSION {
                    crate::extensions::broker::read_calls(db, row.get(0)?)?
                } else {
                    Vec::new()
                },
                id: row.get(0)?,
                provider: row.get(8)?,
                tool_version: row.get(9)?,
                requested_model: row.get(10)?,
                reported_model: row.get(11)?,
                adapter: row.get(14)?,
                permission_profile: row.get(15)?,
                project: row.get(16)?,
                agent: row
                    .get::<_, Option<String>>(17)?
                    .map(|value| {
                        serde_json::from_str(&value).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                17,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })
                    })
                    .transpose()?,
                templates: serde_json::from_str(&row.get::<_, String>(18)?).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        18,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?,
                usage: read_usage(row, 19)?,
                role: row.get(1)?,
                status: row.get(2)?,
                started_at: row.get(3)?,
                finished_at: row.get(4)?,
                duration_seconds: row.get(5)?,
                event_count: row.get(6)?,
                round: row.get(7)?,
            })
        })?
        .collect()
}

// Derive the disclosure from the recorded calls, even if the registry has since changed.
pub(crate) fn same_adapter_review(
    db: &Connection,
    attempt: i64,
) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT r.adapter, writer.provider, writer.requested_model, reader.provider, reader.requested_model
         FROM attempts a JOIN attempt_profiles r ON r.attempt_id = a.id
         JOIN attempt_models reader ON reader.attempt_id = a.id
         JOIN attempt_profiles w ON w.attempt_id = (
             SELECT MAX(id) FROM attempts
             WHERE run_id = a.run_id AND role = 'implement' AND status = 'completed' AND id < a.id)
         JOIN attempt_models writer ON writer.attempt_id = w.attempt_id
         WHERE a.id = ?1 AND a.role = 'review' AND r.adapter = w.adapter AND r.adapter != 'unknown'",
        [attempt],
        |row| {
            let value = |index| row.get::<_, String>(index);
            Ok(format!("Same adapter review using {}. Implementation by {} ({}), review by {} ({}).",
                value(0)?, value(1)?, value(2)?, value(3)?, value(4)?))
        },
    ).optional()
}

fn read_approvals(
    db: &Connection,
    id: RunId,
    #[cfg(unix)] version: u32,
    #[cfg(unix)] settings: Option<&crate::presence::Settings>,
) -> rusqlite::Result<Vec<ApprovalAudit>> {
    let mut query = db.prepare(
        "SELECT attempt_id, revision, policy, recorded_at
         FROM approvals WHERE run_id = ?1 ORDER BY attempt_id",
    )?;
    query
        .query_map([id.get()], |row| {
            Ok(ApprovalAudit {
                #[cfg(unix)]
                presence: crate::presence::Audit::read(db, version, id, row.get(0)?, settings)?,
                attempt: row.get(0)?,
                revision: row.get(1)?,
                policy: row.get(2)?,
                recorded_at: row.get(3)?,
            })
        })?
        .collect()
}

fn read_review(
    db: &rusqlite::Connection,
    id: RunId,
    version: u32,
) -> rusqlite::Result<Option<ReviewAudit>> {
    let blocking = if version >= 7 {
        "COALESCE(blocking_findings, findings)"
    } else {
        "findings"
    };
    db.query_row(
        &format!(
            "SELECT attempt_id, revision, environment, policy, findings, {blocking}
                     FROM reviews WHERE run_id = ?1"
        ),
        [id.get()],
        |row| {
            let attempt = row.get(0)?;
            let unique_findings = if version >= TELEMETRY_VERSION {
                db.prepare(
                    "SELECT key,value FROM json_each((
                        SELECT d.summary FROM attempt_events e JOIN event_details d ON d.event_id=e.id
                        WHERE e.attempt_id=?1 AND e.name='unique_findings'
                    ))",
                )?
                .query_map([attempt], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
            } else {
                BTreeMap::new()
            };
            Ok(ReviewAudit {
                unique_findings,
                same_adapter_review: if version >= crate::store::PROFILES_VERSION {
                    same_adapter_review(db, attempt)?
                } else {
                    None
                },
                attempt,
                revision: row.get(1)?,
                environment: row.get(2)?,
                policy: row.get(3)?,
                findings: row.get(4)?,
                blocking_findings: row.get(5)?,
                criteria: BTreeMap::new(),
            })
        },
    )
    .optional()
}

impl Store {
    pub(crate) fn restarting(&self, id: RunId) -> rusqlite::Result<bool> {
        let version = schema_version(&self.connection)?;
        if version >= crate::store::QUESTIONS_VERSION && self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM run_questions WHERE run_id=?1 AND answered_at IS NOT NULL)",
            [id.get()], |row| row.get::<_,bool>(0))? {
            return Ok(true);
        }
        if version >= crate::store::PLANNING_VERSION
            && self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM technical_plans WHERE run_id=?1 AND decision='approved')",
                [id.get()], |row| row.get::<_, bool>(0))? {
            return Ok(true);
        }
        self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM limit_holds WHERE run_id=?1 AND released=1)",
            [id.get()],
            |row| row.get(0),
        )
    }

    /// Export a consistent snapshot of structured audit data for a run.
    /// This wrapper applies no presence requirement. The command line uses
    /// `audit_with_presence` with the operator settings.
    ///
    /// # Errors
    /// Returns an error if the run or its audit metadata cannot be read.
    pub fn audit(&self, id: RunId) -> Result<RunAudit, StoreError> {
        self.audit_with_presence(
            id,
            #[cfg(unix)]
            None,
        )
    }

    /// Verify approval evidence against the current operator enrolment.
    /// # Errors
    /// Returns an error if the audit snapshot cannot be read.
    pub fn audit_with_presence(
        &self,
        id: RunId,
        #[cfg(unix)] settings: Option<&crate::presence::Settings>,
    ) -> Result<RunAudit, StoreError> {
        let db = self.connection.unchecked_transaction()?;
        let version = schema_version(&db)?;
        let mut report = RunAudit {
            #[cfg(unix)]
            team: crate::team::counts(&db, version, id)?,
            #[cfg(unix)]
            stop: None,
            provider_switches: crate::workflow::fallback::audit(&db, version, id)?,
            #[cfg(unix)]
            route: self.saved_route(id)?,
            #[cfg(unix)]
            faults: crate::faults::run_links(&db, version, id.get())?,
            version: 1,
            run: self.run(id)?,
            review_pass_events: review_pass_events(&db, version, id)?,
            p0_override_at: None,
            cancel_requested_at: None,
            #[cfg(unix)]
            slot: None,
            held_resources: Vec::new(),
            limit_hold: None,
            limit_warning: None,
            #[cfg(unix)]
            limit_raises: Vec::new(),
            attempts: Vec::new(),
            rounds: Vec::new(),
            baseline: read_baseline(&db, id, version)?,
            gate_decisions: gate_decisions(&db, id, version)?,
            technical_plan: self.technical_plan(id)?,
            health: None,
            #[cfg(unix)]
            questions: self.question_waits(id)?,
            #[cfg(unix)]
            instruction_conflicts: self.instruction_conflicts(id)?,
            #[cfg(unix)]
            reading: self.reading_audit(id, version)?,
            #[cfg(unix)]
            change_size: self.change_size(id)?,
            #[cfg(unix)]
            slice: self.slice(id)?,
            #[cfg(unix)]
            bugfix: None,
            #[cfg(unix)]
            refactor: None,
            #[cfg(unix)]
            report: None,
            review: None,
            approvals: Vec::new(),
            #[cfg(unix)]
            integration_rechecks: crate::integration::moved::audit(&db, version, id)?,
            #[cfg(unix)]
            finding_decisions: Vec::new(),
            #[cfg(unix)]
            finding_outcomes: crate::outcomes::totals(&db, version, id)?,
            predecessor_run: None,
            dit_publication: None,
            token_usage: None,
            cost: None,
            cost_complete: true,
            without_cost: 0,
            remaining_quota: None,
        };
        if version >= 2 {
            report.read_usage(&db, version)?;
        }
        report.rounds = read_rounds(&db, id, version, &report.attempts)?;
        if version >= 3 {
            report.review = read_review(&db, id, version)?;
            report.read_criteria(&db, version)?;
            report.approvals = read_approvals(
                &db,
                id,
                #[cfg(unix)]
                version,
                #[cfg(unix)]
                settings,
            )?;
        }
        report.read_coordination(&db, version)?;
        #[cfg(unix)]
        if version >= 9 {
            if let Some(review) = &mut report.review {
                review.blocking_findings = crate::finding_decisions::unresolved(
                    &db,
                    review.attempt,
                    &review.revision,
                    &review.policy,
                    review.blocking_findings,
                )?;
            }
            report.finding_decisions = crate::finding_decisions::history(&db, id)?;
        }
        report.read_status(self, version)?;
        #[cfg(unix)]
        {
            report.stop = self.run_stop(&report, version, settings.is_some())?;
        }
        db.commit()?;
        Ok(report)
    }

    /// Sum reported usage across the local history. Weeks start on Monday in UTC.
    ///
    /// # Errors
    /// Returns an error if the attempt history cannot be read.
    pub fn usage_totals(&self) -> Result<BTreeMap<&'static str, Vec<UsageTotal>>, StoreError> {
        let db = self.connection.unchecked_transaction()?;
        let version = schema_version(&db)?;
        let mut groups = BTreeMap::<_, BTreeMap<Option<String>, UsageTotal>>::new();
        if version >= TELEMETRY_VERSION {
            let mut query = db.prepare(&format!(
                "SELECT CAST(r.id AS TEXT), r.tracker || '#' || r.issue, u.project, m.provider,
                        date(a.started_at, '-6 days', 'weekday 1'), {USAGE_COLUMNS}
                 FROM attempts a JOIN runs r ON a.run_id = r.id
                 LEFT JOIN attempt_models m ON m.attempt_id = a.id
                 LEFT JOIN attempt_usage u ON u.attempt_id = a.id WHERE a.status != 'not_started' ORDER BY a.id"
            ))?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let usage = read_usage(row, 5)?;
                for (index, dimension) in ["run", "issue", "project", "provider", "week"]
                    .into_iter()
                    .enumerate()
                {
                    let key: Option<String> = row.get(index)?;
                    let totals = groups.entry(dimension).or_default();
                    totals
                        .entry(key.clone())
                        .or_insert_with(|| UsageTotal {
                            key,
                            ..UsageTotal::default()
                        })
                        .add(usage.as_ref());
                }
            }
        }
        db.commit()?;
        Ok(groups
            .into_iter()
            .map(|(dimension, totals)| (dimension, totals.into_values().collect()))
            .collect())
    }

    /// Read the newest registered run IDs, up to the given limit.
    ///
    /// # Errors
    /// Returns an error if the database cannot be read.
    pub fn recent_runs(&self, limit: u8) -> Result<Vec<RunId>, StoreError> {
        self.run_page(None, Some(limit))
            .map(|rows| rows.into_iter().map(|row| row.id).collect())
    }

    /// List recorded targets and run IDs, newest first. Pass the last ID for the next page.
    /// Use the audit for the effective status, which can depend on attempts and approvals.
    ///
    /// # Errors
    /// Returns an error if the database cannot be read.
    pub fn run_page(
        &self,
        before: Option<RunId>,
        limit: Option<u8>,
    ) -> Result<Vec<RunEntry>, StoreError> {
        let version = schema_version(&self.connection)?;
        #[cfg(unix)]
        let (target, joins, hold) = if version >= crate::store::CONTROL_VERSION {
            (
                crate::queue::TARGET_COLUMNS,
                "LEFT JOIN queue_entries q ON q.run_id=r.id LEFT JOIN run_controls x ON x.run_id=r.id",
                "q.hold_reason",
            )
        } else {
            ("NULL,NULL", "", "NULL")
        };
        #[cfg(not(unix))]
        let (target, joins, hold) = ("NULL,NULL", "", "NULL");
        let attempted = if version >= 2 {
            "EXISTS(SELECT 1 FROM attempts WHERE run_id=r.id)"
        } else {
            "0"
        };
        let mut query = self.connection.prepare(&format!(
            "SELECT r.id, {target}, {hold}, r.status, {attempted}
             FROM runs r {joins} WHERE (?1 IS NULL OR r.id < ?1)
             ORDER BY r.id DESC LIMIT ?2"
        ))?;
        let mut rows = query.query((before.map(RunId::get), limit.map_or(-1, i64::from)))?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            entries.push(RunEntry {
                id: RunId::new(row.get(0)?)?,
                project: row.get::<_, Option<String>>(1)?.zip(row.get(2)?),
                hold_reason: row.get(3)?,
                recorded_status: row.get::<_, String>(4)?.parse()?,
                attempted: row.get(5)?,
            });
        }
        Ok(entries)
    }

    /// Read how long a run has held its state and whether it still matters.
    ///
    /// # Errors
    /// Returns an error if the database cannot be read.
    pub fn stage_record(&self, id: RunId) -> Result<StageRecord, StoreError> {
        let version = schema_version(&self.connection)?;
        if version < crate::store::CONTROL_VERSION {
            return Ok(StageRecord::default());
        }
        let replaced = match self.ensure_current(id) {
            Err(StoreError::Superseded(_)) => true,
            result => result.map(|()| false)?,
        };
        let stop = if version >= crate::store::STOP_VERSION {
            "(SELECT recorded_at FROM run_stops WHERE run_id=?1)"
        } else {
            "NULL"
        };
        let mut record = self.connection.query_row(
            &format!("SELECT
                (SELECT unixepoch() - changed_at FROM run_retention WHERE run_id=?1),
                (SELECT unixepoch() - max(unixepoch(recorded_at)) FROM approvals WHERE run_id=?1),
                EXISTS(SELECT 1 FROM run_controls WHERE run_id=?1 AND conflict_at IS NOT NULL),
                (SELECT changed_at FROM run_retention WHERE run_id=?1),
                (SELECT dispatched FROM queue_entries WHERE run_id=?1),
                NOT EXISTS(SELECT 1 FROM run_controls WHERE run_id=?1 AND closed=1)
                AND EXISTS(SELECT 1 FROM runs WHERE id=?1 AND
                    (status IN ('implementing','checking','reviewing') OR (status='registered' AND
                      (EXISTS(SELECT 1 FROM attempts WHERE run_id=?1 AND status='running')
                       OR EXISTS(SELECT 1 FROM queue_entries WHERE run_id=?1 AND dispatched=1))))), {stop}"),
            [id.get()],
            |row| {
                Ok(StageRecord {
                    status_seconds: row.get(0)?,
                    approval_seconds: row.get(1)?,
                    replaced,
                    conflict: row.get(2)?,
                    changed_at: row.get(3)?,
                    dispatched: row.get(4)?,
                    can_cancel: row.get(5)?,
                    stopped_at: row.get(6)?,
                })
            },
        )?;
        #[cfg(unix)]
        if record.can_cancel {
            record.can_cancel = self.active_run(id)?;
        }
        Ok(record)
    }

    /// Read up to 64 events after the last displayed cursor.
    ///
    /// # Errors
    /// Returns an error if the run history cannot be read.
    pub fn events_after(&self, id: RunId, after: i64) -> Result<Vec<AuditEvent>, StoreError> {
        let version = schema_version(&self.connection)?;
        if version < 2 {
            return Ok(Vec::new());
        }
        let role = if version >= 3 { "a.role" } else { "NULL" };
        let (detail, join) = if version >= TELEMETRY_VERSION {
            (
                "d.summary, COALESCE(d.version,1), m.provider",
                "LEFT JOIN event_details d ON d.event_id = e.id LEFT JOIN attempt_models m ON m.attempt_id = a.id",
            )
        } else {
            ("NULL, 1, NULL", "")
        };
        // Initial positions are fixed once the first attempt starts.
        let (initial, results, results_join) = if version >= crate::store::STEPS_VERSION {
            (
                "SELECT position, 0, coalesce(s.name,'resource_wait'), w.observed_at,
                        NULL, w.summary, 1, NULL, s.result, s.duration_ms
                 FROM initial_waits w LEFT JOIN initial_steps s USING(run_id,position)
                 WHERE run_id=?1 AND position>?2 UNION ALL",
                "r.result, r.duration_ms",
                "LEFT JOIN event_results r ON r.event_id=e.id",
            )
        } else if version >= crate::store::SLOT_VERSION {
            (
                "SELECT position, 0, 'resource_wait', observed_at, NULL, summary, 1, NULL, NULL, NULL
                 FROM initial_waits WHERE run_id=?1 AND position>?2 UNION ALL",
                "NULL, NULL", "",
            )
        } else {
            ("", "NULL, NULL", "")
        };
        let offset = if version >= crate::store::SLOT_VERSION {
            "(SELECT count(*) FROM initial_waits WHERE run_id=?1)"
        } else {
            "0"
        };
        let mut query = self.connection.prepare(&format!(
            "{initial} SELECT e.id + {offset}, e.attempt_id, e.name, e.observed_at, {role}, {detail}, {results}
             FROM attempt_events e JOIN attempts a ON a.id = e.attempt_id {join} {results_join}
             WHERE a.run_id = ?1 AND e.id > ?2 - {offset} ORDER BY 1 LIMIT 64"
        ))?;
        let rows = query.query_map((id.get(), after), |row| {
            let name: String = row.get(2)?;
            let stage = match name.as_str() {
                "baseline_started" | "baseline_finished" => "baseline".into(),
                "gate_started" | "gate_finished" | "resource_wait" | "resource_acquired" => {
                    "checking".into()
                }
                "slot_cleanup_pending" => "cleanup".into(),
                "approval_requested" => "approval".into(),
                _ => row
                    .get::<_, Option<String>>(4)?
                    .unwrap_or_else(|| "unknown".into()),
            };
            let source = match name.as_str() {
                "reading" | "editing" | "running_command" | "thinking" | "waiting"
                | "rate_limited" => true,
                _ => name.starts_with("provider_"),
            };
            Ok(AuditEvent {
                version: row.get(6)?,
                run: id,
                summary: row.get(5)?,
                source: if source {
                    row.get::<_, Option<String>>(7)?
                        .unwrap_or_else(|| "unknown".into())
                } else {
                    "runner".into()
                },
                stage,
                id: row.get(0)?,
                attempt: row.get(1)?,
                name,
                observed_at: row.get(3)?,
                result: row.get(8)?,
                duration_ms: row.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
