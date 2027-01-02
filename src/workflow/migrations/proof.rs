//! Exercise each new migration on top of the preceding successful reapplication.
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{
    Assessment, GateRecord, GateRun, NAME, WorkflowError, cleanup,
    database::{Database, Snapshot, capture, failure},
};
use crate::{
    gate_diagnostics::Redactor,
    gates::{GateError, GateFailure, verify_revision},
    handoff::GateOutcome,
    supervisor,
};

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

impl GateRun<'_> {
    pub(in crate::workflow) fn verify(
        &self,
        plan: &Assessment,
        artifact: &Path,
    ) -> Result<GateRecord, WorkflowError> {
        let record = self.receipt(plan, artifact)?;
        if record.outcome != GateOutcome::Passed {
            return Err(WorkflowError::GateHeld(
                record
                    .redacted_log()
                    .lines()
                    .last()
                    .unwrap_or(NAME)
                    .to_owned(),
            ));
        }
        Ok(record)
    }

    pub(super) fn receipt(
        &self,
        plan: &Assessment,
        artifact: &Path,
    ) -> Result<GateRecord, WorkflowError> {
        let step = crate::workflow::steps::Step::new(
            self.store,
            self.run,
            &self.changes.base,
            &self.changes.tested,
        );
        let mut record =
            self.policy
                .resource_limits
                .run(self.store, self.run, &[], self.cancel, || {
                    step.check(NAME, || self.execute(plan))
                })?;
        record.persist(artifact)?;
        if record.cancelled() {
            return Err(WorkflowError::Cancelled);
        }
        Ok(record)
    }

    pub(super) fn execute(&self, plan: &Assessment) -> Result<GateRecord, WorkflowError> {
        verify_revision(self.root, &self.changes.tested)?;
        let started_at = millis(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        );
        let start = Instant::now();
        let mut log = String::new();
        let result = self
            .scenario(plan, false, &mut log)
            .and_then(|()| self.scenario(plan, true, &mut log));
        let reason = match result {
            Ok(()) => {
                verify_revision(self.root, &self.changes.tested)?;
                None
            }
            Err(WorkflowError::GateHeld(message)) => {
                let _ = writeln!(log, "{message}");
                Some(GateFailure::Migration)
            }
            Err(WorkflowError::Gate(GateError::Execution(error)))
                if !matches!(error, supervisor::ExecutionError::Cleanup { .. }) =>
            {
                let _ = writeln!(log, "Migration command failed: {error}");
                Some(GateFailure::from(&error))
            }
            Err(error) => return Err(error),
        };
        let log = Redactor::for_process().text(&log);
        let scanner = self.policy.scanner(self.store.state_dir()?);
        scanner.check("migration log", &log)?;
        scanner.check("gate environment", self.environment)?;
        let mut record = GateRecord::built_in(
            NAME,
            &self.changes.tested,
            self.environment,
            started_at,
            millis(start.elapsed()),
            reason,
            log,
        );
        record.bind_policy(&self.policy.digest);
        Ok(record)
    }

    fn scenario(
        &self,
        plan: &Assessment,
        populated: bool,
        log: &mut String,
    ) -> Result<(), WorkflowError> {
        supervisor::check_cancel(self.cancel).map_err(GateError::from)?;
        let _ = writeln!(log, "{}", if populated { "populated" } else { "empty" });
        let result = timed(log, "create", || Database::create(self)).and_then(|db| {
            let workspace = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()?;
            for file in &plan.base {
                self.stage(workspace.path(), file, true)?;
            }
            Trial {
                gate: self,
                db: &db,
                root: workspace.path(),
                log,
            }
            .prove(plan, populated)
        });
        if !result.as_ref().is_err_and(WorkflowError::unconfirmed_stop) {
            timed(log, "cleanup", || {
                Ok(cleanup(self.store, self.run, Some(self.policy))?)
            })?;
        }
        result
    }

    fn stage(&self, dir: &Path, file: &Path, base: bool) -> Result<(), WorkflowError> {
        let path = dir.join(file);
        let revision = if base {
            &self.changes.base
        } else {
            &self.changes.tested
        };
        fs::create_dir_all(path.parent().ok_or(WorkflowError::MigrationPolicy)?)?;
        super::super::write_private(&path, &self.blob(revision, file)?)
    }
}

fn timed<T>(
    log: &mut String,
    label: &str,
    operation: impl FnOnce() -> Result<T, WorkflowError>,
) -> Result<T, WorkflowError> {
    let start = Instant::now();
    let result = operation();
    let _ = writeln!(log, "{label} duration_ms={}", millis(start.elapsed()));
    result
}

struct Trial<'a> {
    gate: &'a GateRun<'a>,
    db: &'a Database,
    root: &'a Path,
    log: &'a mut String,
}

impl Trial<'_> {
    fn prove(&mut self, plan: &Assessment, populated: bool) -> Result<(), WorkflowError> {
        let settings = self.gate.settings()?;
        self.command("apply_all", &settings.apply_all, None)?;
        let mut before = self.snapshot()?;
        if populated {
            if let Some(argv) = &settings.load_data {
                self.command("load_data", argv, None)?;
            } else {
                timed(self.log, "load_data (default values)", || {
                    self.db.seed(self.gate, &before)
                })?;
            }
            let seeded = self.snapshot()?;
            before.no_loss(&seeded)?;
            if seeded.schema != before.schema
                || (!before.rows.is_empty() && seeded.rows == before.rows)
            {
                return Err(failure(
                    "load_data must add rows without changing the schema",
                ));
            }
            before = seeded;
        }
        for step in &plan.steps {
            self.gate.stage(self.root, &step.up, false)?;
            if step.up != step.down {
                self.gate.stage(self.root, &step.down, false)?;
            }
            let _ = writeln!(
                self.log,
                "migration {}",
                step.up.display().to_string().escape_debug()
            );
            self.command("apply_one", &settings.apply_one, Some(&step.up))?;
            let after = self.snapshot()?;
            before.no_loss(&after)?;
            if after.schema == before.schema && after.rows == before.rows {
                return Err(failure(
                    "no observable schema or row count change after apply_one",
                ));
            }
            self.command("rollback_one", &settings.rollback_one, Some(&step.down))?;
            before.compare(&self.snapshot()?, "rollback_one")?;
            self.command("reapply", &settings.apply_one, Some(&step.up))?;
            after.compare(&self.snapshot()?, "reapply")?;
            before = after;
        }
        Ok(())
    }

    fn snapshot(&mut self) -> Result<Snapshot, WorkflowError> {
        supervisor::check_cancel(self.gate.cancel).map_err(GateError::from)?;
        let state = timed(self.log, "snapshot", || self.db.snapshot(self.gate))?;
        let _ = writeln!(self.log, "rows={}", serde_json::to_string(&state.rows)?);
        Ok(state)
    }

    fn command(
        &mut self,
        label: &str,
        argv: &[String],
        migration: Option<&Path>,
    ) -> Result<(), WorkflowError> {
        let mut cmd = Command::new(&argv[0]);
        cmd.current_dir(self.root)
            .args(&argv[1..])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("FACTORY_DATABASE", self.db.name());
        if let Some(file) = migration {
            cmd.env("FACTORY_MIGRATION", file);
        }
        let pg = self.gate.settings()?.postgres.as_ref();
        if let Some(server) = pg {
            server.configure(&mut cmd, self.db.name());
        }
        let database = self.db.name();
        let start = Instant::now();
        let stop = AtomicBool::new(false);
        let mut longest = None;
        let (result, duration) = std::thread::scope(|scope| {
            if let Some(server) = pg {
                let stop = &stop;
                let sample = &mut longest;
                scope.spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        *sample = (*sample).max(server.wait_sample(database, stop));
                        std::thread::sleep(Duration::from_millis(50));
                    }
                });
            }
            let result = capture(cmd, self.gate.timeout(), self.gate.cancel);
            stop.store(true, Ordering::Relaxed);
            (result, millis(start.elapsed()))
        });
        let wait = longest.map_or_else(|| "not measured".to_owned(), |ms| format!("{ms} ms"));
        let _ = writeln!(
            self.log,
            "{label} duration_ms={duration} longest_lock_wait={wait}"
        );
        match result {
            Ok(_) => Ok(()),
            Err(WorkflowError::GateHeld(_)) => Err(failure(&format!("{label} failed"))),
            Err(error) => Err(error),
        }
    }
}

impl Snapshot {
    fn no_loss(&self, next: &Self) -> Result<(), WorkflowError> {
        for (table, count) in &self.rows {
            let actual = next.rows.get(table).copied().unwrap_or_default();
            if actual < *count {
                return Err(failure(&format!(
                    "lost rows in table {table:?}: {count} became {actual}"
                )));
            }
        }
        Ok(())
    }

    fn compare(&self, actual: &Self, step: &str) -> Result<(), WorkflowError> {
        self.no_loss(actual)?;
        if self.schema != actual.schema {
            return Err(failure(&format!("schema mismatch after {step}")));
        }
        if self.rows != actual.rows {
            return Err(failure(&format!("row counts differ after {step}")));
        }
        Ok(())
    }
}
