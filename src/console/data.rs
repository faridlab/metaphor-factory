//! The same read-only questions serve the terminal and the local app.
use metaphor_factory::{
    audit::{AttemptAudit, RunAudit},
    queue::Decision,
    run::{Run, RunId},
    store::{Store, StoreError},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{io::Write, path::Path};

use super::Config;
use text::{Clock, command, name, project};

mod decisions;
mod forecast;
mod knowledge;
mod now;
mod options;
mod production;
mod releases;
mod run;
mod spend;
mod status;
pub(crate) mod steps;
mod stuck;
mod team;
pub(crate) mod text;
mod tools;
mod work;
mod workspaces;

pub(crate) enum Question {
    Decisions,
    Production,
    Releases,
    Spend,
    Team,
    Now,
    Work(Option<String>, Option<Only>),
    Run(RunId),
    Workspaces,
    Tools,
    Knowledge,
}

#[derive(Clone, Copy, clap::ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
#[value(rename_all = "snake_case")]
pub(crate) enum Only {
    WaitingOnYou,
    Held,
}

#[derive(clap::Subcommand)]
pub(crate) enum Query {
    Decisions,
    Production,
    Releases,
    Spend,
    Team,
    Now,
    Work {
        #[arg(long)]
        project: Option<String>,
        #[arg(long, value_enum)]
        only: Option<Only>,
    },
    Run {
        id: RunId,
    },
    Workspaces,
    Tools,
    Knowledge,
}

pub(super) fn terminal(
    config: Option<&Config>,
    path: &Path,
    query: Query,
    mut out: impl Write,
) -> anyhow::Result<()> {
    let question = match query {
        Query::Decisions => Question::Decisions,
        Query::Production => Question::Production,
        Query::Releases => Question::Releases,
        Query::Spend => Question::Spend,
        Query::Team => Question::Team,
        Query::Now => Question::Now,
        Query::Work { project, only } => Question::Work(project, only),
        Query::Run { id } => Question::Run(id),
        Query::Workspaces => Question::Workspaces,
        Query::Tools => Question::Tools,
        Query::Knowledge => Question::Knowledge,
    };
    match config
        .ok_or(Problem::UNAVAILABLE)
        .and_then(|config| answer(config, path, &question))
    {
        Ok(reply) => crate::write_json(out, &reply),
        Err(problem) => {
            crate::write_json(&mut out, &problem.envelope())?;
            anyhow::bail!("{}", problem.message)
        }
    }
}

#[derive(Clone, Copy, Serialize, Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct Problem {
    pub code: &'static str,
    pub message: &'static str,
}

impl Problem {
    pub const NOT_FOUND: Self = Self::new("not_found", "No such page or run was found.");
    pub const UNAVAILABLE: Self = Self::new(
        "unavailable",
        "Cannot read the Factory configuration or records. Check the files and try again.",
    );
    pub const NEWER: Self = Self::new(
        "newer_records",
        "These records need a newer Factory. Upgrade the program and restart the console.",
    );
    pub const BUSY: Self = Self::new("busy", "The console is busy. Try again shortly.");
    pub const BAD: Self = Self::new("bad_request", "Check the address and query parameters.");
    pub const fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
    pub fn envelope(self) -> Value {
        json!({"version":1,"error":self})
    }
    pub fn from_error(error: &anyhow::Error) -> Self {
        if let Some(problem) = error.downcast_ref::<Self>() {
            return *problem;
        }
        match error.downcast_ref::<StoreError>() {
            Some(StoreError::NotFound(_)) => Self::NOT_FOUND,
            Some(StoreError::Version(1..)) => Self::NEWER,
            Some(StoreError::Database(error)) if locked(error) => Self::BUSY,
            _ if error.downcast_ref::<rusqlite::Error>().is_some_and(locked) => Self::BUSY,
            _ => Self::UNAVAILABLE,
        }
    }
}

fn locked(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

pub(crate) fn read(config: &Config) -> anyhow::Result<Option<Store>> {
    let db = config.database_path();
    Ok(db
        .try_exists()?
        .then(|| Store::open_for_read(&db))
        .transpose()?)
}

pub(crate) fn answer(
    config: &Config,
    config_path: &Path,
    question: &Question,
) -> Result<Value, Problem> {
    collect(config, config_path, question).map_err(|error| Problem::from_error(&error))
}

fn collect(config: &Config, path: &Path, question: &Question) -> anyhow::Result<Value> {
    let clock = Clock::new()?;
    let store = read(config)?.map(|s| {
        s.with_limits(config.provider_limits.clone())
            .with_workspace_limits(config.workspace_limits.clone())
    });
    let store = store.as_ref();
    let data = match question {
        Question::Decisions => serde_json::to_value(decisions::list(config, path, store, &clock)?)?,
        Question::Production => production::read(config, path, store, &clock)?,
        Question::Releases => releases::read(config, path, store, &clock)?,
        Question::Spend => spend::read(config, store)?,
        Question::Team => team::read(config, path, store, &clock)?,
        Question::Now => serde_json::to_value(now::overview(config, path, store, &clock)?)?,
        Question::Work(filter, only) => serde_json::to_value(work::board(
            config,
            store,
            filter.as_deref(),
            *only,
            &clock,
        )?)?,
        Question::Run(id) => serde_json::to_value(run::detail(
            config,
            path,
            store.ok_or(StoreError::NotFound(id.get()))?,
            *id,
            &clock,
        )?)?,
        Question::Workspaces => {
            serde_json::to_value(workspaces::overview(config, path, store, &clock)?)?
        }
        // With nothing recorded the page is answered as one that is not sent.
        Question::Tools => serde_json::to_value(
            tools::read(config, path, store, &clock)?.ok_or(Problem::NOT_FOUND)?,
        )?,
        Question::Knowledge => serde_json::to_value(
            knowledge::read(config, store, &clock)?.ok_or(Problem::NOT_FOUND)?,
        )?,
    };
    envelope(&clock, &data)
}

fn envelope(clock: &Clock, data: &Value) -> anyhow::Result<Value> {
    Ok(
        json!({"version":1,"read_at":clock.read_at()?,"person":{"name":null,"role":null},"data":data}),
    )
}

#[derive(Serialize)]
struct List<T> {
    items: Vec<T>,
    total: usize,
}

impl<T> List<T> {
    fn bounded(mut items: Vec<T>) -> Self {
        let total = items.len();
        items.truncate(100);
        Self { items, total }
    }

    fn empty() -> Self {
        Self {
            items: Vec::new(),
            total: 0,
        }
    }
}

impl<T> FromIterator<T> for List<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let items: Vec<_> = iter.into_iter().collect();
        Self {
            total: items.len(),
            items,
        }
    }
}

#[derive(Serialize, Clone, Copy)]
pub(super) struct Words {
    pub code: &'static str,
    pub sentence: &'static str,
}

impl Words {
    pub const fn new(code: &'static str, sentence: &'static str) -> Self {
        Self { code, sentence }
    }
}

#[derive(Serialize)]
struct Identity {
    run_id: i64,
    tracker: String,
    issue: u32,
    title: Option<String>,
    project: Option<String>,
    workspace: Option<String>,
}

impl Identity {
    fn new(run: &Run, target: Option<&(String, String)>) -> Self {
        Self {
            run_id: run.id.get(),
            tracker: name(run.task.tracker()),
            issue: run.task.issue().get(),
            title: None,
            project: target.map(project),
            workspace: target.map(|(workspace, _)| name(workspace)),
        }
    }
}

#[derive(Serialize, Default)]
pub(super) struct Agent {
    role: Option<&'static str>,
    provider: Option<String>,
}

impl Agent {
    pub fn from_attempt(attempt: Option<&AttemptAudit>) -> Self {
        let role = Self::label(attempt.and_then(|a| a.role.as_deref()));
        Self {
            role,
            provider: attempt
                .and_then(|a| a.provider.as_deref())
                .map(metaphor_factory::commands::provider_label)
                .and_then(metaphor_factory::commands::console_text),
        }
    }

    fn label(value: Option<&str>) -> Option<&'static str> {
        match value {
            Some("implement") => Some("implementer"),
            Some("review") => Some("reviewer"),
            Some("plan") => Some("planner"),
            Some("compatibility") => Some("compatibility"),
            Some("report") => Some("report"),
            _ => None,
        }
    }
}

#[derive(Default, Serialize)]
struct Cost {
    usd: Option<f64>,
    #[serde(rename = "calls_with_cost")]
    priced: u64,
    #[serde(rename = "calls_without_cost")]
    unpriced: u64,
}

impl Cost {
    fn run(audit: &RunAudit) -> Self {
        Self::calls(audit.attempts.iter())
    }

    fn calls<'a>(attempts: impl Iterator<Item = &'a AttemptAudit>) -> Self {
        let mut cost = Self::default();
        for attempt in attempts.filter(|a| a.status != "not_started") {
            if let Some(price) = attempt.usage.as_ref().and_then(|u| u.cost.as_ref()) {
                cost.priced += 1;
                *cost.usd.get_or_insert(0.0) += price.amount;
            } else {
                cost.unpriced += 1;
            }
        }
        if cost.priced == 0 && cost.unpriced == 0 {
            cost.usd = Some(0.0);
        }
        cost.usd = cost.usd.map(metaphor_factory::spend::money);
        cost
    }
}

pub(super) fn decisions(config: &Config, store: Option<&Store>) -> anyhow::Result<Vec<Decision>> {
    Ok(store
        .map(|s| s.queue_decisions_with_presence(config.approval.as_ref()))
        .transpose()?
        .unwrap_or_default())
}

pub(super) use decisions::meaning;
