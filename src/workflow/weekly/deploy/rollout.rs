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
        self.duration_ms = now()?.saturating_sub(self.started_ms);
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
        let record = Record {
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
        };
        self.save(&record)?;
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
                return self.save(record);
            }
            return self.recovered(record, active);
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
                if record.data_before.is_none() {
                    record.phase = Phase::Verified;
                    record.elapsed()?;
                    return self.save(record);
                }
                // The only simulated failure. Normal checks must have passed.
                record.planted = true;
                record.checks["practice_check"] = json!("failed");
                record.checks["passed"] = json!(false);
            }
        }
        record.phase = Phase::Proposed;
        record.elapsed()?;
        let proposal = self.save(record)?;
        if active
            && self.host.config.kind == Kind::Test
            && (self.host.config.way_back == Way::Automatic || record.data_before.is_some())
        {
            return self.restore(record, Database::Restore);
        }
        Ok(proposal)
    }

    fn uncertain(&self, record: &mut Record) -> Result<Value> {
        if record.phase == Phase::Proposed {
            record.phase = Phase::Blocked;
            return self.save(record);
        }
        record.view()
    }

    pub fn back(&self, id: &str, confirm: impl FnOnce(&str) -> Result<()>) -> Result<Value> {
        let mut record = self.current()?.context("no deployment")?;
        if matches!(record.phase, Phase::Returning | Phase::Drilling) {
            return self.show();
        }
        ensure!(
            record.phase == Phase::Proposed
                && record.view()?["digest"] == id
                && record.configuration == self.host.binding,
            crate::history::Refused::Evidence("expected the current proposed deployment digest")
        );
        self.host.supported()?;
        if self.authority.is_some() {
            self.confirm_recovery(&mut record, id, super::signing::Choice::Back)?;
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
            record.database = Some("keep".into());
        } else if back.is_some() {
            return self.reconcile(record, false, true);
        }
        record.phase = Phase::Returning;
        record.returning_ms = Some(now()?);
        self.save(record)?;
        let mode = match database {
            Database::Restore => "restore",
            Database::Keep(_, cancel) => {
                self.host.unheld()?;
                let fresh = self.host.history()?;
                ensure!(
                    self.host.config.current_config() && history.attempts == fresh.attempts,
                    "change before rollback"
                );
                ensure!(!cancel.load(Ordering::Relaxed), "watch stopped");
                "keep"
            }
        };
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
            return self.save(record);
        }
        if record.data_before.is_none() {
            record.phase = Phase::Restored;
        } else {
            record.data_after = self.host.data().ok();
            if active {
                record.phase = Phase::Drilling;
                self.save(record)?;
                let result = self.host.run(&["restore-drill"]);
                return self.finish_drill(record, result.is_ok_and(|out| out.success()));
            }
            record.phase = Phase::PracticeFailed;
        }
        self.save(record)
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
        self.save(record)
    }
}
