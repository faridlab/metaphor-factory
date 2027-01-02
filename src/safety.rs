//! Offline stop shared by every worker using an operator's state directory.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Transaction, TransactionBehavior, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{run::RunId, store::Store, workflow::slots};

#[path = "safety_processes.rs"]
pub(crate) mod processes;
pub use processes::stop_workers;

pub(crate) const FLAG: &str = "stop-all";
const START: &str = "last-start";
const UNREADABLE: &str = "unreadable Factory stop flag";

/// A zero threshold disables that check. Only operator configuration supplies these values.
#[derive(Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Watchdog {
    issue_failures: u32,
    consecutive_failures: u32,
    repeated_steps: u32,
    pub(crate) tree_cycles: bool,
    quiet_seconds: u64,
    min_free_disk_bytes: u64,
    min_free_memory_bytes: u64,
    issues_per_hour: u32,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self {
            issue_failures: 3,
            consecutive_failures: 5,
            repeated_steps: 6,
            tree_cycles: true,
            // A legal gate can run silently for an hour. Leave five minutes for overhead.
            quiet_seconds: 3900,
            min_free_disk_bytes: 512 * 1024 * 1024,
            min_free_memory_bytes: 128 * 1024 * 1024,
            issues_per_hour: 10,
        }
    }
}

/// Read only a small regular file. A dangling link, invalid data or failed lookup is a stop.
#[must_use]
pub fn reason(state: &Path) -> Option<String> {
    let path = state.join(FLAG);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Ok(meta) if meta.is_file() && meta.len() <= 1024 => {
            let mut value = String::new();
            if File::open(path)
                .and_then(|file| file.take(1025).read_to_string(&mut value))
                .is_ok()
                && valid(&value)
            {
                Some(value)
            } else {
                Some(UNREADABLE.into())
            }
        }
        _ => Some(UNREADABLE.into()),
    }
}

fn valid(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
}

/// Latch the first reason even if several workers trip at once.
///
/// # Errors
/// Returns an error if the stop cannot be made durable.
pub fn stop(state: &Path, message: &str) -> io::Result<()> {
    if !valid(message) {
        return Err(io::Error::other(
            "supply a single-line stop reason of 1–1024 bytes",
        ));
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state)?;
    let path = state.join(FLAG);
    // Even a short write on a full volume leaves a visible, fail-closed marker.
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(message.as_bytes())?;
            file.sync_all()?;
            File::open(state)?.sync_all()
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// Refuse operator decisions from automation or a redirected terminal.
///
/// # Errors
/// Returns an error unless an operator is present at the terminal.
pub fn require_operator() -> anyhow::Result<()> {
    use std::io::IsTerminal;
    anyhow::ensure!(
        io::stdin().is_terminal()
            && io::stderr().is_terminal()
            && ![
                "CODEX_THREAD_ID",
                "CODEX_SANDBOX",
                "CLAUDECODE",
                "CLAUDE_CODE_ENTRYPOINT",
                "CI"
            ]
            .iter()
            .any(|key| std::env::var_os(key).is_some()),
        crate::history::Refused::Terminal
    );
    Ok(())
}

/// Start a new generation only after interactive owner confirmation.
///
/// # Errors
/// Returns an error for automation, missing confirmation or inaccessible state.
pub fn start(state: &Path, operator: &str) -> anyhow::Result<()> {
    use std::io::BufRead;
    require_operator()?;
    let current = reason(state).ok_or_else(|| anyhow::anyhow!("Factory is already started"))?;
    eprintln!("Factory stopped: {current}. Type START to allow work again.");
    let mut answer = String::new();
    io::BufReader::new(io::stdin().lock().take(64)).read_line(&mut answer)?;
    anyhow::ensure!(
        answer.trim_end() == "START",
        crate::history::Refused::Confirmation("restart was not confirmed")
    );
    crate::history::restart(state, operator)?;
    restart(state, operator)?;
    Ok(())
}

fn restart(state: &Path, operator: &str) -> io::Result<()> {
    let mut record = tempfile::NamedTempFile::new_in(state)?;
    record.write_all(operator.as_bytes())?;
    record.as_file().sync_all()?;
    record.persist(state.join(START)).map_err(|e| e.error)?;
    File::open(state)?.sync_all()?;
    fs::remove_file(state.join(FLAG))?;
    File::open(state)?.sync_all()
}

// Inodes can be reused after several restarts. Include the change time as well.
type Generation = (u64, i64, i64);

fn generation(state: &Path) -> io::Result<Generation> {
    match fs::symlink_metadata(state.join(START)) {
        Ok(meta) => Ok((meta.ino(), meta.ctime(), meta.ctime_nsec())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Generation::default()),
        Err(e) => Err(e),
    }
}

#[derive(Clone)]
pub(crate) struct Control {
    state: PathBuf,
    rules: Watchdog,
    git_filters: BTreeSet<String>,
    generation: Option<Generation>,
    last_event: Instant,
    next_sample: Instant,
    gate_failure: Option<String>,
    account: &'static str,
    worker: Option<std::sync::Arc<crate::isolation::WorkerConfig>>,
    run: Option<RunId>,
}

thread_local! {
    static ACTIVE:RefCell<Option<Control>>=const { RefCell::new(None) };
}

/// Restores the calling thread's previous work context on return.
#[must_use]
pub struct Scope(Option<Control>, std::marker::PhantomData<std::rc::Rc<()>>);

impl Scope {
    /// Allow these exact Git filter names for the lifetime of the operator scope.
    pub fn with_git_filters(self, names: &BTreeSet<String>) -> Self {
        ACTIVE.with_borrow_mut(|slot| {
            if let Some(control) = slot {
                control.git_filters.clone_from(names);
            }
        });
        self
    }
}

pub(crate) fn allows_git_filter(name: &str) -> bool {
    ACTIVE.with_borrow(|slot| slot.as_ref().is_some_and(|c| c.git_filters.contains(name)))
}

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.set(self.0.take());
    }
}

pub(crate) fn current() -> Option<Control> {
    ACTIVE.with_borrow(Clone::clone)
}

/// The context for read-only work beside a run. It obeys the emergency stop.
/// If the runner dies, no process of this work can hold back a resume.
pub(crate) fn beside_run() -> Option<Control> {
    current().map(|control| Control {
        run: None,
        ..control
    })
}

pub(crate) fn install(control: Option<Control>) -> Scope {
    Scope(ACTIVE.replace(control), std::marker::PhantomData)
}

/// Bind provider supervision, gates and tracker writes to this state directory.
pub fn enter(
    state: &Path,
    rules: &Watchdog,
    worker: Option<&crate::isolation::WorkerConfig>,
) -> Scope {
    install(Some(Control {
        state: state.to_owned(),
        rules: *rules,
        git_filters: BTreeSet::new(),
        generation: generation(state).ok(),
        last_event: Instant::now(),
        next_sample: Instant::now(),
        gate_failure: None,
        account: "unknown",
        run: None,
        worker: worker.cloned().map(std::sync::Arc::new),
    }))
}

pub(crate) fn for_store(store: &Store) -> Result<Option<Scope>, crate::store::StoreError> {
    let state = store.state_dir()?;
    Ok(
        (!ACTIVE.with_borrow(|control| control.as_ref().is_some_and(|c| c.state == state)))
            .then(|| enter(state, &Watchdog::default(), None)),
    )
}

pub(crate) fn for_run(run: RunId) -> Scope {
    install(current().map(|mut control| {
        control.run = Some(run);
        control
    }))
}

pub(crate) fn worker_config() -> Option<std::sync::Arc<crate::isolation::WorkerConfig>> {
    ACTIVE.with_borrow(|slot| slot.as_ref().and_then(|c| c.worker.clone()))
}

fn epoch() -> String {
    let (inode, seconds, nanos) = ACTIVE
        .with_borrow(|slot| slot.as_ref().and_then(|c| c.generation))
        .unwrap_or_default();
    format!("{inode}-{seconds}-{nanos}")
}

pub(crate) fn rules() -> Watchdog {
    ACTIVE.with_borrow(|slot| slot.as_ref().map_or_else(Watchdog::default, |c| c.rules))
}

/// Check immediately before a side effect and while supervising a child.
///
/// # Errors
/// A stop, unreadable state or a restart since this worker began cancels the operation.
pub fn check() -> io::Result<()> {
    ACTIVE.with_borrow(|slot| {
        let Some(c) = slot else { return Ok(()) };
        if let Some(message) = reason(&c.state) {
            return Err(io::Error::other(format!("Factory stopped: {message}")));
        }
        if Some(generation(&c.state)?) != c.generation {
            return Err(io::Error::other(
                "Factory stopped and restarted during this operation",
            ));
        }
        Ok(())
    })
}

pub(crate) fn trip(message: &str) -> io::Result<()> {
    if let Some(c) = current() {
        stop(&c.state, message)?;
        if let Err(error) = stop_workers(&c.state, c.worker.as_deref()) {
            crate::commands::diagnostic(error.to_string());
        }
    }
    Err(io::Error::other(format!("Factory stopped: {message}")))
}

pub(crate) fn gate_failure(name: &str, exit: Option<i32>, log: &str) {
    ACTIVE.with_borrow_mut(|slot| {
        if let Some(control) = slot {
            let digest = Sha256::digest(format!("{name} {exit:?} {log}").as_bytes());
            control.gate_failure = Some(format!("{digest:?}"));
        }
    });
}

pub(crate) fn begin_provider(adapter: &dyn crate::provider::Adapter) -> io::Result<()> {
    check()?;
    ACTIVE.with_borrow_mut(|slot| {
        if let Some(control) = slot {
            control.account = adapter.adapter_name();
            control.gate_failure = None;
        }
    });
    Ok(())
}

pub(crate) fn failure_signature(error: &crate::workflow::WorkflowError) -> String {
    use crate::{
        provider::ProviderError, store::StoreError, supervisor::ExecutionError,
        workflow::WorkflowError,
    };
    let description = match error {
        WorkflowError::GateHeld(_) => {
            if let Some(key) =
                ACTIVE.with_borrow(|slot| slot.as_ref().and_then(|c| c.gate_failure.clone()))
            {
                return key;
            }
            error.to_string()
        }
        WorkflowError::ProviderCompatibility(source)
        | WorkflowError::Store(StoreError::Execution(source))
        | WorkflowError::Exhausted(StoreError::Execution(source)) => {
            let account = ACTIVE.with_borrow(|slot| slot.as_ref().map_or("unknown", |c| c.account));
            match source {
                ExecutionError::Protocol(ProviderError::Compatibility {
                    model, reason, ..
                }) => format!("{account} model {model}: {reason}"),
                ExecutionError::Protocol(ProviderError::ModelUnavailable { model, .. }) => {
                    format!("{account} unavailable model {model}")
                }
                ExecutionError::Protocol(ProviderError::VersionChanged {
                    accepted,
                    current,
                    ..
                }) => format!("{account} version {accepted} changed to {current}"),
                _ => format!("{account} {source}"),
            }
        }
        _ => error.to_string(),
    };
    format!("{:?}", Sha256::digest(description.as_bytes()))
}

pub(crate) fn event() {
    ACTIVE.with_borrow_mut(|slot| {
        if let Some(c) = slot {
            c.last_event = Instant::now();
        }
    });
}

pub(crate) fn poll() -> io::Result<()> {
    check()?;
    let sample = ACTIVE.with_borrow_mut(|slot| {
        let c = slot.as_mut()?;
        let now = Instant::now();
        if now < c.next_sample && c.rules.quiet(c.last_event.elapsed()).is_none() {
            return None;
        }
        c.next_sample = now + Duration::from_secs(2);
        Some(c.clone())
    });
    if let Some(c) = sample {
        if let Some(message) = c.rules.quiet(c.last_event.elapsed()) {
            return trip(message);
        }
        c.rules.sample(&c.state)?;
    }
    Ok(())
}

impl Watchdog {
    fn quiet(self, elapsed: Duration) -> Option<&'static str> {
        (self.quiet_seconds > 0 && elapsed.as_secs() >= self.quiet_seconds)
            .then_some("watchdog: no observed event")
    }

    fn resources(self, disk: u128, memory: Option<u64>) -> Option<&'static str> {
        if disk < u128::from(self.min_free_disk_bytes) {
            Some("watchdog: low disk space")
        } else if memory.is_some_and(|n| n < self.min_free_memory_bytes) {
            Some("watchdog: low free memory")
        } else {
            None
        }
    }

    fn sample(self, state: &Path) -> io::Result<()> {
        let disk = if self.min_free_disk_bytes > 0 && state.try_exists()? {
            slots::free_disk(state)?
        } else {
            u128::MAX
        };
        let memory = if self.min_free_memory_bytes > 0 {
            slots::free_memory()
        } else {
            None
        };
        if let Some(message) = self.resources(disk, memory) {
            return trip(message);
        }
        Ok(())
    }

    fn too_many_issues(self, store: &Store, now: i64) -> rusqlite::Result<bool> {
        if self.issues_per_hour == 0 {
            return Ok(false);
        }
        store.connection.query_row(
            "SELECT count(*) > ?1 FROM factory_creations WHERE created > ?2 AND created <= ?3",
            (self.issues_per_hour, now.saturating_sub(3600), now),
            |row| row.get(0),
        )
    }

    pub(crate) fn outcome(
        self,
        store: &Store,
        id: RunId,
        failure: Option<&str>,
    ) -> rusqlite::Result<Option<&'static str>> {
        if self.issue_failures == 0 && self.consecutive_failures == 0 {
            return Ok(None);
        }
        let tx = Transaction::new_unchecked(&store.connection, TransactionBehavior::Immediate)?;
        let epoch = epoch();
        tx.execute(
            "INSERT OR IGNORE INTO watchdog_runs(run_id,epoch,signature) VALUES(?1,?2,?3)",
            params![id.get(), epoch, failure],
        )?;
        let result = self.failure_limit(&tx, &epoch)?;
        tx.commit()?;
        Ok(result)
    }

    fn failure_limit(
        self,
        db: &rusqlite::Connection,
        epoch: &str,
    ) -> rusqlite::Result<Option<&'static str>> {
        use rusqlite::OptionalExtension;
        let last: Option<(i64, Option<String>)> = db
            .query_row(
                "SELECT run_id,signature FROM watchdog_runs
                 WHERE epoch=?1 ORDER BY seq DESC LIMIT 1",
                [epoch],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((run, Some(signature))) = last else {
            return Ok(None);
        };
        let repeated: bool = db.query_row(
            "SELECT count(*)>=?1 FROM watchdog_runs w JOIN runs r ON r.id=w.run_id
             JOIN runs current ON current.id=?2 WHERE w.epoch=?3 AND w.signature=?4
             AND r.tracker=current.tracker AND r.issue=current.issue",
            params![self.issue_failures, run, epoch, signature],
            |row| row.get(0),
        )?;
        if self.issue_failures > 0 && repeated {
            return Ok(Some("watchdog: repeated failure on one issue"));
        }
        let streak: bool = db.query_row(
            "SELECT count(*)>=?1 FROM (SELECT signature FROM watchdog_runs
             WHERE epoch=?2 ORDER BY seq DESC LIMIT ?1) WHERE signature=?3",
            params![self.consecutive_failures, epoch, signature],
            |row| row.get(0),
        )?;
        Ok((self.consecutive_failures > 0 && streak)
            .then_some("watchdog: consecutive equal failures"))
    }
}

impl Store {
    /// Apply operator thresholds at a scheduling boundary.
    ///
    /// # Errors
    /// Returns an error if stopped or the scheduler cannot establish safe conditions.
    pub fn check_schedule(&self) -> anyhow::Result<()> {
        let _scope = for_store(self)?;
        check()?;
        let rules = rules();
        rules.sample(self.state_dir()?)?;
        if let Some(reason) = rules.failure_limit(&self.connection, &epoch())? {
            trip(reason)?;
        }
        if rules.too_many_issues(self, crate::limits::clock(&self.connection)?)? {
            trip("watchdog: too many Factory issues in one hour")?;
        }
        Ok(())
    }

    pub(crate) fn created_issue(&self, now: i64) -> rusqlite::Result<()> {
        self.connection
            .execute("INSERT INTO factory_creations(created) VALUES(?1)", [now])?;
        Ok(())
    }
}

#[derive(Default, Deserialize, serde::Serialize)]
pub(crate) struct Trees {
    seen: BTreeSet<String>,
    previous: String,
}

impl Trees {
    fn returned(&mut self, tree: &str) -> bool {
        if tree == self.previous {
            return false;
        }
        tree.clone_into(&mut self.previous);
        !self.seen.insert(tree.to_owned())
    }

    pub(crate) fn observe(&mut self, checkout: &Path, revision: &str) -> io::Result<()> {
        if rules().tree_cycles {
            let tree = crate::git::text(
                checkout,
                &["rev-parse", "--verify", &format!("{revision}^{{tree}}")],
            )
            .map_err(io::Error::other)?;
            if self.returned(tree.trim()) {
                return trip("watchdog: patch returned to an earlier Git tree");
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Steps {
    previous: Option<[u8; 32]>,
    count: u32,
}

impl Steps {
    pub(crate) fn observe(&mut self, line: &[u8]) -> io::Result<()> {
        event();
        let limit = ACTIVE.with_borrow(|slot| slot.as_ref().map_or(0, |c| c.rules.repeated_steps));
        if self.repeated(line, limit) {
            return trip("watchdog: repeated equal provider steps");
        }
        Ok(())
    }

    fn repeated(&mut self, line: &[u8], limit: u32) -> bool {
        if limit == 0 {
            return false;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
            return false;
        };
        match value["type"].as_str() {
            Some("item.completed") => {
                let item = &value["item"];
                match item["type"].as_str() {
                    Some("command_execution") => self.step("command", &item["command"], limit),
                    Some("file_change") => self.step("edit", &item["changes"], limit),
                    Some("mcp_tool_call") => self.step(
                        &format!("{}:{}", item["server"], item["tool"]),
                        &item["arguments"],
                        limit,
                    ),
                    _ => false,
                }
            }
            Some("assistant") => value["message"]["content"]
                .as_array()
                .is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block["type"] == "tool_use"
                            && self.step(
                                block["name"].as_str().unwrap_or_default(),
                                &block["input"],
                                limit,
                            )
                    })
                }),
            _ => false,
        }
    }

    fn step(&mut self, tool: &str, input: &serde_json::Value, limit: u32) -> bool {
        if input.is_null() {
            return false;
        }
        // Tool arguments may be sensitive. Only the digest survives this event.
        let key = Sha256::digest(format!("{tool} {input}").as_bytes()).into();
        self.count = if self.previous == Some(key) {
            self.count.saturating_add(1)
        } else {
            1
        };
        self.previous = Some(key);
        self.count >= limit
    }
}

#[cfg(test)]
#[path = "safety_tests.rs"]
mod tests;
