//! Opt-in, local app previews. A preview never writes a review or gate receipt.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{git, handoff::Revision, run::RunId, safety, store::Store, workflow::slots};

mod commands;
mod group;
mod listener;
mod registry;

pub use commands::Settings;

#[derive(Serialize, Deserialize)]
struct Record {
    run: i64,
    attempt: i64,
    revision: Revision,
    name: String,
    folder: String,
    supervisor: u32,
    port: u16,
    health_path: String,
    expires: Duration,
}

#[derive(Serialize)]
pub struct View {
    pub run: i64,
    pub revision: Revision,
    pub name: String,
    pub address: String,
    pub healthy: bool,
    pub state: &'static str,
}

fn now() -> Result<Duration> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?)
}

fn review(store: &Store, id: RunId) -> Result<(i64, Revision, PathBuf)> {
    store.ensure_current(id)?;
    let (attempt, revision, checkout): (i64, String, String) = store
        .connection
        .query_row(
            "SELECT r.attempt_id,r.revision,r.worktree FROM reviews r
         JOIN attempts a ON a.id=r.attempt_id AND a.run_id=r.run_id
         JOIN runs u ON u.id=r.run_id
         WHERE r.run_id=?1 AND a.role='review' AND a.status='completed'
         AND u.status IN ('registered','awaiting_approval','changes_required')
         AND a.id=(SELECT MAX(id) FROM attempts WHERE run_id=?1)
         AND NOT EXISTS(SELECT 1 FROM approvals WHERE run_id=?1 AND attempt_id=a.id)",
            [id.get()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| anyhow::anyhow!("preview requires an undecided final review"))?;
    store.require_final_review(id, attempt)?;
    let checkout = PathBuf::from(checkout);
    let head = git::text(
        &checkout,
        &["--no-replace-objects", "rev-parse", "--verify", "HEAD"],
    )?;
    ensure!(head.trim_end() == revision, "reviewed revision is outdated");
    Ok((attempt, revision.try_into()?, checkout))
}

impl Record {
    fn current(&self, store: &Store) -> bool {
        RunId::new(self.run).is_ok_and(|id| {
            review(store, id).is_ok_and(|(attempt, revision, _)| {
                self.attempt == attempt && self.revision == revision
            })
        })
    }

    fn view(&self, store: &Store, dir: &Path) -> Result<View> {
        let healthy = now()? < self.expires
            && !dir.join("stop").try_exists()?
            && dir.join("ready").is_file()
            && Store::lease_active(dir)?
            && group::live(dir, "service")?
                .is_some_and(|pid| listener::private(pid, self.port).unwrap_or(false))
            && listener::healthy(self.port, &self.health_path);
        Ok(self.summary(store, healthy))
    }

    fn summary(&self, store: &Store, healthy: bool) -> View {
        let state = if !self.current(store) {
            "outdated"
        } else if healthy {
            "healthy"
        } else {
            "unhealthy"
        };
        View {
            run: self.run,
            revision: self.revision.clone(),
            name: self.name.clone(),
            address: format!("127.0.0.1:{}", self.port),
            healthy,
            state,
        }
    }

    fn hook(&self, dir: &Path, args: &[String], preparing: bool) -> Result<()> {
        let command = self.command(dir, args)?;
        let timeout = Duration::from_secs(if preparing { 60 } else { 5 });
        group::run(dir, "hook", command, |child| {
            let start = Instant::now();
            loop {
                if let Some(status) = child.try_wait()? {
                    ensure!(status.success(), "preview hook failed");
                    return Ok(());
                }
                if preparing {
                    safety::check()?;
                    ensure!(
                        !dir.join("stop").try_exists()? && now()? < self.expires,
                        "preview cancelled"
                    );
                }
                ensure!(start.elapsed() < timeout, "preview hook timed out");
                std::thread::sleep(Duration::from_millis(40));
            }
        })
    }

    fn ended(&self, store: &Store, dir: &Path) -> Result<bool> {
        if !dir.is_dir()
            || dir.join("stop").try_exists()?
            || now()? >= self.expires
            || safety::check().is_err()
        {
            return Ok(true);
        }
        Ok(store.connection.query_row(
            "SELECT status IN ('approved','cancelled') OR EXISTS(
                SELECT 1 FROM approvals WHERE run_id=?1 AND attempt_id=?2)
             FROM runs WHERE id=?1",
            (self.run, self.attempt),
            |row| row.get(0),
        )?)
    }
}

impl Settings {
    fn enough_memory(&self) -> bool {
        slots::free_memory().is_some_and(|bytes| bytes >= self.min_free_memory_bytes)
    }

    /// Own the app until the decision, an operator stop or a resource limit.
    ///
    /// # Errors
    /// Reports admission, startup and cleanup failures to the local supervisor.
    pub fn supervise(
        &self,
        store: &Store,
        id: RunId,
        ready: impl FnOnce(&View) -> Result<()>,
    ) -> Result<()> {
        safety::check()?;
        ensure!(
            self.enough_memory(),
            "insufficient free memory for a preview"
        );
        let workflow = store.lock_workflow(id)?;
        let (attempt, revision, source) = review(store, id)?;
        let record = Record {
            run: id.get(),
            attempt,
            revision,
            name: format!(
                "preview-{}-{:016x}",
                id.get(),
                getrandom::u64().map_err(std::io::Error::other)?
            ),
            supervisor: std::process::id(),
            folder: String::new(),
            port: 0,
            health_path: self.health_path.clone(),
            expires: now()?
                .checked_add(Duration::from_secs(self.lifetime_seconds))
                .context("invalid preview lifetime")?,
        };
        let registry::Reservation {
            dir,
            record,
            socket,
            _lease,
        } = registry::reserve(store.state_dir()?, record, self.max_concurrent)?;
        let result = (|| {
            record.copy(&dir, &source)?;
            drop(record.command(&dir, &self.start)?);
            if let Some(args) = &self.stop {
                drop(record.command(&dir, args)?);
            }
            if let Some(args) = &self.prepare {
                record.hook(&dir, args, true)?;
            }
            let command = record.command(&dir, &self.start)?;
            ensure!(
                !record.ended(store, &dir)? && self.enough_memory(),
                "preview start cancelled"
            );
            drop(socket);
            group::run(&dir, "service", command, |child| {
                let result = self.watch(store, &dir, &record, child, |view| {
                    drop(workflow);
                    ready(view)
                });
                if result.is_ok()
                    && let Some(args) = &self.stop
                {
                    record.hook(&dir, args, false)?;
                }
                result
            })
        })();
        registry::remove(&dir, &record)?;
        result
    }

    fn watch(
        &self,
        store: &Store,
        dir: &Path,
        record: &Record,
        child: &mut Child,
        ready: impl FnOnce(&View) -> Result<()>,
    ) -> Result<()> {
        let start = Instant::now();
        let mut notify = Some(ready);
        loop {
            if child.try_wait()?.is_some() || record.ended(store, dir)? {
                ensure!(notify.is_none(), "preview stopped before readiness");
                return Ok(());
            }
            let bound = listener::private(child.id(), record.port)?;
            if notify.is_some() {
                ensure!(
                    start.elapsed() < Duration::from_secs(15),
                    "preview health check timed out"
                );
                if bound && listener::healthy(record.port, &self.health_path) {
                    let view = record.summary(store, true);
                    ensure!(
                        view.state == "healthy"
                            && !record.ended(store, dir)?
                            && self.enough_memory()
                            && listener::private(child.id(), record.port)?,
                        "preview failed readiness verification"
                    );
                    fs::File::create_new(dir.join("ready"))?;
                    if let Some(report) = notify.take() {
                        report(&view)?;
                    }
                }
            } else if !bound || !self.enough_memory() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(if notify.is_some() {
                80
            } else {
                500
            }));
        }
    }
}

impl Store {
    // Cleanup is independent of the committed decision. A failed cleanup
    // remains recoverable and must never turn an approval into a retry.
    pub(crate) fn end_preview(&self, id: RunId) {
        if self.stop_preview(id).is_err() {
            eprintln!("Preview cleanup pending. Run preview stop {}", id.get());
        }
    }

    /// Read one preview without starting an app or changing any state.
    ///
    /// # Errors
    /// Returns an error if the private record cannot be verified.
    pub fn preview(&self, id: RunId) -> Result<Option<View>> {
        let root = self.state_dir()?.join("previews");
        let dir = root.join(id.get().to_string());
        if !dir.join("record.json").try_exists()? {
            return Ok(None);
        }
        ensure!(
            root.symlink_metadata()?.is_dir() && dir.symlink_metadata()?.is_dir(),
            "invalid preview location"
        );
        let result = registry::read(&dir).and_then(|record| record.view(self, &dir));
        if result.is_err() && !dir.join("record.json").try_exists()? {
            return Ok(None);
        }
        result.map(Some)
    }

    /// Reap abandoned groups and list active previews.
    ///
    /// # Errors
    /// Reports unverifiable records or groups.
    pub fn previews(&self) -> Result<Vec<View>> {
        let mut views = Vec::new();
        for record in registry::records(self.state_dir()?, false)? {
            if let Some(view) = self.preview(RunId::new(record.run)?)? {
                views.push(view);
            }
        }
        Ok(views)
    }

    /// Stop a running preview or reclaim its process group after a crash.
    ///
    /// # Errors
    /// Refuses to remove an unverified preview.
    pub fn stop_preview(&self, id: RunId) -> Result<bool, crate::store::StoreError> {
        registry::stop(self.state_dir()?, id)
            .map_err(|error| crate::store::StoreError::Resources(id.get(), error.to_string()))
    }
}

pub(crate) fn stop_all(state: &Path) -> Result<()> {
    registry::records(state, true)?;
    Ok(())
}
