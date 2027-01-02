//! Keep both deployment leases from observation to the end of the effect.
use super::{
    Context, Host, LocalLease, Path, Phase, Record, Result, Session, Target, hash,
    orcargo::History, receipts, rollout::Database,
};
use crate::{
    recovery::{
        Plan, Step,
        steps::{Change, Facts, choose},
    },
    store::{Store, StoreError},
    watch,
};
use std::sync::atomic::{AtomicBool, Ordering};

type Decision<T> = std::result::Result<T, &'static str>;

impl Target {
    /// # Errors
    /// Checks the argument list without depending on the installed program.
    pub fn configure_recovery(
        &mut self,
        path: &Path,
        contents: &[u8],
        name: &str,
        settings: Option<&watch::Settings>,
    ) -> Result<()> {
        if let Some(rules) = &self.stages {
            rules.validate()?;
            self.stage_source = Some((path.to_owned(), super::digest(contents)));
        }
        self.recovery_source = settings
            .and_then(|s| s.recovery(name))
            .map(|_| (path.to_owned(), super::digest(contents)));
        if let Some(args) = &self.restart {
            anyhow::ensure!(
                crate::extensions::operator_file(path) && super::probe::valid(args),
                "invalid restart program"
            );
        }
        Ok(())
    }

    /// # Errors
    /// Refuses a missing or unsafe restart program.
    pub fn validate_restart(&self) -> Result<()> {
        if let Some(args) = &self.restart {
            drop(
                self.reader(args)
                    .context("restart program is missing, unsafe or not executable")?,
            );
        }
        Ok(())
    }

    pub(crate) fn current_config(&self) -> bool {
        self.recovery_source
            .as_ref()
            .or(self.stage_source.as_ref())
            .is_none_or(|(path, expected)| {
                crate::extensions::operator_file(path)
                    && std::fs::read(path).is_ok_and(|data| super::digest(&data) == *expected)
            })
    }

    pub(crate) fn binding(&self) -> Result<String> {
        anyhow::ensure!(self.current_config(), "operator configuration changed");
        Ok(Host::bind(self)?.binding)
    }
}

pub(crate) struct Locked<'a> {
    session: Session<'a>,
    _shared: LocalLease,
}

fn verified(session: &Session<'_>, record: &Record, history: &History) -> Result<bool> {
    for file in std::fs::read_dir(&session.root)? {
        let path = file?.path();
        let Some(id) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix(".json"))
            .filter(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        let Ok(Some(old)) = receipts::load(&path, session.name) else {
            continue;
        };
        if old.phase == Phase::Verified
            && old.release.version == record.previous
            && old.started_ms < record.started_ms
            && old.attempts < record.attempts
            && old.view()?["digest"] == id
            && let Some((prefix, tail)) = history.attempts.split_at_checked(old.attempts)
            && let Some(update) = tail.first()
            && old.update.as_ref() == Some(update)
            && update.kind == "update"
            && update.to == record.previous
            && update.ending.as_deref() == Some("succeeded")
            && old.prefix == hash(&prefix)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

impl<'a> Locked<'a> {
    pub(crate) fn open(store: &Store, name: &'a str, config: &'a Target) -> Decision<Self> {
        let state = store.state_dir().map_err(|_| "state-unknown")?;
        let session = Session::open(name, config, state).map_err(|e| {
            if matches!(
                e.downcast_ref::<StoreError>(),
                Some(StoreError::Lock(std::fs::TryLockError::WouldBlock))
            ) {
                if super::probe::last(state, name).is_ok_and(|v| v["state"] == "staged") {
                    "rollout-stage"
                } else {
                    "deployment-active"
                }
            } else {
                "state-unknown"
            }
        })?;
        let shared = store.lock_orcargo().map_err(|error| match error {
            StoreError::Lock(std::fs::TryLockError::WouldBlock) => "orcargo-busy",
            _ => "state-unknown",
        })?;
        Ok(Self {
            session,
            _shared: shared,
        })
    }

    pub(crate) fn plan(
        &self,
        id: i64,
        production: bool,
        started: i64,
        window: u32,
        check: bool,
    ) -> Decision<(Plan, String)> {
        let session = &self.session;
        let host = &session.host;
        let receipt = session.current().map_err(|_| "state-unknown")?;
        if receipt.as_ref().is_some_and(|r| r.phase == Phase::Staged) {
            return Err("rollout-stage");
        }
        host.supported().map_err(|_| "state-unknown")?;
        host.unheld().map_err(|_| "held")?;
        let history = host.history().map_err(|_| "state-unknown")?;
        if history
            .attempts
            .iter()
            .any(|a| a.finished.is_none() || a.ending.is_none())
        {
            return Err("deployment-active");
        }
        if history.attempts.iter().any(|a| {
            a.finished < Some(a.started)
                || !matches!(
                    a.ending.as_deref(),
                    Some("succeeded" | "failed" | "restored")
                )
        }) {
            return Err("state-unknown");
        }
        if history
            .attempts
            .last()
            .is_some_and(|a| a.ending.as_deref() == Some("failed"))
        {
            return Err("changed-outside");
        }
        let version = host.outage_version().map_err(|_| "state-unknown")?;
        let incident = u64::try_from(started).map_err(|_| "state-unknown")?;
        let window = u64::from(window);
        let change = receipt
            .as_ref()
            .filter(|r| {
                matches!(r.phase, Phase::Verified | Phase::Proposed) && r.data_before.is_none()
            })
            .map(|r| {
                let last = r.changes(&history).is_ok_and(|(update, back)| {
                    back.is_none()
                        && update.ending.as_deref() == Some("succeeded")
                        && r.update.as_ref() == Some(update)
                });
                Change {
                    start_ms: r.started_ms,
                    end_ms: r.started_ms.saturating_add(r.duration_ms),
                    configuration: &r.configuration,
                    version: &r.release.version,
                    previous: &r.previous,
                    base: &r.release.previous,
                    migrations: r.release.migrations.as_deref(),
                    last,
                    verified: last && verified(session, r, &history).unwrap_or(false),
                }
            });
        let step = choose(&Facts {
            incident,
            window,
            version: &version,
            configuration: &host.binding,
            recent: history.attempts.iter().any(|a| {
                a.finished
                    .is_some_and(|end| end.saturating_add(window) >= incident)
            }),
            pending: receipt.as_ref().is_some_and(|r| r.phase.pending()),
            restart: host.config.restart.as_deref(),
            check,
            change,
        })?;
        let to = match step {
            Step::Rollback => change.ok_or("state-unknown")?.previous.to_owned(),
            Step::Restart => version.clone(),
        };
        let deployment = receipt
            .as_ref()
            .map(receipt_digest)
            .transpose()
            .map_err(|_| "state-unknown")?;
        Ok((
            Plan {
                incident: id,
                target: session.name.into(),
                production: production || host.config.production(),
                step,
                from: version,
                to,
                deployment,
                configuration: host.binding.clone(),
            },
            hash(&history).map_err(|_| "state-unknown")?,
        ))
    }

    pub(crate) fn perform(
        &self,
        plan: &Plan,
        before: &str,
        cancel: &AtomicBool,
    ) -> Decision<String> {
        let session = &self.session;
        let host = &session.host;
        host.unheld().map_err(|_| "held")?;
        if host.outage_version().map_err(|_| "state-unknown")? != plan.from
            || self.history()? != before
        {
            return Err("changed-outside");
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("watch-stopped");
        }
        if !host.config.current_config() {
            return Err("configuration-changed");
        }
        match plan.step {
            Step::Restart => {
                host.restart().map_err(|_| "restart-failed")?;
                if host.outage_version().map_err(|_| "state-unknown")? != plan.from
                    || self.history()? != before
                {
                    return Err("changed-outside");
                }
                Ok(before.into())
            }
            Step::Rollback => {
                let mut record = session
                    .current()
                    .map_err(|_| "state-unknown")?
                    .ok_or("changed")?;
                if receipt_digest(&record).ok() != plan.deployment {
                    return Err("changed");
                }
                session
                    .restore(&mut record, Database::Keep(plan.incident, cancel))
                    .map_err(|_| "rollback-failed")?;
                let after = host.finished_history().map_err(|_| "state-unknown")?;
                if !record.changes(&after).is_ok_and(|(_, back)| {
                    back.is_some_and(|a| {
                        a.ending.as_deref() == Some("succeeded") && a.proven == Some(true)
                    })
                }) {
                    return Err("changed-outside");
                }
                hash(&after).map_err(|_| "state-unknown")
            }
        }
    }

    fn history(&self) -> Decision<String> {
        self.session
            .host
            .finished_history()
            .and_then(|h| hash(&h))
            .map_err(|_| "state-unknown")
    }

    pub(crate) fn confirm(&self, plan: &Plan, expected: &str) -> Decision<()> {
        if self.session.host.binding != plan.configuration || self.history()? != expected {
            return Err("changed-outside");
        }
        if plan.step == Step::Rollback {
            let record = self
                .session
                .current()
                .map_err(|_| "receipt-unresolved")?
                .ok_or("receipt-unresolved")?;
            if record.incident != Some(plan.incident)
                || record.database.as_deref() != Some("keep")
                || record.previous != plan.to
                || !matches!(record.phase, Phase::Returning | Phase::Restored)
                || !self
                    .session
                    .show()
                    .is_ok_and(|view| view["state"] == "restored")
            {
                return Err("receipt-unresolved");
            }
        }
        Ok(())
    }
}

fn receipt_digest(record: &Record) -> Result<String> {
    Ok(record.view()?["digest"]
        .as_str()
        .context("missing receipt digest")?
        .to_owned())
}

impl Locked<'_> {
    pub(crate) fn hotfix_base(&self) -> Result<(String, String, String)> {
        let session = &self.session;
        let record = session
            .current()?
            .context("no-deployment. No Factory deployment record exists.")?;
        anyhow::ensure!(
            record.phase != Phase::Restored,
            "restored. The deployment returned to an older version."
        );
        anyhow::ensure!(
            matches!(record.phase, Phase::Verified | Phase::Proposed)
                && record.data_before.is_none(),
            "pending. Resolve the deployment before starting a hotfix."
        );
        let history = session
            .host
            .finished_history()
            .context("pending. Check unfinished Orcargo changes.")?;
        anyhow::ensure!(
            record.configuration == session.host.binding
                && record.changes(&history).is_ok_and(|(update, back)| {
                    back.is_none()
                        && update.ending.as_deref() == Some("succeeded")
                        && record.update.as_ref() == Some(update)
                }),
            "changed-outside. The recorded update is no longer the last change."
        );
        let version = session
            .host
            .outage_version()
            .context("different-versions. Every service must report the same version.")?;
        anyhow::ensure!(
            version == record.release.version,
            "different-versions. The services must report the recorded version."
        );
        Ok((version, record.release.digest, record.release.approval))
    }
}
