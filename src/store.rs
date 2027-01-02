use std::fs::DirBuilder;
use std::path::Path;
use std::time::Duration;
#[cfg(unix)]
use std::{
    fs::{File, OpenOptions},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use thiserror::Error;

use crate::run::{Run, RunError, RunId, RunStatus, TaskRef};
#[cfg(unix)]
use crate::{
    gate_diagnostics::Redactor,
    model_policy::{ModelSelection, safe_identifier},
    provider::{Adapter, Completion, Request},
    supervisor::{self, ExecutionError},
};

#[cfg(unix)]
pub(crate) mod reviews;

pub(crate) const ACCEPTANCE_VERSION: u32 = 14;
pub(crate) const LIMITS_VERSION: u32 = 15;
pub(crate) const SLOT_VERSION: u32 = 16;
pub(crate) const FINDINGS_VERSION: u32 = 17;
pub(crate) const DEPENDENCY_VERSION: u32 = 18;
pub(crate) const PROFILES_VERSION: u32 = 19;
pub(crate) const SAFETY_VERSION: u32 = 20;
pub(crate) const MIGRATIONS_VERSION: u32 = 21;
pub(crate) const RECEIPTS_VERSION: u32 = 22;
pub(crate) const OVERLAP_VERSION: u32 = 23;
pub(crate) const PLANNING_VERSION: u32 = 25;
pub(crate) const CHECKPOINT_VERSION: u32 = 28;
pub(crate) const SIZE_VERSION: u32 = 29;
pub(crate) const HEALTH_VERSION: u32 = 30;
pub(crate) const NOTICE_VERSION: u32 = 32;
pub(crate) const QUESTIONS_VERSION: u32 = 34;
pub(crate) const EXPLANATION_VERSION: u32 = 35;
pub(crate) const INSTRUCTIONS_VERSION: u32 = 36;
pub(crate) const REPORTS_VERSION: u32 = 38;
pub(crate) const REWRITE_VERSION: u32 = 39;
pub(crate) const SELECTION_VERSION: u32 = 40;
pub(crate) const FAULTS_VERSION: u32 = 41;
pub(crate) const SOLUTIONS_VERSION: u32 = 43;
pub(crate) const RECHECK_VERSION: u32 = 44;
pub(crate) const PRESENCE_VERSION: u32 = 45;
pub(crate) const SWITCH_VERSION: u32 = 46;
pub(crate) const STOP_VERSION: u32 = 47;
pub(crate) const HISTORY_VERSION: u32 = 48;
pub(crate) const WATCH_VERSION: u32 = 49;
pub(crate) const STEPS_VERSION: u32 = 50;
pub(crate) const WAIT_VERSION: u32 = 51;
pub(crate) const SETTLE_VERSION: u32 = 52;
pub(crate) const RECOVERY_VERSION: u32 = 53;
pub(crate) const CHANGE_SET_VERSION: u32 = 54;
pub(crate) const TEAM_VERSION: u32 = 55;
pub(crate) const HOTFIX_VERSION: u32 = 56;
pub(crate) const SPACES_VERSION: u32 = 57;
pub(crate) const SIGN_INS_VERSION: u32 = 58;
pub(crate) const CONTRACTS_VERSION: u32 = 59;
pub(crate) const SCHEMA_VERSION: u32 = CONTRACTS_VERSION;
pub(crate) const REVIEW_FINDINGS_VERSION: u32 = 7;
pub(crate) const CHECKS_VERSION: u32 = 10;
pub(crate) const RETENTION_VERSION: u32 = 11;
pub(crate) const CONTROL_VERSION: u32 = 12;
pub(crate) const TELEMETRY_VERSION: u32 = 13;
const ATTEMPT_MODELS_SCHEMA: &str = "CREATE TABLE attempt_models (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    provider TEXT NOT NULL,
    tool_version TEXT NOT NULL,
    requested_model TEXT NOT NULL,
    reported_model TEXT NOT NULL DEFAULT 'unknown',
    effort TEXT NOT NULL,
    prompt_version TEXT NOT NULL
) STRICT;";
const QUEUE_SCHEMA: &str = "CREATE TABLE queue_entries (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    issue_id TEXT NOT NULL,
    request TEXT NOT NULL,
    hold_reason TEXT,
    dispatched INTEGER NOT NULL DEFAULT 0 CHECK(dispatched IN (0, 1))
) STRICT;";

const REVIEW_FINDINGS_SCHEMA: &str = "ALTER TABLE reviews ADD COLUMN blocking_findings INTEGER
                    CHECK(blocking_findings >= 0 AND blocking_findings <= findings);
                 CREATE TABLE review_findings (
                    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
                    id TEXT NOT NULL,
                    severity TEXT NOT NULL CHECK(severity IN ('critical', 'major', 'minor', 'nit')),
                    category TEXT NOT NULL,
                    file TEXT,
                    line INTEGER,
                    anchored INTEGER NOT NULL CHECK(anchored IN (0, 1)),
                    summary TEXT NOT NULL,
                    failure_scenario TEXT NOT NULL,
                    suggested_fix TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'open'
                        CHECK(status IN ('open', 'fixed', 'accepted', 'rejected')),
                    PRIMARY KEY (attempt_id, id)
                 ) STRICT;";

const FINDING_DECISIONS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS finding_decisions (
    attempt_id INTEGER NOT NULL,
    finding_id TEXT NOT NULL,
    revision TEXT NOT NULL,
    policy TEXT NOT NULL,
    disposition TEXT NOT NULL CHECK(disposition IN ('accepted', 'rejected')),
    operator TEXT NOT NULL,
    reason TEXT NOT NULL CHECK(length(trim(reason)) > 0),
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (attempt_id, finding_id),
    FOREIGN KEY (attempt_id, finding_id) REFERENCES review_findings(attempt_id, id)
) STRICT;";

const CHECKS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS gate_baselines (
    run_id INTEGER NOT NULL REFERENCES runs(id),
    name TEXT NOT NULL,
    revision TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK(outcome IN ('passed','failed','unavailable')),
    tested TEXT,
    after_change TEXT CHECK(after_change IN ('passed','failed','unavailable')),
    PRIMARY KEY (run_id, name)
) STRICT;
CREATE TABLE IF NOT EXISTS provider_checks (
    profile BLOB PRIMARY KEY,
    checked_at INTEGER NOT NULL
) STRICT;";
const RETENTION_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS run_retention (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    changed_at INTEGER NOT NULL DEFAULT (unixepoch()),
    worktree TEXT,
    git_dir TEXT,
    worktree_identity TEXT,
    artifacts_identity TEXT
) STRICT;
CREATE TRIGGER IF NOT EXISTS run_retention_status AFTER UPDATE OF status ON runs
WHEN new.status <> old.status BEGIN
    INSERT INTO run_retention (run_id) VALUES (new.id)
    ON CONFLICT(run_id) DO UPDATE SET changed_at = unixepoch();
END;
CREATE TRIGGER IF NOT EXISTS run_retention_replacement AFTER INSERT ON run_coordination
WHEN new.predecessor IS NOT NULL BEGIN
    INSERT INTO run_retention (run_id) VALUES (new.predecessor)
    ON CONFLICT(run_id) DO UPDATE SET changed_at = unixepoch();
END;
INSERT OR IGNORE INTO run_retention (run_id)
    SELECT predecessor FROM run_coordination WHERE predecessor IS NOT NULL;";

const CONTROL_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS run_controls (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    workspace TEXT,
    project TEXT,
    waiting_since TEXT,
    conflict_at TEXT,
    override_operator TEXT,
    override_at TEXT,
    cancel_operator TEXT,
    requested_at TEXT,
    closed INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE IF NOT EXISTS queue_stop (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    operator TEXT NOT NULL,
    requested_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    immediate INTEGER NOT NULL
) STRICT;";

// Keep the original event IDs as immutable cursors, including across upgrades.
// The trigger covers both workflow completion and later finding decisions.
const TELEMETRY_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS attempt_usage (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    project TEXT NOT NULL,
    source TEXT CHECK(source = 'reported'),
    input_tokens INTEGER CHECK(input_tokens >= 0),
    cached_input_tokens INTEGER CHECK(cached_input_tokens >= 0),
    output_tokens INTEGER CHECK(output_tokens >= 0),
    reasoning_tokens INTEGER CHECK(reasoning_tokens >= 0),
    cost_usd REAL CHECK(cost_usd >= 0),
    cost_source TEXT CHECK(cost_source = 'estimated')
) STRICT;
CREATE TABLE IF NOT EXISTS event_details (
    event_id INTEGER PRIMARY KEY REFERENCES attempt_events(id) ON DELETE CASCADE,
    summary TEXT NOT NULL CHECK(length(CAST(summary AS BLOB)) <= 256),
    version INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE TRIGGER IF NOT EXISTS approval_event AFTER UPDATE OF status ON runs
WHEN NEW.status = 'awaiting_approval' AND OLD.status != NEW.status
BEGIN
    INSERT INTO attempt_events(attempt_id, name)
    SELECT attempt_id, 'approval_requested' FROM reviews WHERE run_id = NEW.id
    AND (SELECT count(*) FROM attempt_events WHERE attempt_id = reviews.attempt_id) < 768;
END;";

const ACCEPTANCE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS run_acceptance (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    source TEXT NOT NULL,
    criteria TEXT NOT NULL,
    attempt_id INTEGER REFERENCES attempts(id),
    evidence TEXT
) STRICT;";

const LIMITS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS limit_holds (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    reason TEXT NOT NULL,
    released INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE IF NOT EXISTS limit_notices (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    warning TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS limit_raises (
    id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    scope TEXT NOT NULL,
    metric TEXT NOT NULL,
    previous TEXT NOT NULL,
    value TEXT NOT NULL,
    operator TEXT NOT NULL,
    reason TEXT NOT NULL,
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
) STRICT;
CREATE TABLE IF NOT EXISTS provider_pauses (
    provider TEXT PRIMARY KEY,
    seconds INTEGER NOT NULL,
    until_time INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS attempt_timeouts (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    timeout_seconds INTEGER NOT NULL CHECK(timeout_seconds >= 0)
) STRICT;
";

const SLOT_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS slot_store (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    nonce TEXT NOT NULL
) STRICT;
INSERT OR IGNORE INTO slot_store VALUES (1, lower(hex(randomblob(12))));
CREATE TABLE IF NOT EXISTS run_slots (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    first_port INTEGER NOT NULL,
    last_port INTEGER NOT NULL,
    record TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS gate_resources (
    name TEXT NOT NULL,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    PRIMARY KEY (name, run_id)
) STRICT;
CREATE TABLE IF NOT EXISTS initial_waits (
    run_id INTEGER NOT NULL REFERENCES runs(id),
    position INTEGER NOT NULL,
    summary TEXT,
    observed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY(run_id, position)
) STRICT;";

const FINDINGS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS finding_rules (
    group_id TEXT PRIMARY KEY,
    introduced TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS finding_proposals (
    group_id TEXT PRIMARY KEY,
    issue TEXT NOT NULL
) STRICT;";

// A pre-gate finding has no passing review or approval receipt. Store only its
// binding here. The decision itself lives in finding_decisions as usual.
const DEPENDENCY_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS dependency_holds (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    revision TEXT NOT NULL,
    policy TEXT NOT NULL,
    worktree TEXT NOT NULL,
    proposal BLOB CHECK(length(proposal) = 32)
) STRICT;";

const PROFILES_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS attempt_profiles (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    adapter TEXT NOT NULL,
    permission_profile TEXT NOT NULL
) STRICT;";

const SAFETY_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS watchdog_runs (
    seq INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL UNIQUE REFERENCES runs(id),
    epoch TEXT NOT NULL,
    signature TEXT
) STRICT;
CREATE TABLE IF NOT EXISTS factory_creations (created INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS held_results (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    actor TEXT NOT NULL,
    status TEXT NOT NULL
) STRICT;";

const MIGRATIONS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS migration_databases (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    record TEXT NOT NULL
) STRICT;";

const RECEIPTS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS criterion_gates (
    run_id INTEGER PRIMARY KEY REFERENCES run_acceptance(run_id),
    gates TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS local_reviews (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    issue TEXT NOT NULL,
    revision TEXT NOT NULL,
    digest BLOB NOT NULL
) STRICT;";

const OVERLAP_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS overlap_estimates (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    report TEXT NOT NULL CHECK(json_valid(report))
) STRICT;
CREATE TABLE IF NOT EXISTS overlap_overrides (
    run_id INTEGER NOT NULL REFERENCES queue_entries(run_id),
    other_run INTEGER NOT NULL REFERENCES runs(id) CHECK(other_run != run_id),
    base TEXT NOT NULL,
    revision TEXT NOT NULL,
    operator TEXT NOT NULL,
    reason TEXT NOT NULL,
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY(run_id, other_run, base, revision)
) STRICT;";

const PLANNING_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS technical_plans (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    attempt_id INTEGER NOT NULL UNIQUE REFERENCES attempts(id),
    base TEXT NOT NULL,
    policy TEXT NOT NULL,
    context_hash TEXT NOT NULL,
    document TEXT NOT NULL,
    digest TEXT NOT NULL,
    decision TEXT NOT NULL CHECK(decision IN ('automatic','pending','approved','rejected')),
    operator TEXT,
    decided_at TEXT,
    approved_binding TEXT
) STRICT;";

const HEALTH_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS health_samples (
    id INTEGER PRIMARY KEY,
    workspace TEXT NOT NULL,
    project TEXT NOT NULL,
    version INTEGER NOT NULL,
    revision TEXT NOT NULL,
    measured_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    report TEXT NOT NULL CHECK(json_valid(report)),
    UNIQUE(workspace,project,version,revision)
) STRICT;
CREATE TABLE IF NOT EXISTS health_weeks (
    workspace TEXT NOT NULL,
    project TEXT NOT NULL,
    version INTEGER NOT NULL,
    week TEXT NOT NULL,
    sample_id INTEGER NOT NULL REFERENCES health_samples(id),
    PRIMARY KEY(workspace,project,version,week)
) STRICT;
CREATE TABLE IF NOT EXISTS health_runs (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    sample_id INTEGER REFERENCES health_samples(id),
    revision TEXT NOT NULL,
    touched TEXT NOT NULL CHECK(json_valid(touched)),
    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    note TEXT CHECK(note IS NULL OR json_valid(note))
) STRICT;";

const CHECKPOINT_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS run_checkpoints (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    actor TEXT NOT NULL,
    runner TEXT,
    inputs TEXT NOT NULL,
    request TEXT,
    progress TEXT,
    review_digest TEXT,
    receipts TEXT NOT NULL DEFAULT '{}'
) STRICT;";

// A zero run ID denotes the whole queue or Factory state directory.
const NOTICE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS operation_failures (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    operation TEXT NOT NULL,
    run_id INTEGER NOT NULL,
    UNIQUE(operation, run_id)
) STRICT;
CREATE TABLE IF NOT EXISTS notices (
    id INTEGER PRIMARY KEY,
    fact TEXT NOT NULL,
    kind TEXT NOT NULL,
    run_id INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'waiting',
    created_at INTEGER NOT NULL,
    sent_at INTEGER,
    reminded_at INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    retry_at INTEGER,
    closed_at INTEGER
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS open_notice ON notices(fact) WHERE closed_at IS NULL;";

const SIZE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS change_sizes (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    report TEXT NOT NULL CHECK(json_valid(report))
) STRICT;
CREATE TABLE IF NOT EXISTS plan_targets (
    run_id INTEGER PRIMARY KEY REFERENCES technical_plans(run_id),
    finding TEXT,
    source TEXT NOT NULL,
    branch TEXT NOT NULL,
    task_hash TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS slice_runs (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    root INTEGER NOT NULL REFERENCES plan_targets(run_id),
    position INTEGER NOT NULL CHECK(position > 0),
    previous INTEGER UNIQUE REFERENCES runs(id),
    base TEXT NOT NULL,
    stopped INTEGER NOT NULL DEFAULT 0 CHECK(stopped IN (0,1)),
    UNIQUE(root,position)
) STRICT;";

const QUESTIONS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS run_questions (
    run_id INTEGER NOT NULL REFERENCES runs(id),
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    revision TEXT NOT NULL,
    tree TEXT NOT NULL,
    policy TEXT NOT NULL,
    document TEXT NOT NULL,
    digest TEXT NOT NULL UNIQUE,
    over_limit INTEGER NOT NULL,
    asked_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    operator TEXT,
    answer TEXT,
    answered_at TEXT,
    posted INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX IF NOT EXISTS questions_by_run ON run_questions(run_id, attempt_id);";

const EXPLANATION_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS run_explanations (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    document TEXT NOT NULL,
    commits TEXT NOT NULL,
    choice TEXT CHECK(choice IN ('answered','explanation-requested','skipped')),
    merged_at INTEGER,
    merge_revision TEXT
) STRICT;";

const ADDED_TABLES: &[(u32, &str)] = &[
    (6, QUEUE_SCHEMA),
    (REVIEW_FINDINGS_VERSION, REVIEW_FINDINGS_SCHEMA),
    (8, ATTEMPT_MODELS_SCHEMA),
    (9, FINDING_DECISIONS_SCHEMA),
    (CHECKS_VERSION, CHECKS_SCHEMA),
    (RETENTION_VERSION, RETENTION_SCHEMA),
    (CONTROL_VERSION, CONTROL_SCHEMA),
    (TELEMETRY_VERSION, TELEMETRY_SCHEMA),
    (ACCEPTANCE_VERSION, ACCEPTANCE_SCHEMA),
    (LIMITS_VERSION, LIMITS_SCHEMA),
    (SLOT_VERSION, SLOT_SCHEMA),
    (FINDINGS_VERSION, FINDINGS_SCHEMA),
    (DEPENDENCY_VERSION, DEPENDENCY_SCHEMA),
    (PROFILES_VERSION, PROFILES_SCHEMA),
    (SAFETY_VERSION, SAFETY_SCHEMA),
    (MIGRATIONS_VERSION, MIGRATIONS_SCHEMA),
    (RECEIPTS_VERSION, RECEIPTS_SCHEMA),
    (OVERLAP_VERSION, OVERLAP_SCHEMA),
    (PLANNING_VERSION, PLANNING_SCHEMA),
    (CHECKPOINT_VERSION, CHECKPOINT_SCHEMA),
    (SIZE_VERSION, SIZE_SCHEMA),
    (HEALTH_VERSION, HEALTH_SCHEMA),
    (NOTICE_VERSION, NOTICE_SCHEMA),
    (QUESTIONS_VERSION, QUESTIONS_SCHEMA),
    (EXPLANATION_VERSION, EXPLANATION_SCHEMA),
    (INSTRUCTIONS_VERSION, include_str!("instructions.sql")),
    (REPORTS_VERSION, include_str!("workflow/reports/schema.sql")),
    (
        REWRITE_VERSION,
        include_str!("workflow/reports/rewrite/schema.sql"),
    ),
    (
        SELECTION_VERSION,
        include_str!("workflow/affected/schema.sql"),
    ),
    (FAULTS_VERSION, include_str!("faults/schema.sql")),
    (SOLUTIONS_VERSION, include_str!("solutions/schema.sql")),
    (
        RECHECK_VERSION,
        include_str!("integration/moved/schema.sql"),
    ),
    (PRESENCE_VERSION, include_str!("presence/schema.sql")),
    (SWITCH_VERSION, include_str!("workflow/fallback/schema.sql")),
    (STOP_VERSION, include_str!("store/stops.sql")),
    (HISTORY_VERSION, include_str!("history/schema.sql")),
    (WATCH_VERSION, include_str!("watch/schema.sql")),
    (STEPS_VERSION, include_str!("store/steps.sql")),
    (WAIT_VERSION, include_str!("limits/wait.sql")),
    (SETTLE_VERSION, include_str!("outcomes.sql")),
    (RECOVERY_VERSION, include_str!("recovery/schema.sql")),
    (CHANGE_SET_VERSION, include_str!("change_set/schema.sql")),
    (TEAM_VERSION, include_str!("team.sql")),
    (HOTFIX_VERSION, include_str!("hotfix/schema.sql")),
    (SPACES_VERSION, include_str!("spaces/schema.sql")),
    (CONTRACTS_VERSION, include_str!("spaces/contracts.sql")),
];

#[derive(Debug, Error)]
pub enum StoreError {
    #[cfg(unix)]
    #[error("solution unavailable or permission changed")]
    Solution,
    #[error("database path must have a parent directory")]
    MissingParent,
    #[error("could not create the state directory: {0}")]
    CreateDirectory(#[source] std::io::Error),
    #[error("SQLite run store: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("unsupported database schema version {0}; expected {SCHEMA_VERSION}")]
    Version(u32),
    #[error("run record: {0}")]
    Run(#[from] RunError),
    #[error("run {0} was not found")]
    NotFound(i64),
    #[cfg(unix)]
    #[error("could not open the execution lock: {0}")]
    OpenLock(#[source] std::io::Error),
    #[cfg(unix)]
    #[error("could not acquire the execution lock: {0}")]
    Lock(#[source] std::fs::TryLockError),
    #[cfg(unix)]
    #[error("an interrupted attempt needs operator recovery before another attempt can start")]
    RecoveryRequired,
    #[cfg(unix)]
    #[error(transparent)]
    Claim(Box<crate::dit::DitError>),
    #[cfg(unix)]
    #[error("worker recovery: {0}")]
    Worker(#[from] crate::isolation::IsolationError),
    #[cfg(unix)]
    #[error(
        "run {0} still holds resources. Verify its processes and retry run recover {0} --confirmed-stopped: {1}"
    )]
    Resources(i64, String),
    #[error("run {0} has been superseded")]
    Superseded(i64),
    #[error("replacement requires the same task and a completed review with open findings")]
    InvalidReplacement,
    #[error("the run is not bound to this DIT issue identity")]
    IssueBinding,
    #[error("run {0} already has a different queue entry; register a new run")]
    QueueMismatch(i64),
    #[error("run {0} already started and cannot be enqueued")]
    QueueStarted(i64),
    #[error("run {0} is managed by the queue; use queue work")]
    QueueManaged(i64),
    #[error("run {0} is not available for dispatch")]
    QueueUnavailable(i64),
    #[error("run {0} is no longer cancellable")]
    NotRunning(i64),
    #[error(
        "worker gone for run {0}. Check its processes before run recover {0} --confirmed-stopped"
    )]
    WorkerGone(i64),
    #[error("queue stopped. Use queue start to allow new dispatches")]
    QueueStopped,
    #[error("run {0} is paused by the operator")]
    QueuePaused(i64),
    #[error("run {0} is not an undispatched queue entry")]
    QueuePauseUnavailable(i64),
    #[cfg(unix)]
    #[error(transparent)]
    Limit(Box<crate::limits::Reached>),
    #[cfg(unix)]
    #[error("{provider} rate limited. {next_step}")]
    Paused {
        provider: String,
        until: i64,
        next_step: &'static str,
    },
    #[cfg(unix)]
    #[error("provider execution: {0}")]
    Execution(#[from] ExecutionError),
}

pub struct Store {
    #[cfg(unix)]
    pub(crate) limits: crate::limits::Limits,
    #[cfg(unix)]
    pub(crate) rule_names: Vec<String>,
    #[cfg(unix)]
    pub(crate) workspace_limits: crate::limits::WorkspaceLimits,
    #[cfg(unix)]
    pub(crate) limits_configured: bool,
    #[cfg(unix)]
    pub(crate) entry_limits: std::collections::BTreeMap<String, crate::limits::Limits>,
    pub(crate) connection: Connection,
    #[cfg(unix)]
    pub(crate) path: PathBuf,
}

#[cfg(unix)]
pub struct LocalLease(File);

#[cfg(unix)]
impl LocalLease {
    pub(crate) fn open(path: &Path) -> Result<Self, StoreError> {
        let file = Self::file(path)?;
        file.try_lock().map_err(StoreError::Lock)?;
        Ok(Self(file))
    }

    pub(crate) fn wait(path: &Path) -> Result<Self, StoreError> {
        let file = Self::file(path)?;
        file.lock().map_err(StoreError::OpenLock)?;
        Ok(Self(file))
    }

    fn file(path: &Path) -> Result<File, StoreError> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(StoreError::OpenLock)
    }
}

#[cfg(unix)]
impl Drop for LocalLease {
    fn drop(&mut self) {
        // A concurrent fork can keep a copy of the descriptor until exec.
        // Unlock now; closing the file remains the fallback if unlocking fails.
        let _ = self.0.unlock();
    }
}

pub(crate) fn attempt_metadata(version: u32) -> (&'static str, &'static str) {
    if version >= PROFILES_VERSION {
        ("m.provider, m.tool_version, m.requested_model, m.reported_model, m.effort, m.prompt_version,
          COALESCE(p.adapter, m.provider), p.permission_profile",
         "LEFT JOIN attempt_models m ON m.attempt_id = a.id
          LEFT JOIN attempt_profiles p ON p.attempt_id = a.id")
    } else if version >= 8 {
        (
            "m.provider, m.tool_version, m.requested_model, m.reported_model, m.effort, m.prompt_version, m.provider, NULL",
            "LEFT JOIN attempt_models m ON m.attempt_id = a.id",
        )
    } else {
        ("NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL", "")
    }
}

#[derive(Serialize)]
pub struct Attempt {
    pub id: i64,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round: Option<u8>,
    pub events: Vec<String>,
    pub provider: String,
    pub adapter: String,
    pub permission_profile: String,
    pub tool_version: String,
    pub requested_model: String,
    pub reported_model: String,
    pub effort: String,
    pub prompt_version: String,
    pub model_mismatch: bool,
    pub usage: Option<crate::audit::UsageReport>,
}

#[cfg(unix)]
pub struct RecordedAttempt {
    pub(crate) id: i64,
    completion: Completion,
}

#[cfg(unix)]
impl RecordedAttempt {
    pub(crate) fn saved_review(id: i64, output: String) -> Self {
        Self {
            id,
            completion: Completion {
                session: String::new(),
                output,
                usage: None,
            },
        }
    }

    #[must_use]
    pub fn output(&self) -> &str {
        &self.completion.output
    }
}

#[cfg(unix)]
#[derive(Clone, Copy)]
pub(crate) struct RoundMarker {
    pub number: u8,
    pub start: bool,
}

#[cfg(unix)]
pub(crate) enum AttemptKind {
    Compatibility,
    Solutions(Vec<crate::solutions::Receipt>),
    Settle(Vec<String>),
    Role,
    Plan,
    Report,
}

#[cfg(unix)]
pub(crate) struct PreparedCall<'a> {
    pub id: RunId,
    pub request: &'a Request<'a>,
    pub project: &'a Path,
    pub selection: Option<&'a ModelSelection>,
    pub agent: Option<&'a crate::agent::Agent>,
    pub templates: Vec<crate::context::TemplateIdentity>,
    pub round: Option<RoundMarker>,
    pub kind: AttemptKind,
    pub review_pass: Option<String>,
    pub version: &'a str,
    pub invocation: Result<crate::provider::Invocation, ExecutionError>,
}

#[cfg(unix)]
pub(crate) struct AttemptOptions<'a> {
    pub project: &'a Path,
    pub selection: Option<&'a ModelSelection>,
    pub agent: Option<&'a crate::agent::Agent>,
    pub templates: Vec<crate::context::TemplateIdentity>,
    pub round: Option<RoundMarker>,
    pub kind: AttemptKind,
    pub review_pass: Option<String>,
    pub verify_claim: &'a dyn Fn() -> Result<(), crate::dit::DitError>,
}

#[cfg(unix)]
fn safe_summary(text: &str, redactor: &Redactor) -> Option<String> {
    if text.is_empty() || text.len() > 256 || text.chars().any(char::is_control) {
        return None;
    }
    let summary = redactor.text(text);
    (summary.len() <= 256).then_some(summary)
}

#[cfg(unix)]
fn safe_label(value: &str, redactor: &Redactor) -> bool {
    !Path::new(value).is_absolute() && redactor.text(value) == value
}

#[cfg(unix)]
fn file_summary(checkout: &Path, value: &str, redactor: &Redactor) -> Option<String> {
    use std::path::Component;
    let path = Path::new(value);
    let root = checkout.canonicalize().ok()?;
    let relative = if path.is_absolute() {
        path.strip_prefix(&root)
            .or_else(|_| path.strip_prefix(checkout))
            .ok()?
    } else {
        path
    };
    // Reject symlinks, including dangling links. New and deleted files can
    // have missing components, so canonicalizing just the final path is unsafe.
    let mut current = root;
    let mut name = PathBuf::new();
    for part in relative.components() {
        if part == Component::CurDir {
            continue;
        }
        let Component::Normal(component) = part else {
            return None;
        };
        name.push(component);
        if name.as_os_str().len() > 256 {
            return None;
        }
        current.push(component);
        match current.symlink_metadata() {
            Ok(info) if !info.is_symlink() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return None,
        }
    }
    let text = name.to_str()?;
    if text.contains(['\\', ':']) {
        return None;
    }
    safe_summary(text, redactor)
}

#[cfg(unix)]
pub(crate) fn append_event(
    db: &Connection,
    attempt: i64,
    name: &'static str,
    summary: Option<&str>,
) -> rusqlite::Result<()> {
    insert_event(db, attempt, name, summary).map(|_| ())
}

#[cfg(unix)]
pub(crate) fn insert_event(
    db: &Connection,
    attempt: i64,
    name: &'static str,
    summary: Option<&str>,
) -> rusqlite::Result<Option<i64>> {
    // Reserve the last slot for the approval transition and leave room for
    // gate pairs even if provider output exhausted its own budget.
    let inserted = db.execute(
        "INSERT INTO attempt_events (attempt_id, name)
         SELECT ?1, ?2 WHERE (SELECT count(*) FROM attempt_events WHERE attempt_id = ?1) < 767",
        params![attempt, name],
    )?;
    if inserted == 0 {
        return Ok(None);
    }
    let id = db.last_insert_rowid();
    if let Some(summary) = summary {
        db.execute(
            "INSERT INTO event_details(event_id,summary) VALUES (?1,?2)",
            params![id, summary],
        )?;
    }
    Ok(Some(id))
}

#[cfg(unix)]
fn record_markers(
    tx: &Connection,
    attempt: i64,
    round: Option<RoundMarker>,
    agent: Option<&crate::context::AgentIdentity>,
    review_pass: Option<&str>,
) -> rusqlite::Result<()> {
    // Commit the round with the running attempt, before the provider can start.
    if let Some(round) = round {
        tx.execute(
            "INSERT INTO attempt_events (attempt_id, name) VALUES (?1, ?2)",
            params![attempt, format!("round_{}", round.number)],
        )?;
        if round.start {
            // A new provider attempt can belong to the same interrupted round.
            let retry: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM attempts a JOIN attempt_events e ON e.attempt_id=a.id
                    WHERE a.id=(SELECT max(id) FROM attempts WHERE id<?1
                        AND run_id=(SELECT run_id FROM attempts WHERE id=?1))
                    AND a.role='implement' AND a.status='recovered' AND e.name=?2
                )",
                params![attempt, format!("round_{}", round.number)],
                |row| row.get(0),
            )?;
            if !retry {
                append_event(tx, attempt, "round_started", None)?;
            }
        }
    }
    if let Some(agent) = agent {
        let identity = serde_json::to_string(agent)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        append_event(tx, attempt, "agent", Some(&identity))?;
    }
    if let Some(pass) = review_pass {
        append_event(tx, attempt, "review_pass", Some(pass))?;
    }
    Ok(())
}

#[cfg(unix)]
#[derive(Default)]
struct Progress {
    account: String,
    rate_limited: bool,
    pending_limit: Option<crate::provider::Role>,
    previous: Option<(&'static str, Option<String>)>,
    count: usize,
}

#[cfg(unix)]
impl Progress {
    fn observe(
        &mut self,
        store: &Store,
        attempt: i64,
        request: &Request<'_>,
        redactor: &Redactor,
        event: supervisor::Observation<'_>,
    ) -> Result<(), ExecutionError> {
        let forbidden = request.role == crate::provider::Role::Review
            && matches!(event.name, "editing" | "running_command");
        if forbidden {
            // Reserve the violation even after the routine progress budget is exhausted.
            let path = event
                .path
                .and_then(|path| file_summary(request.checkout, path, redactor));
            append_event(&store.connection, attempt, event.name, path.as_deref())
                .map_err(|error| ExecutionError::Record(Box::new(error)))?;
            return Err(crate::provider::ProviderError::ReviewOperation.into());
        }
        self.record(store, attempt, request, redactor, event)
            .map_err(|error| ExecutionError::Record(Box::new(error)))
    }

    fn record(
        &mut self,
        store: &Store,
        attempt: i64,
        request: &Request<'_>,
        redactor: &Redactor,
        event: supervisor::Observation<'_>,
    ) -> rusqlite::Result<()> {
        // Allow a round marker, terminal report, 256 gate pairs and approval
        // within the 768-event limit even on a busy implementation attempt.
        const ROUTINE_LIMIT: usize = 253;
        let terminal = matches!(
            event.name,
            "provider_completed" | "provider_failed" | "rate_limited"
        );
        if self.count >= ROUTINE_LIMIT && !terminal {
            return Ok(());
        }
        let summary = event
            .path
            .and_then(|path| file_summary(request.checkout, path, redactor));
        let current = (event.name, summary);
        let duplicate = self.previous.as_ref() == Some(&current) && event.usage.is_none();
        if duplicate && event.reset.is_none() {
            return Ok(());
        }
        let tx = store.connection.unchecked_transaction()?;
        if !duplicate {
            append_event(&tx, attempt, event.name, current.1.as_deref())?;
        }
        // A rejection notice starts the short pause. Only a failed call opens a wait.
        if event.name == "rate_limited" && !self.rate_limited {
            crate::limits::backoff(
                &tx,
                &self.account,
                crate::limits::clock(&tx)?,
                event.at_least,
            )?;
            self.rate_limited = true;
            self.pending_limit = Some(request.role);
        }
        if let (Some(reset), Some(role)) = (event.reset, self.pending_limit) {
            crate::limits::wait::limited_attempt(
                &tx,
                &self.account,
                attempt,
                role,
                event.at_least,
                reset,
            )?;
            self.pending_limit = None;
        }
        // Save the report before waiting for process exit or cancellation.
        if let Some(usage) = event.usage {
            let count = |value: Option<u64>| value.and_then(|count| i64::try_from(count).ok());
            tx.execute(
                "UPDATE attempt_usage SET source='reported', input_tokens=?2, cached_input_tokens=?3,
                 output_tokens=?4, reasoning_tokens=?5, cost_usd=?6,
                 cost_source=CASE WHEN ?6 IS NOT NULL THEN 'estimated' END
                 WHERE attempt_id=?1",
                params![
                    attempt,
                    count(usage.input_tokens),
                    count(usage.cached_input_tokens),
                    count(usage.output_tokens),
                    count(usage.reasoning_tokens),
                    usage.cost_usd,
                ],
            )?;
        }
        if let Some(model) = event.model.filter(|value| safe_label(value, redactor)) {
            tx.execute(
                "UPDATE attempt_models SET reported_model = ?2 WHERE attempt_id = ?1",
                params![attempt, model],
            )?;
        }
        tx.commit()?;
        self.previous = Some(current);
        self.count += usize::from(!duplicate);
        Ok(())
    }
}

#[cfg(unix)]
#[derive(Default, Clone, Copy)]
pub(crate) struct StepResult {
    pub result: Option<&'static str>,
    pub duration_ms: Option<i64>,
}

impl Store {
    #[cfg(unix)]
    pub(crate) fn gate_event(
        &self,
        run: RunId,
        name: &'static str,
        gate: &str,
    ) -> Result<(), StoreError> {
        self.gate_checkpoint(run, name, gate, StepResult::default(), None)
    }

    #[cfg(unix)]
    pub(crate) fn gate_checkpoint(
        &self,
        run: RunId,
        name: &'static str,
        gate: &str,
        outcome: StepResult,
        receipt: Option<(&str, &str)>,
    ) -> Result<(), StoreError> {
        crate::safety::event();
        let summary = safe_summary(gate, &Redactor::for_process());
        let tx =
            rusqlite::Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let Some(attempt) = tx
            .query_row(
                "SELECT id FROM attempts WHERE run_id = ?1 ORDER BY id DESC LIMIT 1",
                [run.get()],
                |row| row.get(0),
            )
            .optional()?
        else {
            let position: Option<i64> = tx
                .query_row(
                    "INSERT INTO initial_waits(run_id,position,summary)
                 SELECT ?1, count(*)+1, ?2 FROM initial_waits WHERE run_id=?1 HAVING count(*) < 256
                 RETURNING position",
                    params![run.get(), summary],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(position) = position
                && name != "resource_wait"
            {
                tx.execute(
                    "INSERT INTO initial_steps(run_id,position,name,result,duration_ms)
                     VALUES(?1,?2,?3,?4,?5)",
                    params![
                        run.get(),
                        position,
                        name,
                        outcome.result,
                        outcome.duration_ms
                    ],
                )?;
            }
            tx.commit()?;
            return Ok(());
        };
        if let Some(event) = insert_event(&tx, attempt, name, summary.as_deref())?
            && (outcome.result.is_some() || outcome.duration_ms.is_some())
        {
            tx.execute(
                "INSERT INTO event_results(event_id,result,duration_ms) VALUES(?1,?2,?3)",
                params![event, outcome.result, outcome.duration_ms],
            )?;
        }
        if let Some((key, hash)) = receipt {
            tx.execute(
                "UPDATE run_checkpoints SET receipts=json_set(receipts,?2,?3) WHERE run_id=?1",
                params![run.get(), key, hash],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn state_dir(&self) -> Result<&Path, StoreError> {
        self.path.parent().ok_or(StoreError::MissingParent)
    }

    /// Open the database and apply pending schema migrations.
    ///
    /// # Errors
    /// Returns an error for an inaccessible state directory or unsupported schema.
    pub fn open_for_write(path: &Path) -> Result<Self, StoreError> {
        let parent = path.parent().ok_or(StoreError::MissingParent)?;
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(parent)
            .map_err(StoreError::CreateDirectory)?;

        let existing = path.exists();
        let connection = Connection::open(path)?;
        Self::migrate(connection, path, existing)
    }

    pub(crate) fn migrate(
        mut connection: Connection,
        path: &Path,
        existing: bool,
    ) -> Result<Self, StoreError> {
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "foreign_keys", true)?;
        let migration = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = schema_version(&migration)?;
        match version {
            0 => {
                migration.execute_batch(
                    "CREATE TABLE runs (
                        id INTEGER PRIMARY KEY,
                        tracker TEXT NOT NULL,
                        issue INTEGER NOT NULL CHECK(issue > 0 AND issue <= 4294967295),
                        status TEXT NOT NULL
                    ) STRICT;",
                )?;
            }
            1..=SCHEMA_VERSION => {}
            other => return Err(StoreError::Version(other)),
        }
        if version < 2 {
            migration.execute_batch(
                "CREATE TABLE attempts (
                    id INTEGER PRIMARY KEY,
                    run_id INTEGER NOT NULL REFERENCES runs(id),
                    status TEXT NOT NULL,
                    started_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                    finished_at TEXT
                ) STRICT;
                CREATE INDEX attempts_by_run ON attempts (run_id);
                CREATE TABLE attempt_events (
                    id INTEGER PRIMARY KEY,
                    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
                    name TEXT NOT NULL,
                    observed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                ) STRICT;
                CREATE INDEX events_by_attempt ON attempt_events (attempt_id);",
            )?;
        }
        if version < 3 {
            migration.execute_batch(
                "ALTER TABLE attempts ADD COLUMN role TEXT;
                CREATE TABLE reviews (
                    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
                    attempt_id INTEGER NOT NULL UNIQUE REFERENCES attempts(id),
                    revision TEXT NOT NULL,
                    environment TEXT NOT NULL,
                    policy TEXT NOT NULL,
                    worktree TEXT NOT NULL,
                    findings INTEGER NOT NULL CHECK(findings >= 0)
                ) STRICT;
                CREATE TABLE approvals (
                    run_id INTEGER NOT NULL REFERENCES runs(id),
                    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
                    revision TEXT NOT NULL,
                    policy TEXT NOT NULL,
                    operator TEXT NOT NULL,
                    recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                    PRIMARY KEY (run_id, attempt_id)
                ) STRICT;",
            )?;
        }
        if version < 4 {
            migration.execute_batch(
                "CREATE TABLE run_coordination (
                    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
                    issue_id TEXT,
                    predecessor INTEGER UNIQUE REFERENCES runs(id),
                    publication_key TEXT UNIQUE,
                    published_at TEXT
                ) STRICT;",
            )?;
        }
        if version < 5 {
            migration.execute_batch(
                "ALTER TABLE run_coordination ADD COLUMN completion_required INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE run_coordination ADD COLUMN completion_revision TEXT;",
            )?;
        }
        for &(introduced, schema) in ADDED_TABLES {
            // Early slot and dependency stores also used version 15.
            // Replay the provider tables without replacing existing data.
            if version < introduced || (version == LIMITS_VERSION && introduced == version) {
                migration.execute_batch(schema)?;
            }
        }
        migrate_space_columns(&migration, version)?;
        crate::history::initialize(&migration, version, existing)?;
        migration.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        migration.commit()?;
        Ok(Self::new(connection, path))
    }

    /// Open existing run history without migrating or creating the database.
    ///
    /// # Errors
    /// Returns an error if the database cannot be read or its version is unsupported.
    pub fn open_for_read(path: &Path) -> Result<Self, StoreError> {
        Self::open_read_only(path, OpenFlags::empty())
    }

    #[cfg(unix)]
    pub(crate) fn open_for_cleanup(path: &Path) -> Result<Self, StoreError> {
        Self::open_read_only(path, OpenFlags::SQLITE_OPEN_NOFOLLOW)
    }

    fn open_read_only(path: &Path, options: OpenFlags) -> Result<Self, StoreError> {
        let connection = read_only(path, options)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let version = schema_version(&connection)?;
        if !(1..=SCHEMA_VERSION).contains(&version) {
            return Err(StoreError::Version(version));
        }
        Ok(Self::new(connection, path))
    }

    fn new(connection: Connection, path: &Path) -> Self {
        #[cfg(not(unix))]
        let _ = path;
        Self {
            connection,
            #[cfg(unix)]
            path: path.to_path_buf(),
            #[cfg(unix)]
            limits: crate::limits::Limits::default(),
            #[cfg(unix)]
            rule_names: Vec::new(),
            #[cfg(unix)]
            workspace_limits: crate::limits::WorkspaceLimits::default(),
            #[cfg(unix)]
            limits_configured: false,
            #[cfg(unix)]
            entry_limits: std::collections::BTreeMap::new(),
        }
    }

    /// Register a run linked to a DIT task.
    ///
    /// # Errors
    /// Returns a database error if the run cannot be created.
    pub fn register(&self, task: TaskRef) -> Result<Run, StoreError> {
        let status = RunStatus::Registered;
        let id = self.connection.query_row(
            "INSERT INTO runs (tracker, issue, status) VALUES (?1, ?2, ?3) RETURNING id",
            params![task.tracker(), task.issue().get(), status.as_str()],
            |row| row.get(0),
        )?;
        Ok(Run {
            id: RunId::new(id)?,
            task,
            status,
        })
    }

    /// Load a run and its DIT reference.
    ///
    /// # Errors
    /// Returns an error if the run does not exist or its record cannot be read.
    pub fn run(&self, id: RunId) -> Result<Run, StoreError> {
        let (tracker, issue, status): (String, _, String) = self
            .connection
            .query_row(
                "SELECT tracker, issue, status FROM runs WHERE id = ?1",
                [id.get()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(StoreError::NotFound(id.get()))?;
        Ok(Run {
            id,
            task: TaskRef::new(tracker, issue)?,
            status: status.parse()?,
        })
    }

    /// Load attempt outcomes and normalized event names for an existing run.
    ///
    /// # Errors
    /// Returns an error if the run or its attempt history cannot be read.
    pub fn attempts(&self, id: RunId) -> Result<Vec<Attempt>, StoreError> {
        self.run(id)?;
        let version = schema_version(&self.connection)?;
        if version == 1 {
            return Ok(Vec::new());
        }
        let (metadata, joins) = attempt_metadata(version);
        let mut attempts = self.connection.prepare(&format!(
            "SELECT a.id, a.status, a.started_at, a.finished_at, {metadata}
             FROM attempts a {joins} WHERE a.run_id = ?1 ORDER BY a.id"
        ))?;
        let mut events = self
            .connection
            .prepare("SELECT name FROM attempt_events WHERE attempt_id = ?1
                      AND name NOT IN ('gate_started', 'gate_finished', 'baseline_started', 'baseline_finished', 'resource_acquired', 'approval_requested') ORDER BY id")?;
        let mut rows = attempts.query([id.get()])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let attempt_id: i64 = row.get(0)?;
            let names: Vec<String> = events
                .query_map([attempt_id], |event| event.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let text = |index| {
                row.get::<_, Option<String>>(index)
                    .map(|value| value.unwrap_or_else(|| "unknown".to_owned()))
            };
            let requested_model = text(6)?;
            let reported_model = text(7)?;
            let model_mismatch = requested_model != "unknown"
                && reported_model != "unknown"
                && requested_model != reported_model;
            result.push(Attempt {
                id: attempt_id,
                status: row.get(1)?,
                started_at: row.get(2)?,
                finished_at: row.get(3)?,
                round: names
                    .iter()
                    .find_map(|name| name.strip_prefix("round_")?.parse().ok()),
                events: names,
                provider: text(4)?,
                tool_version: text(5)?,
                requested_model,
                reported_model,
                effort: text(8)?,
                prompt_version: text(9)?,
                adapter: text(10)?,
                permission_profile: text(11)?,
                model_mismatch,
                usage: crate::audit::attempt_usage(&self.connection, version, attempt_id)?,
            });
        }
        Ok(result)
    }

    #[cfg(unix)]
    pub(crate) fn set_status(&self, id: RunId, status: RunStatus) -> Result<(), StoreError> {
        let updated = self.connection.execute(
            "UPDATE runs SET status = ?1 WHERE id = ?2",
            params![status.as_str(), id.get()],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound(id.get()));
        }
        Ok(())
    }

    /// Execute one provider attempt and persist its sanitized event history.
    ///
    /// # Errors
    /// Returns an error for unavailable execution ownership, provider failure, or persistence failure.
    #[cfg(unix)]
    pub fn execute(
        &self,
        id: RunId,
        adapter: &mut impl Adapter,
        request: &Request<'_>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<RecordedAttempt, StoreError> {
        self.execute_selected(id, adapter, request, timeout, cancel, None)
    }

    #[cfg(unix)]
    pub(crate) fn execute_selected(
        &self,
        id: RunId,
        adapter: &mut impl Adapter,
        request: &Request<'_>,
        timeout: Duration,
        cancel: &AtomicBool,
        selection: Option<&ModelSelection>,
    ) -> Result<RecordedAttempt, StoreError> {
        let _watch = supervisor::watch_run(self, id, cancel)?;
        self.execute_round(
            id,
            adapter,
            request,
            timeout,
            cancel,
            AttemptOptions {
                project: request.checkout,
                selection,
                agent: None,
                templates: Vec::new(),
                round: None,
                kind: AttemptKind::Role,
                review_pass: None,
                verify_claim: &|| Ok(()),
            },
        )
    }

    #[cfg(unix)]
    pub(crate) fn execute_round(
        &self,
        id: RunId,
        adapter: &mut impl Adapter,
        request: &Request<'_>,
        timeout: Duration,
        cancel: &AtomicBool,
        AttemptOptions {
            project,
            selection,
            agent,
            templates,
            round,
            kind,
            review_pass,
            verify_claim,
        }: AttemptOptions<'_>,
    ) -> Result<RecordedAttempt, StoreError> {
        let _scope = crate::safety::for_store(self)?;
        crate::safety::check().map_err(|_| ExecutionError::Cancelled)?;
        let _lock = self.lock_attempt(id)?;
        let provider = adapter.account();
        self.check_pause(provider, crate::limits::clock(&self.connection)?)?;
        crate::limits::check_usage(adapter.provider(), &self.project_limits(project)?)?;
        let capabilities = crate::provider::probe_for_run(adapter, timeout, cancel);
        // A claim can change hands during a slow sign-in probe.
        if capabilities.is_ok() {
            verify_claim().map_err(|error| StoreError::Claim(Box::new(error)))?;
        }
        let version = capabilities
            .as_ref()
            .map_or_else(|_| String::new(), |value| value.version.clone());
        if let AttemptKind::Solutions(items) = &kind {
            crate::solutions::verify(self, project, items).map_err(|_| StoreError::Solution)?;
        }
        let invocation = capabilities.and_then(|value| {
            value.require(request.role)?;
            if let Some(selection) = selection {
                selection.check_version(&value.version)?;
            }
            Ok(adapter.prepare_probed(request, selection, false)?)
        });
        self.execute_prepared(
            adapter,
            timeout,
            cancel,
            PreparedCall {
                id,
                request,
                project,
                selection,
                agent,
                templates,
                round,
                kind,
                review_pass,
                version: &version,
                invocation,
            },
        )
    }

    #[cfg(unix)]
    fn reserve_call(
        &self,
        adapter: &dyn Adapter,
        timeout: Duration,
        redactor: &Redactor,
        reservation: Option<crate::limits::Reservation>,
        PreparedCall {
            id,
            request,
            project,
            selection,
            agent,
            templates,
            round,
            kind,
            review_pass,
            version,
            invocation,
        }: &PreparedCall<'_>,
    ) -> Result<(i64, bool), StoreError> {
        crate::safety::check().map_err(|_| ExecutionError::Cancelled)?;

        let tool_version = safe_identifier(version)
            .filter(|value| safe_label(value, redactor))
            .unwrap_or("unknown");
        let provider = adapter.provider_id();
        let project_id = crate::spaces::identity(&self.connection, project)?;
        let compatibility = matches!(kind, AttemptKind::Compatibility);
        let role = match kind {
            AttemptKind::Compatibility => "compatibility",
            AttemptKind::Role | AttemptKind::Solutions(_) | AttemptKind::Settle(_) => {
                request.role.as_str()
            }
            AttemptKind::Plan => "plan",
            AttemptKind::Report => "report",
        };
        let tx = match reservation {
            Some(value) => self.reserve_admission(*id, &project_id, adapter, Some(value))?,
            None => self.admission(*id, &project_id, adapter)?,
        };
        self.attempt_stop(*id, None)?;
        let attempt: i64 = tx.query_row(
            "INSERT INTO attempts (run_id, status, role) VALUES (?1, 'running', ?2) RETURNING id",
            params![id.get(), role],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO attempt_usage(attempt_id, project) VALUES (?1, ?2)",
            params![attempt, project_id],
        )?;
        tx.execute(
            "INSERT INTO attempt_timeouts(attempt_id, timeout_seconds) VALUES (?1, ?2)",
            (
                attempt,
                i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
            ),
        )?;
        record_markers(
            &tx,
            attempt,
            *round,
            agent.map(crate::agent::Agent::identity).as_ref(),
            review_pass.as_deref(),
        )?;
        if let AttemptKind::Settle(ids) = kind {
            crate::outcomes::reserve(&tx, attempt, ids)?;
        }
        if let AttemptKind::Solutions(items) = kind {
            crate::solutions::verify(self, project, items).map_err(|_| StoreError::Solution)?;
            if invocation.is_ok() {
                crate::solutions::record(&tx, attempt, items)?;
            }
        }
        for template in templates {
            let identity = serde_json::to_string(template)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            append_event(&tx, attempt, "prompt_template", Some(&identity))?;
        }
        tx.execute(
            "INSERT INTO attempt_models (attempt_id, provider, tool_version, requested_model, effort, prompt_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![attempt, provider,
                tool_version, selection.map_or("unknown", |profile| profile.model.as_str()),
                selection.and_then(|profile| profile.effort.as_deref()).unwrap_or("unknown"),
                crate::context::PROMPT_VERSION],
        )?;
        tx.execute(
            "INSERT INTO attempt_profiles (attempt_id, adapter, permission_profile) VALUES (?1, ?2, ?3)",
            params![attempt, adapter.adapter_name(),
                adapter.permission_profile(compatibility)],
        )?;
        if let Some(value) = reservation {
            let data = serde_json::to_string(&value)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
            append_event(&tx, attempt, "review_reservation", Some(&data))?;
        }
        let switched = crate::workflow::fallback::mark_started(&tx, *id, role, provider, attempt)?;
        tx.commit()?;
        Ok((attempt, switched))
    }

    #[cfg(unix)]
    pub(crate) fn execute_prepared(
        &self,
        adapter: &mut dyn Adapter,
        timeout: Duration,
        cancel: &AtomicBool,
        call: PreparedCall<'_>,
    ) -> Result<RecordedAttempt, StoreError> {
        let redactor = Redactor::for_process();
        let mut permit = adapter
            .local_model()
            .then(|| crate::workflow::slots::local_permit(self, call.id))
            .transpose()?;
        let (attempt, switched) = self.reserve_call(adapter, timeout, &redactor, None, &call)?;
        let PreparedCall {
            id,
            request,
            selection,
            agent,
            templates,
            kind,
            invocation,
            project,
            ..
        } = call;
        let mut started = false;
        // Reserve space for the identity, broker calls and one over-limit
        // refusal without displacing terminal, gate or approval events.
        let server = agent.and_then(|a| a.grant.server.as_ref());
        let audit = crate::extensions::broker::Audit {
            database: &self.path,
            attempt,
            agent: agent.map_or("", crate::agent::Agent::id),
        };
        let mut progress = Progress {
            account: adapter.account().to_owned(),
            count: usize::from(switched)
                + usize::from(agent.is_some())
                + templates.len()
                + server.map_or(0, crate::extensions::Server::event_budget),
            ..Progress::default()
        };
        let mut outcome = invocation.and_then(|invocation| {
            if let Some(agent) = agent {
                agent
                    .grant
                    .verify_project(project)
                    .map_err(std::io::Error::other)?;
            }
            crate::extensions::broker::run(server, &audit, cancel, invocation, |invocation| {
                if let Some(agent) = agent {
                    agent.grant.guidance().map_err(std::io::Error::other)?;
                }
                supervisor::execute_observed(
                    adapter,
                    invocation,
                    timeout,
                    cancel,
                    selection
                        .filter(|_| matches!(kind, AttemptKind::Compatibility))
                        .map(supervisor::Diagnostic::Compatibility),
                    &mut started,
                    |event| progress.observe(self, attempt, request, &redactor, event),
                )
            })
        });
        if let Some(slot) = &mut permit {
            slot.retain = matches!(outcome, Err(ExecutionError::Cleanup { .. }));
        }
        if outcome.is_err()
            && !matches!(outcome, Err(ExecutionError::Cleanup { .. }))
            && crate::safety::check().is_err()
        {
            outcome = Err(ExecutionError::Cancelled);
        }
        self.finish_attempt(id, attempt, adapter, started, &progress, &outcome)?;
        Ok(RecordedAttempt {
            id: attempt,
            completion: outcome?,
        })
    }

    #[cfg(unix)]
    fn finish_attempt(
        &self,
        id: RunId,
        attempt: i64,
        adapter: &dyn Adapter,
        started: bool,
        progress: &Progress,
        outcome: &Result<Completion, ExecutionError>,
    ) -> Result<(), StoreError> {
        let provider = adapter.account();
        let limits = self.run_limits(id)?;
        let metered = !limits.is_empty() || adapter.extra_limits().is_some();
        let status = match outcome {
            _ if !started && metered => "not_started",
            Ok(_) => "completed",
            Err(ExecutionError::TimedOut) => "timed_out",
            Err(ExecutionError::Cancelled) => "cancelled",
            Err(ExecutionError::Cleanup { .. }) => "interrupted",
            Err(_) => "failed",
        };
        let finished = self.connection.unchecked_transaction()?;
        let owner_stop = status == "cancelled" && crate::safety::check().is_err();
        if owner_stop {
            append_event(&finished, attempt, "owner_stopped", None)?;
        } else if outcome.is_err() {
            append_event(&finished, attempt, "error", Some(status))?;
        }
        finished.execute(
            "UPDATE attempts SET status = ?1, finished_at = CURRENT_TIMESTAMP WHERE id = ?2",
            params![status, attempt],
        )?;
        if let Err(error) = outcome {
            self.attempt_stop(id, Some(error))?;
        }
        if started && !owner_stop && metered {
            Self::note_missing_usage(&limits, &finished, id, attempt, adapter.extra_limits())?;
        }
        if outcome.is_ok() && !progress.rate_limited {
            finished.execute(
                "DELETE FROM provider_pauses WHERE provider=?1 AND until_time<=unixepoch()",
                [provider],
            )?;
        }
        let limited = progress.rate_limited
            && outcome.as_ref().is_err_and(|error| {
                !matches!(
                    error,
                    ExecutionError::Cleanup { .. } | ExecutionError::Cancelled
                )
            });
        if limited && let Some(role) = progress.pending_limit {
            crate::limits::wait::limited_attempt(
                &finished,
                provider,
                attempt,
                role,
                0,
                crate::limits::wait::Reset::default(),
            )?;
        }
        finished.commit()?;
        if limited {
            self.check_pause(provider, crate::limits::clock(&self.connection)?)?;
        }
        Ok(())
    }

    /// Clear a run's restart hold after the operator has confirmed its processes stopped.
    ///
    /// # Errors
    /// Returns an error if the run cannot be read, locked, or updated.
    #[cfg(unix)]
    pub fn confirm_stopped(&self, id: RunId) -> Result<usize, StoreError> {
        self.confirm_stopped_with_worker(id, None)
    }

    /// Remove the run's recorded containers before clearing its restart hold.
    ///
    /// # Errors
    /// Returns an error if the run cannot be locked, cleaned up, or updated.
    #[cfg(unix)]
    pub fn confirm_stopped_with_worker(
        &self,
        id: RunId,
        config: Option<&crate::isolation::WorkerConfig>,
    ) -> Result<usize, StoreError> {
        self.run(id)?;
        let _workflow = self.lock_workflow(id)?;
        crate::history::recovery(self, id, "recover", || {
            let _lock = self.lock_and_reconcile(id)?;
            let cleaned = self.clean_stopped(id, config)?;
            let phase = self.connection.execute(
                "UPDATE runs SET status = 'recovered' WHERE id = ?1
             AND (status IN ('implementing', 'checking', 'reviewing', 'interrupted') OR
                  (status = 'registered' AND EXISTS (
                     SELECT 1 FROM queue_entries WHERE run_id = ?1 AND dispatched = 1
                  )))",
                [id.get()],
            )?;
            Ok(cleaned.max(phase))
        })
    }

    #[cfg(unix)]
    pub(crate) fn clean_stopped(
        &self,
        id: RunId,
        config: Option<&crate::isolation::WorkerConfig>,
    ) -> Result<usize, StoreError> {
        let state = self.state_dir()?;
        let worker = crate::isolation::Worker::recover(state, id, config)?;
        let resources = crate::workflow::slots::cleanup(self, id, None)?;
        let preview = self.stop_preview(id)?;
        let cleaned = worker || resources || preview;
        let tx = self.connection.unchecked_transaction()?;
        let attempts = tx.execute(
            "UPDATE attempts SET status = 'recovered' WHERE run_id = ?1 AND status = 'interrupted'",
            [id.get()],
        )?;
        if attempts > 0 {
            self.attempt_stop(id, None)?;
        }
        tx.commit()?;
        Ok(attempts.max(usize::from(cleaned)))
    }

    /// Hold the run's local lease across the full workflow or publication.
    ///
    /// # Errors
    /// Returns an error if another operation owns the lease or the lock cannot be opened.
    #[cfg(unix)]
    pub fn lock_workflow(&self, id: RunId) -> Result<LocalLease, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        LocalLease::open(&db.with_extension(format!("run-{}.lock", id.get())))
    }

    /// Check an existing workflow lease without creating or following a lock file.
    #[cfg(unix)]
    pub(crate) fn lock_existing_workflow(&self, id: RunId) -> Result<LocalLease, StoreError> {
        use std::os::unix::fs::OpenOptionsExt;

        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(self.path.with_extension(format!("run-{}.lock", id.get())))
            .map_err(StoreError::OpenLock)?;
        if !file.metadata().map_err(StoreError::OpenLock)?.is_file() {
            return Err(StoreError::OpenLock(std::io::Error::other(
                "workflow lease is not a regular file",
            )));
        }
        file.try_lock().map_err(StoreError::Lock)?;
        Ok(LocalLease(file))
    }

    /// Hold the local worker lease for one queue pass.
    ///
    /// # Errors
    /// Returns an error if another worker owns the queue or the lease cannot be opened.
    #[cfg(unix)]
    pub fn lock_queue(&self) -> Result<LocalLease, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        LocalLease::open(&db.with_extension("queue.lock"))
    }

    /// Check whether a local queue worker currently owns the state directory.
    ///
    /// # Errors
    /// Returns an error if the existing worker lease cannot be inspected.
    #[cfg(unix)]
    pub fn queue_worker_active(&self) -> Result<bool, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        Self::lease_active(&db.with_extension("queue.lock"))
    }

    #[cfg(unix)]
    pub(crate) fn lease_active(path: &Path) -> Result<bool, StoreError> {
        let lock = match File::open(path) {
            Ok(lock) => lock,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(StoreError::OpenLock(error)),
        };
        match lock.try_lock_shared() {
            Ok(()) => {
                lock.unlock().map_err(StoreError::OpenLock)?;
                Ok(false)
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(error) => Err(StoreError::Lock(error)),
        }
    }

    /// Serialize local DIT identity reads during catalog import and manual enqueue.
    ///
    /// # Errors
    /// Returns an error if the intake lease cannot be opened or acquired.
    #[cfg(unix)]
    pub fn lock_intake(&self) -> Result<LocalLease, StoreError> {
        let db = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        LocalLease::wait(&db.with_extension("intake.lock"))
    }

    #[cfg(unix)]
    pub(crate) fn lock_attempt(&self, id: RunId) -> Result<LocalLease, StoreError> {
        self.run(id)?;
        let lock = self.lock_and_reconcile(id)?;
        let interrupted: bool = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM attempts WHERE run_id = ?1 AND status = 'interrupted')",
            [id.get()],
            |row| row.get(0),
        )?;
        if interrupted {
            return Err(StoreError::RecoveryRequired);
        }
        Ok(lock)
    }

    #[cfg(unix)]
    pub(crate) fn lock_and_reconcile(&self, id: RunId) -> Result<LocalLease, StoreError> {
        let path = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        let lock = LocalLease::open(&path.with_extension(format!("attempt-{}.lock", id.get())))?;
        self.reconcile_attempts(id)?;
        Ok(lock)
    }

    pub(crate) fn lock_orcargo(&self) -> Result<LocalLease, StoreError> {
        let path = self.path.canonicalize().map_err(StoreError::OpenLock)?;
        LocalLease::open(&path.with_extension("orcargo.lock"))
    }
}

/// Open for reading, also when the last writer was killed during a commit.
///
/// `SQLite` must then roll back the interrupted transaction first, and a
/// read-only connection cannot. Without this step a stopped run could be
/// neither shown nor resumed until another command happened to write.
pub(crate) fn read_only(path: &Path, options: OpenFlags) -> rusqlite::Result<Connection> {
    let open = |mode| -> rusqlite::Result<Connection> {
        let connection = Connection::open_with_flags(path, mode | options)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        schema_version(&connection)?;
        Ok(connection)
    };
    match open(OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.extended_code.get() == rusqlite::ffi::SQLITE_READONLY_ROLLBACK =>
        {
            drop(open(OpenFlags::SQLITE_OPEN_READ_WRITE)?);
            open(OpenFlags::SQLITE_OPEN_READ_ONLY)
        }
        result => result,
    }
}

fn migrate_space_columns(migration: &Connection, version: u32) -> rusqlite::Result<()> {
    if version < SIGN_INS_VERSION
        && !migration
            .prepare("SELECT 1 FROM pragma_table_info('spaces') WHERE name='sign_in'")?
            .exists([])?
    {
        migration.execute_batch(include_str!("spaces/sign_in.sql"))?;
    }
    if version < CONTRACTS_VERSION
        && !migration
            .prepare("SELECT 1 FROM pragma_table_info('space_connections') WHERE name='contracts'")?
            .exists([])?
    {
        migration.execute_batch(include_str!("spaces/contracts_column.sql"))?;
    }
    Ok(())
}

pub(crate) fn schema_version(connection: &Connection) -> rusqlite::Result<u32> {
    connection.pragma_query_value(None, "user_version", |row| row.get(0))
}

#[cfg(all(test, unix))]
#[path = "store_tests.rs"]
mod tests;
