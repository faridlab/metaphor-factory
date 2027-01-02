//! Operator-owned service measurements. Provider and tracker work is isolated
//! from the polling loop and never receives a deployment capability.
pub(crate) mod causes;
mod database;
mod explain;
mod follow;
mod guard;
mod redact;
pub(crate) mod state;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::model_policy::{ModelSelection, valid_id};
use crate::registry::Registry;
use crate::safety::{self, Watchdog};
use crate::store::Store;
use crate::workflow::weekly::deploy::{Target, probe};
use state::{Reading, Timing};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    interval_seconds: u32,
    probe_seconds: u32,
    network_check: Option<Vec<String>>,
    agent: Option<Responder>,
    targets: BTreeMap<String, Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Responder {
    selection: ModelSelection,
    seconds: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    hotfix: Option<crate::hotfix::Settings>,
    recovery: Option<crate::recovery::Settings>,
    tracker: String,
    for_seconds: u32,
    recover_seconds: u32,
    settle_seconds: u32,
    alerts: Option<Vec<String>>,
    #[serde(default)]
    evidence: BTreeMap<String, Vec<String>>,
}

type Deployments = BTreeMap<String, Target>;

pub struct Monitor {
    pub settings: Settings,
    pub deployments: Deployments,
    pub providers: Registry,
    pub approval: Option<crate::presence::Settings>,
    pub watchdog: Watchdog,
    pub limits: crate::limits::Limits,
    pub limit_checks: crate::limits::wait::Checks,
    pub retention_days: u32,
    pub database: PathBuf,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or_default()
}

impl Settings {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.targets.keys().map(String::as_str)
    }

    /// Return the operator settings for one monitored target.
    #[must_use]
    pub fn hotfix(&self, name: &str) -> Option<&crate::hotfix::Settings> {
        self.targets.get(name)?.hotfix.as_ref()
    }

    /// Resolve operator-owned policy paths relative to the configuration.
    pub fn bind_hotfixes(&mut self, parent: &Path) {
        for rule in self.targets.values_mut().filter_map(|r| r.hotfix.as_mut()) {
            rule.policy = parent.join(&rule.policy);
        }
    }

    #[must_use]
    pub fn can_recover(&self, name: &str) -> bool {
        self.recovery(name).is_some()
    }

    pub(crate) fn recovery(&self, name: &str) -> Option<&crate::recovery::Settings> {
        self.targets.get(name)?.recovery.as_ref()
    }

    /// # Errors
    /// Rejects untrusted configuration, invalid schedules and unknown deployments.
    pub fn validate(&self, path: &Path, deployments: &Deployments) -> Result<()> {
        ensure!(
            crate::extensions::operator_file(path)
                && (1..=3600).contains(&self.interval_seconds)
                && (1..=60).contains(&self.probe_seconds)
                && (1..=16).contains(&self.targets.len())
                && self.network_check.as_deref().is_none_or(probe::valid)
                && self
                    .agent
                    .as_ref()
                    .is_none_or(|a| a.selection.valid() && (1..=3600).contains(&a.seconds)),
            "invalid watch configuration or operator file"
        );
        for (name, rule) in &self.targets {
            if let Some(hotfix) = &rule.hotfix {
                hotfix.validate(rule.recover_seconds, self.interval_seconds)?;
            }
            ensure!(
                valid_id(name)
                    && deployments.get(name).is_some_and(Target::watchable)
                    && valid_id(&rule.tracker)
                    && rule.tracker.len() <= 64
                    && rule.for_seconds >= self.interval_seconds
                    && rule.recover_seconds >= self.interval_seconds
                    && rule.settle_seconds <= 86400
                    && rule
                        .recovery
                        .as_ref()
                        .is_none_or(|s| s.valid(rule.recover_seconds, self.interval_seconds))
                    && rule.evidence.len() <= 8
                    && rule.alerts.as_deref().is_none_or(probe::valid)
                    && rule
                        .evidence
                        .iter()
                        .all(|(id, args)| valid_id(id) && probe::valid(args)),
                "invalid watch target"
            );
        }
        Ok(())
    }

    /// # Errors
    /// Requires a configured target. Does not open the store or contact DIT.
    pub fn preview(&self, name: &str, deployments: &Deployments) -> Result<Value> {
        let rule = self.targets.get(name).context("unknown watch target")?;
        let cancel = AtomicBool::new(false);
        let target = deployments.get(name).context("unknown deployment")?;
        let mut reading = target.measure(rule.alerts.as_deref(), self.probe_seconds, &cancel);
        if let Some(args) = &self.network_check
            && !target.online(args, self.probe_seconds, &cancel)
        {
            reading.offline();
        }
        let (evidence, missing) = redact::collect(target, &BTreeMap::new(), rule, &cancel);
        Ok(json!({"target":name,"reading":reading,"evidence":evidence,"unavailable":missing}))
    }
}

impl Monitor {
    fn timing(&self, rule: &Rule) -> Timing {
        let cfg = &self.settings;
        let count = cfg
            .targets
            .iter()
            .map(|(name, r)| self.deployments[name].probes() + i64::from(r.alerts.is_some()))
            .max()
            .unwrap_or_default()
            + i64::from(cfg.network_check.is_some());
        let worst = count * i64::from(cfg.probe_seconds);
        let interval = i64::from(cfg.interval_seconds);
        Timing {
            threshold: rule.for_seconds.into(),
            recovery: rule.recover_seconds.into(),
            settle: rule.settle_seconds.into(),
            cap: interval + worst,
            stale: 3 * interval + worst,
        }
    }

    fn round(&self, cancel: &AtomicBool) -> Result<BTreeMap<&str, Reading>> {
        let cfg = &self.settings;
        let seconds = cfg.probe_seconds;
        thread::scope(|scope| {
            let tasks: Vec<_> = cfg
                .targets
                .iter()
                .map(|(name, rule)| {
                    let target = &self.deployments[name];
                    (
                        name.as_str(),
                        scope
                            .spawn(move || target.measure(rule.alerts.as_deref(), seconds, cancel)),
                    )
                })
                .collect();
            let online = cfg
                .network_check
                .as_ref()
                .is_none_or(|args| self.deployments[tasks[0].0].online(args, seconds, cancel));
            tasks
                .into_iter()
                .map(|(name, task)| {
                    let mut reading = task
                        .join()
                        .map_err(|_| anyhow::anyhow!("probe worker failed"))?;
                    if !online {
                        reading.offline();
                    } else if cfg.network_check.is_some() {
                        reading.passed.push("network".into());
                    }
                    Ok((name, reading))
                })
                .collect()
        })
    }

    /// # Errors
    /// Requires an exclusive lease, a writable store and a working guard process.
    pub fn run(self, config: &Path, cancel: &Arc<AtomicBool>) -> Result<()> {
        for name in self.settings.targets.keys() {
            self.deployments[name].validate_restart()?;
        }
        let store = Store::open_for_write(&self.database)?;
        let folder = store.state_dir()?;
        let meta = folder.symlink_metadata()?;
        ensure!(
            meta.is_dir()
                && meta.uid() == nix::unistd::geteuid().as_raw()
                && meta.mode().trailing_zeros() >= 6
                && crate::extensions::outside_git(folder),
            "watch requires a private state directory outside Git"
        );
        let _lease = store.watch_lock()?;
        let monitor = Arc::new(self);
        let (session, stale) = monitor.start(&store)?;
        let mut guard = guard::Guard::start(config, session)?;
        let worker = follow::spawn(&monitor, cancel)?;
        let recovery = crate::recovery::spawn(&monitor, cancel)?;
        let result = monitor.poll(
            &store,
            &mut guard,
            cancel,
            &worker,
            stale,
            recovery.as_ref(),
        );
        cancel.store(true, Ordering::Relaxed);
        worker.thread().unpark();
        if let Some(handle) = recovery {
            eprintln!(
                "Stopping recovery. Waiting for any running step to finish within its program time limits."
            );
            handle.thread().unpark();
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("recovery worker failed"))?;
        }
        let from = SystemTime::now();
        while !worker.is_finished()
            && from
                .elapsed()
                .is_ok_and(|elapsed| elapsed < Duration::from_secs(10))
        {
            thread::sleep(Duration::from_millis(50));
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
        eprintln!(
            "Nobody is watching. To silence the alarm deliberately, run metaphor-factory watch off --reason TEXT."
        );
        result
    }

    fn poll(
        &self,
        store: &Store,
        guard: &mut guard::Guard,
        cancel: &AtomicBool,
        worker: &thread::JoinHandle<()>,
        stale: i64,
        recovery: Option<&thread::JoinHandle<()>>,
    ) -> Result<()> {
        store.connection.busy_timeout(Duration::from_millis(250))?;
        let mut beat = now();
        while !cancel.load(Ordering::Relaxed) {
            guard.check()?;
            ensure!(!worker.is_finished(), "watch follow-up thread stopped");
            ensure!(
                recovery.is_none_or(|h| !h.is_finished()),
                "watch recovery thread stopped"
            );
            let readings = self.round(cancel)?;
            let at = now();
            while !cancel.load(Ordering::Relaxed) {
                match self.save(store, &readings, at) {
                    Ok(changed) => {
                        beat = now();
                        if changed {
                            guard.wake()?;
                        }
                        worker.thread().unpark();
                        break;
                    }
                    Err(error) if now().saturating_sub(beat) >= stale => return Err(error),
                    Err(_) => thread::sleep(Duration::from_millis(200)),
                }
            }
            let until = beat + i64::from(self.settings.interval_seconds);
            while !cancel.load(Ordering::Relaxed) && (beat..until).contains(&now()) {
                guard.check()?;
                thread::sleep(Duration::from_millis(100));
            }
        }
        Ok(())
    }
}

pub(crate) fn saved_reading(raw: &str) -> Option<serde_json::Value> {
    let state: state::State = serde_json::from_str(raw).ok()?;
    Some(serde_json::json!({"health":state.health,"at":state.at,"blind_since":state.blind_since}))
}
