//! Operator-initiated maintenance. Only the run action can start a check.
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Policy, ResourceLimits, Revision, Store, definition, digest, slots};
use crate::{extensions, git, model_policy, notify, safety, store::LocalLease};

mod checks;
pub(crate) use checks::{rebuild, recheck};
pub mod deploy;
mod maintenance;
pub mod release;
mod risks;
mod tracker;

#[derive(Clone, Copy, Default, clap::Subcommand)]
pub enum Action {
    /// Show pinned revisions and gate order without starting work.
    #[default]
    Plan,
    /// Execute fresh full checks or resume this week's interrupted batch.
    Run {
        /// Write backlog issues and recurring comments to local DIT.
        #[arg(long)]
        file_issues: bool,
    },
    /// Read the latest batch without running checks or publishing.
    Report,
}

pub struct Operator<'a> {
    pub approval: Option<&'a crate::presence::Settings>,
    pub config: &'a Path,
    pub state: &'a Path,
    pub limits: &'a ResourceLimits,
    pub worker: Option<&'a crate::isolation::WorkerConfig>,
    pub workflows: &'a [definition::Import],
    pub notifications: Option<&'a notify::Settings>,
    pub retention_days: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    total_seconds: u32,
    repositories: BTreeMap<String, Repository>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Repository {
    checkout: PathBuf,
    policy: PathBuf,
    branch: String,
    seconds: u32,
    risk_register: Option<String>,
    dependencies: Option<Vec<String>>,
    tracker: Option<String>,
    #[serde(default)]
    busy: Busy,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Busy {
    locks: Vec<PathBuf>,
    ports: Vec<u16>,
    min_free_memory_bytes: u64,
}

struct Batch<'a> {
    operator: &'a Operator<'a>,
    parent: &'a Path,
    root: PathBuf,
    week: u64,
    deadline: Instant,
    action: Action,
    store: Option<Store>,
}

struct Job<'a> {
    batch: &'a Batch<'a>,
    name: &'a str,
    repo: &'a Repository,
    source: PathBuf,
    revision: Revision,
    policy: Policy,
    history: PathBuf,
    directory: PathBuf,
    resume_release: bool,
    deadline: Instant,
}

fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)?;
    ensure!(
        path.symlink_metadata()?.is_dir() && extensions::outside_git(path),
        "unsafe weekly state"
    );
    Ok(())
}

fn skipped(reason: &str) -> Value {
    json!({"status":"did not run","reason":reason,"decisions":[reason],"cleared":[],"patch":""})
}

impl Settings {
    /// Resolve operator-owned inputs relative to the configuration file.
    ///
    /// # Errors
    /// Returns an error if configuration or batch state cannot be trusted.
    pub fn execute(&self, action: Action, operator: &Operator<'_>) -> Result<Value> {
        ensure!(
            extensions::operator_file(operator.config),
            "weekly configuration must be outside Git"
        );
        ensure!(
            self.total_seconds > 0 && !self.repositories.is_empty(),
            "empty weekly budget or repositories"
        );
        let deadline = Instant::now() + Duration::from_secs(self.total_seconds.into());
        let parent = operator
            .config
            .parent()
            .context("missing configuration directory")?;
        let ancestor = operator
            .state
            .ancestors()
            .find(|p| p.exists())
            .context("missing state parent")?;
        ensure!(
            extensions::outside_git(ancestor)
                && !operator
                    .state
                    .components()
                    .any(|p| p == std::path::Component::ParentDir),
            "weekly state must be outside Git without parent traversal"
        );
        let root = operator.state.join("weekly");
        let week = (SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() / 86_400 + 3) / 7;
        let mut batch = Batch {
            operator,
            parent,
            root,
            week,
            deadline,
            action,
            store: None,
        };
        let _lease = if matches!(action, Action::Run { .. }) {
            safety::check()?;
            private_dir(&batch.root)?;
            let lease = LocalLease::open(&batch.root.join("weekly.lock"))?;
            batch.store = Some(Store::open_for_write(
                &operator.state.join("factory.sqlite3"),
            )?);
            Some(lease)
        } else {
            None
        };
        batch.report(&self.repositories)
    }
}

impl Batch<'_> {
    fn report(&self, repositories: &BTreeMap<String, Repository>) -> Result<Value> {
        let latest = self.root.join("latest.json");
        let mut report = if matches!(self.action, Action::Report) && latest.try_exists()? {
            serde_json::from_slice::<Value>(&fs::read(&latest)?)?
        } else {
            json!({"week":self.week, "selection":"full"})
        };
        let mut rows = BTreeMap::new();
        let mut counts = [0usize; 4];
        for (name, repo) in repositories {
            let row = if matches!(self.action, Action::Report) {
                let mut row = report["repositories"][name].clone();
                if row.is_null() || row["configuration"] != digest(&serde_json::to_vec(repo)?) {
                    skipped("no saved report for this configuration")
                } else {
                    checks::verify_saved(&mut row);
                    row
                }
            } else {
                let mut row = self
                    .prepare(name, repo)
                    .and_then(|job| job.process())
                    .unwrap_or_else(|error| skipped(&error.to_string()));
                row["configuration"] = json!(digest(&serde_json::to_vec(repo)?));
                row
            };
            counts[match row["status"].as_str() {
                Some("green") => 0,
                Some("red") => 1,
                _ => 2,
            }] += 1;
            counts[3] += row["decisions"].as_array().map_or(0, Vec::len);
            rows.insert(name, row);
        }
        report["repositories"] = json!(rows);
        if let Some(store) = &self.store {
            report["cleanup"] = maintenance::factory(self.operator, self.deadline)
                .unwrap_or_else(|error| json!({"look_first":error.to_string()}));
            save(&latest, &report)?;
            let sent = self.root.join(format!("notified-{}", self.week));
            if let Some(channel) = self.operator.notifications
                && !sent.try_exists()?
                && safety::check().is_ok()
                && channel.weekly(store, counts)?
            {
                save(&sent, &counts)?;
            }
        }
        Ok(report)
    }

    fn prepare<'a>(&'a self, name: &'a str, repo: &'a Repository) -> Result<Job<'a>> {
        ensure!(
            model_policy::valid_id(name) && repo.seconds > 0,
            "invalid repository name or time budget"
        );
        let deadline = self
            .deadline
            .min(Instant::now() + Duration::from_secs(repo.seconds.into()));
        ensure!(Instant::now() < deadline, "total time limit");
        let source = self.parent.join(&repo.checkout).canonicalize()?;
        let top = git::text(&source, &["rev-parse", "--show-toplevel"])?;
        ensure!(
            Path::new(top.trim_end()) == source,
            "expected a checkout root"
        );
        let branch = format!("refs/heads/{}", repo.branch);
        git::output(&source, &["check-ref-format", &branch])?;
        let head = git::text(
            &source,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{branch}^{{commit}}"),
            ],
        )?;
        let revision = Revision::try_from(head.trim().to_owned())?;
        let path = self.parent.join(&repo.policy);
        ensure!(
            extensions::operator_file(&path),
            "weekly policy must be outside Git"
        );
        let mut policy = Policy::decode_with_workflows(&fs::read(&path)?, self.operator.workflows)?;
        policy.bind_path(&source, &path)?;
        policy.force_full();
        policy.set_resource_limits(self.operator.limits)?;
        checks::validate(&policy)?;
        if self.operator.worker.is_some() {
            policy.verify_worker()?;
        } else {
            ensure!(
                !policy.requires_container(),
                "weekly policy requires an unattended worker"
            );
        }
        let identity = digest(&serde_json::to_vec(&(name, &source, &repo.branch))?);
        let history = self.root.join(identity);
        let inputs = digest(&serde_json::to_vec(&(
            repo,
            &policy.digest,
            policy.scenario_digest(),
            self.operator.worker,
        ))?);
        let directory = history.join(format!("{}-{}-{inputs}", self.week, revision.as_str()));
        Ok(Job {
            batch: self,
            repo,
            name,
            source,
            revision,
            policy,
            history,
            directory,
            resume_release: false,
            deadline,
        })
    }
}

impl Job<'_> {
    fn available(&self) -> Result<()> {
        ensure!(Instant::now() < self.deadline, "repository time limit");
        let writer =
            crate::worktree::common_directory(&self.source)?.join("metaphor-factory-writer.lock");
        ensure!(!Store::lease_active(&writer)?, "busy Factory writer");
        let busy = &self.repo.busy;
        for path in &busy.locks {
            let lock = self.batch.parent.join(path);
            ensure!(
                lock.symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                "busy lock {}",
                lock.display()
            );
        }
        for &port in &busy.ports {
            ensure!(port != 0 && slots::port_free(port), "busy port {port}");
        }
        let floor = busy
            .min_free_memory_bytes
            .max(self.policy.resource_limits.min_free_memory_bytes);
        ensure!(
            floor == 0 || slots::free_memory().is_some_and(|bytes| bytes >= floor),
            "low or unknown free memory"
        );
        Ok(())
    }

    fn process(&self) -> Result<Value> {
        let result = self.directory.join("result.json");
        let running = self.batch.store.as_ref();
        if let Some(store) = running {
            store.check_schedule()?;
            ensure!(!store.queue_stopped()?, "queue stopped");
            if result.try_exists()? {
                let mut saved: Value = serde_json::from_slice(&fs::read(&result)?)?;
                checks::verify_saved(&mut saved);
                return self.publish(store, saved);
            }
            ensure!(
                !self.directory.try_exists()?,
                "interrupted before completion"
            );
        }
        self.available()?;
        let mut decisions = Vec::new();
        let register = risks::read(self, &mut decisions);
        let order = checks::order(&self.policy, &register);
        let Some(store) = running else {
            return Ok(
                json!({"status":"did not run","reason":"plan","revision":self.revision,
                "order":order,"decisions":decisions}),
            );
        };
        let _queue = store.lock_queue().context("busy Factory queue")?;
        self.policy
            .resource_limits
            .check_disk(self.batch.operator.state)?;
        git::check_lfs(&self.source, self.revision.as_str())?;
        private_dir(&self.history)?;
        fs::DirBuilder::new().mode(0o700).create(&self.directory)?;
        let mut row = timed(self.deadline, |cancel| {
            let mut row = checks::run(self, store, &order, cancel, &mut decisions)?;
            register.propose(&mut row, &mut decisions);
            maintenance::inspect(self, store, cancel, &mut row, &mut decisions);
            Ok::<_, anyhow::Error>(row)
        })?;
        row["decisions"] = json!(decisions);
        checks::verify_saved(&mut row);
        save(&result, &row)?;
        self.publish(store, row)
    }

    fn publish(&self, store: &Store, mut row: Value) -> Result<Value> {
        if matches!(self.batch.action, Action::Run { file_issues: true }) {
            tracker::publish(self, store, &mut row);
            save(&self.directory.join("result.json"), &row)?;
        }
        Ok(row)
    }
}

// The same cancellation flag bounds resource waits, slot setup and supervised children.
fn timed<T>(until: Instant, run: impl FnOnce(&AtomicBool) -> T) -> T {
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let flag = &cancel;
        scope.spawn(move || {
            if matches!(
                wait.recv_timeout(until.saturating_duration_since(Instant::now())),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                flag.store(true, Ordering::Relaxed);
            }
        });
        let result = run(&cancel);
        drop(done);
        result
    })
}
