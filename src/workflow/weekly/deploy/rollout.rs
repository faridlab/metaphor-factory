use super::orcargo::{Attempt, History};
use super::{
    Context, Kind, Phase, Record, Release, Result, Session, Value, Way, ensure, hash, json, now,
};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
pub(super) enum Database<'a> {
    Restore,
    Keep(i64, &'a AtomicBool),
}

impl Record {
    // Match the whole old prefix and only one exact change, optionally followed
    // by its reverse. A coincidental version in an older attempt is not proof.
    pub(super) fn changes<'a>(
        &self,
        history: &'a History,
    ) -> Result<(&'a Attempt, Option<&'a Attempt>)> {
        let (prefix, tail) = history
            .attempts
            .split_at_checked(self.attempts)
            .context("history shortened")?;
        ensure!(hash(&prefix)? == self.prefix, "history changed");
        let [update, rest @ ..] = tail else {
            anyhow::bail!("missing update");
        };
        ensure!(
            update.kind == "update"
                && update.from == self.previous
                && update.to == self.release.version
                && update.started >= self.backup.finished.context("missing backup time")?
                && update.finished.is_some_and(|end| end >= update.started)
                && self.update.as_ref().is_none_or(|saved| saved == update)
                && matches!(
                    update.ending.as_deref(),
                    Some("restored" | "failed" | "succeeded")
                ),
            "unproven update"
        );
        match rest {
            [] => Ok((update, None)),
            [back]
                if back.kind == "rollback"
                    && back.from == update.to
                    && back.to == update.from
                    && Some(back.started) >= update.finished
                    && back.finished.is_some_and(|end| end >= back.started)
                    && matches!(
                        back.ending.as_deref(),
                        Some("succeeded" | "restored" | "failed")
                    ) =>
            {
                Ok((update, Some(back)))
            }
            _ => anyhow::bail!("unproven rollback"),
        }
    }

    fn elapsed(&mut self) -> Result<()> {
        if self.rollout.is_none() {
            self.duration_ms = now()?.saturating_sub(self.started_ms);
        }
        Ok(())
    }
}

impl Session<'_> {
    pub(super) fn prepare(
        &self,
        release: &Release,
        practice: bool,
        confirm: impl FnOnce(&str) -> Result<()>,
    ) -> Result<Record> {
        let started_ms = now()?;
        let production = self.host.config.kind == Kind::Production;
        ensure!(
            !(self.pending()? || practice && production),
            "cannot start this deployment"
        );
        self.host.supported()?;
        let initial = self.host.status()?;
        let previous = initial.version()?;
        self.host.undivided(&previous)?;
        release.require_upgrade(&previous)?;
        ensure!(
            !practice || previous == release.previous,
            "unexpected running version"
        );
        let (check, before) = self.host.preflight()?;
        let data_before = practice.then(|| self.host.data()).transpose()?;
        let (production_approval, confirmations) = production
            .then(|| self.consume(release, &previous, confirm))
            .transpose()?
            .map_or_else(
                || (None, Vec::new()),
                |(id, confirmation)| (Some(id), confirmation.into_iter().collect()),
            );
        ensure!(self.host.run(&["backup"])?.success(), "backup failed");
        let history = self.host.history()?;
        let [backup] = history
            .backups
            .strip_prefix(before.backups.as_slice())
            .context("backup history changed")?
        else {
            anyhow::bail!("expected one new backup");
        };
        let after = self.host.status()?;
        ensure!(
            backup.succeeded == Some(true)
                && backup.finished.is_some_and(|end| end >= backup.started)
                && backup.version.as_ref() == Some(&previous)
                && history.attempts == before.attempts
                && after.passed()
                && after.version()? == previous,
            "missing backup or target changed"
        );
        self.host.unheld()?;
        let mut record = Record {
            target: self.name.into(),
            configuration: self.host.binding.clone(),
            release: release.clone(),
            production_approval,
            confirmations,
            previous,
            backup: backup.clone(),
            preflight: json!({"check":check,"before_backup":initial.outcome,"after_backup":after.outcome}),
            settlement: None,
            attempts: history.attempts.len(),
            prefix: hash(&history.attempts)?,
            update: None,
            checks: Value::Null,
            rollback: None,
            recovery: Value::Null,
            data_before,
            data_after: None,
            planted: false,
            drill_count: history.drills.len(),
            drill: None,
            phase: Phase::Started,
            started_ms,
            returning_ms: None,
            recovery_ms: None,
            duration_ms: 0,
            database: None,
            incident: None,
            rollout: self
                .host
                .config
                .stages
                .as_ref()
                .map(super::stages::Rollout::new),
        };
        if record.rollout.is_some() {
            self.host.set_share(&record, 0).context(
                "could not put all requests on the previous version. Nothing was deployed",
            )?;
        }
        self.persist(&mut record)?;
        Ok(record)
    }

    pub fn start(
        &self,
        release: &Release,
        practice: bool,
        confirm: impl FnOnce(&str) -> Result<()>,
    ) -> Result<Value> {
        let mut record = self.prepare(release, practice, confirm)?;
        let result = self.host.run(&["update", &release.version, "-y"]);
        let success = result.is_ok_and(|out| out.success());
        let mut view = self.reconcile(&mut record, true, success)?;
        self.suggest_back(&mut view);
        Ok(view)
    }

    pub(super) fn reconciled(&self) -> Result<Value> {
        let Some(mut record) = self.current()? else {
            return Ok(json!({"state":"no deployment"}));
        };
        // A changed configuration is no proof for the earlier one. Its digest
        // stays visible, so that an operator can settle the deployment.
        if !record.phase.pending()
            || record.phase == Phase::Blocked
            || record.configuration != self.host.binding
        {
            return record.view();
        }
        self.host.supported()?;
        if record.phase == Phase::Drilling {
            return self.finish_drill(&mut record, true);
        }
        self.reconcile(&mut record, false, true)
    }

    fn reconcile(&self, record: &mut Record, active: bool, success: bool) -> Result<Value> {
        let Ok(history) = self.host.history() else {
            return self.uncertain(record);
        };
        let Ok((update, back)) = record.changes(&history) else {
            return self.uncertain(record);
        };
        record.update = Some(update.clone());
        if let Some(attempt) = back {
            record.rollback = Some(attempt.clone());
            if attempt.ending.as_deref() != Some("succeeded")
                || attempt.proven != Some(true)
                || (record.phase == Phase::Returning && !success)
            {
                record.phase = Phase::Blocked;
                record.elapsed()?;
                return self.persist(record);
            }
            return self.recovered(record, active);
        }
        if record.phase == Phase::Returning && record.staged() {
            record.phase = Phase::Proposed;
            record.returning_ms = None;
            record.incident = None;
            record.database = None;
            return self.persist(record);
        }
        if record.phase == Phase::Staged {
            return self.review_stage(record);
        }
        if matches!(record.phase, Phase::Returning | Phase::Proposed) {
            return record.view();
        }
        if update.ending.as_deref() == Some("restored") {
            return self.recovered(record, false);
        }
        if update.ending.as_deref() == Some("succeeded") {
            record.checks = self.host.verify(&record.release.version);
            if success && record.checks["passed"] == true {
                if record.staged() {
                    return self.begin_stages(record, active);
                }
                if record.data_before.is_none() {
                    record.phase = Phase::Verified;
                    record.elapsed()?;
                    return self.persist(record);
                }
                // The only simulated failure. Normal checks must have passed.
                record.planted = true;
                record.checks["practice_check"] = json!("failed");
                record.checks["passed"] = json!(false);
            }
        }
        self.propose(record, active)
    }

    pub(super) fn propose(&self, record: &mut Record, active: bool) -> Result<Value> {
        record.phase = Phase::Proposed;
        record.elapsed()?;
        let proposal = self.persist(record)?;
        if active
            && self.host.config.kind == Kind::Test
            && (self.host.config.way_back == Way::Automatic || record.data_before.is_some())
        {
            return self.restore(record, Database::Restore);
        }
        Ok(proposal)
    }

    fn uncertain(&self, record: &mut Record) -> Result<Value> {
        if record.staged() {
            let mut view = record.view()?;
            view.as_object_mut()
                .context("invalid deployment view")?
                .remove("command");
            view["problem"] = json!(format!(
                "Orcargo history cannot be read or does not match this deployment. Nothing was changed. Run deploy show {} again or return by hand and run deploy settle.",
                self.name
            ));
            return Ok(view);
        }
        if record.phase == Phase::Proposed {
            record.phase = Phase::Blocked;
            return self.persist(record);
        }
        record.view()
    }

    pub fn back(&self, id: &str, confirm: impl FnOnce(&str) -> Result<()>) -> Result<Value> {
        let mut record = self.current()?.context("no deployment")?;
        if matches!(record.phase, Phase::Returning | Phase::Drilling) {
            return self.show();
        }
        ensure!(
            matches!(record.phase, Phase::Proposed | Phase::Staged)
                && record.view()?["digest"] == id
                && record.configuration == self.host.binding,
            crate::history::Refused::Evidence("expected the current proposed deployment digest")
        );
        self.host.supported()?;
        if self.authority.is_some() {
            let choice = if record.staged() {
                super::signing::Choice::Keep
            } else {
                super::signing::Choice::Back
            };
            self.confirm_recovery(&mut record, id, choice)?;
        } else if record.staged() {
            eprintln!(
                "Return {} to {}, database: \"keep\"",
                self.name, record.previous
            );
        } else {
            eprintln!(
                "Restore the database and return {} to {}",
                self.name, record.previous
            );
        }
        confirm(id)?;
        self.restore(&mut record, Database::Restore)
    }

    pub(super) fn restore(&self, record: &mut Record, database: Database<'_>) -> Result<Value> {
        let history = self.host.history()?;
        let (update, back) = match record.changes(&history) {
            Ok(changes) => changes,
            Err(_) if matches!(database, Database::Restore) => return self.uncertain(record),
            Err(error) => return Err(error),
        };
        if let Database::Keep(incident, _) = database {
            ensure!(
                back.is_none() && update.ending.as_deref() == Some("succeeded"),
                "change before rollback"
            );
            record.incident = Some(incident);
        } else if back.is_some() {
            return self.reconcile(record, false, true);
        }
        let keep = record.staged() || matches!(database, Database::Keep(..));
        if keep {
            record.database = Some("keep".into());
        }
        record.phase = Phase::Returning;
        record.returning_ms = Some(now()?);
        self.persist(record)?;
        let check_incident = || -> Result<()> {
            if let Database::Keep(_, cancel) = database {
                self.host.unheld()?;
                let fresh = self.host.history()?;
                ensure!(
                    self.host.config.current_config() && history.attempts == fresh.attempts,
                    "change before rollback"
                );
                ensure!(!cancel.load(Ordering::Relaxed), "watch stopped");
            }
            Ok(())
        };
        check_incident()?;
        if record.staged() {
            // Rolling back the new side also ends exposure if routing failed.
            let _ = self.host.set_share(record, 0);
            check_incident()?;
        }
        let mode = if keep { "keep" } else { "restore" };
        let result = self.host.run(&["rollback", "--database", mode, "-y"]);
        if let Database::Keep(..) = database {
            ensure!(result?.success(), "rollback failed");
            let after = self.host.history()?;
            let (_, back) = record.changes(&after)?;
            ensure!(
                back.is_some_and(
                    |a| a.ending.as_deref() == Some("succeeded") && a.proven == Some(true)
                ),
                "rollback unproven"
            );
            return record.view();
        }
        self.reconcile(record, true, result.is_ok_and(|out| out.success()))
    }

    fn recovered(&self, record: &mut Record, active: bool) -> Result<Value> {
        record.recovery = self.host.verify(&record.previous);
        if record.staged() && self.host.undivided(&record.previous).is_err() {
            record.recovery["passed"] = json!(false);
            record.recovery["traffic"] = json!(false);
        }
        record.recovery_ms = if let Some(start) = record.returning_ms {
            Some(now()?.saturating_sub(start))
        } else {
            record
                .rollback
                .as_ref()
                .and_then(|a| a.finished.map(|end| (end - a.started).saturating_mul(1000)))
        };
        record.elapsed()?;
        if record.recovery["passed"] != true {
            record.phase = Phase::Blocked;
            return self.persist(record);
        }
        if record.data_before.is_none() {
            record.phase = Phase::Restored;
        } else {
            record.data_after = self.host.data().ok();
            if active {
                record.phase = Phase::Drilling;
                self.persist(record)?;
                let result = self.host.run(&["restore-drill"]);
                return self.finish_drill(record, result.is_ok_and(|out| out.success()));
            }
            record.phase = Phase::PracticeFailed;
        }
        self.persist(record)
    }

    fn finish_drill(&self, record: &mut Record, success: bool) -> Result<Value> {
        let Ok(history) = self.host.history() else {
            return record.view();
        };
        let Some([drill]) = history.drills.get(record.drill_count..) else {
            return record.view();
        };
        if drill.finished.is_none_or(|end| end < drill.started) || drill.version.is_some() {
            return record.view();
        }
        record.drill = Some(drill.clone());
        record.phase = if success
            && drill.succeeded == Some(true)
            && record.planted
            && record.data_before == record.data_after
            && record
                .changes(&history)
                .is_ok_and(|(_, back)| back.is_some() && back == record.rollback.as_ref())
        {
            Phase::Practised
        } else {
            Phase::PracticeFailed
        };
        record.elapsed()?;
        self.persist(record)
    }
}
