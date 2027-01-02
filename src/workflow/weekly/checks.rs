use std::num::NonZeroU32;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Job, Policy, Revision, Store, digest, fs, git, risks, safety, save, slots, timed};
use crate::gates::{Gate, GateRecord, Operation};
use crate::handoff::GateOutcome;
use crate::isolation::Worker;
use crate::run::{RunId, RunStatus, TaskRef};
use crate::workflow::{Changes, Inputs, Round, WorkflowError, browser, hidden, migrations, repair};
use crate::worktree::Worktree;

pub(super) fn validate(policy: &Policy) -> Result<()> {
    let doc = &policy.document;
    ensure!(!doc.is_report(), "weekly needs a local full-check policy");
    for gate in &doc.gates {
        ensure!(
            !matches!(gate.operation, Operation::Ci(_)),
            "weekly checks require offline gates"
        );
        if let Operation::Orcargo { config, .. } = &gate.operation {
            crate::worktree::approve_path(config, std::slice::from_ref(config))?;
        }
    }
    Ok(())
}

pub(super) fn order<'a>(policy: &'a Policy, register: &risks::Register) -> Vec<&'a str> {
    let mut names: Vec<_> = policy
        .document
        .gates
        .iter()
        .map(crate::gates::Gate::name)
        .collect();
    if policy.document.migrations.is_some() {
        names.push(migrations::NAME);
    }
    if policy.document.browser.is_some() {
        names.push(browser::NAME);
    }
    if policy.hidden.is_some() {
        names.push(hidden::NAME);
    }
    names.sort_by_key(|name| register.priority(name));
    names
}

// Only a scheduled job has a history to reuse or diagnose against.
struct Full<'a> {
    tracker: &'static str,
    weekly: Option<&'a Job<'a>>,
    source: &'a Path,
    revision: &'a Revision,
    policy: &'a Policy,
    directory: &'a Path,
    worker: Option<&'a crate::isolation::WorkerConfig>,
    state: &'a Path,
}

impl<'a> From<&'a Job<'_>> for Full<'a> {
    fn from(job: &'a Job<'_>) -> Self {
        Self {
            tracker: "factory-weekly",
            weekly: Some(job),
            source: &job.source,
            revision: &job.revision,
            policy: &job.policy,
            directory: &job.directory,
            worker: job.batch.operator.worker,
            state: job.batch.operator.state,
        }
    }
}

impl Full<'_> {
    fn available(&self) -> Result<()> {
        if let Some(job) = self.weekly {
            return job.available();
        }
        let floor = self.policy.resource_limits.min_free_memory_bytes;
        ensure!(
            floor == 0 || slots::free_memory().is_some_and(|bytes| bytes >= floor),
            "low or unknown free memory"
        );
        self.policy.resource_limits.check_disk(self.state)?;
        Ok(())
    }
    fn history(&self) -> &Path {
        self.weekly
            .map_or(self.directory, |job| job.history.as_path())
    }
}

fn recheck_job<'a>(
    store: &'a Store,
    policy: &'a Policy,
    source: &'a Path,
    revision: &'a Revision,
    directory: &'a Path,
    worker: Option<&'a crate::isolation::WorkerConfig>,
) -> Result<Full<'a>> {
    validate(policy)?;
    ensure!(
        policy.document.hidden_scenarios.is_none() || policy.hidden.is_some(),
        "missing hidden scenario binding"
    );
    if worker.is_some() {
        policy.verify_worker()?;
    } else {
        ensure!(
            !policy.requires_container(),
            "recheck needs an unattended worker"
        );
    }
    git::check_lfs(source, revision.as_str())?;
    Ok(Full {
        tracker: "factory-recheck",
        weekly: None,
        source,
        revision,
        policy,
        directory,
        worker,
        state: store.state_dir()?,
    })
}

pub(crate) fn recheck(
    store: &Store,
    policy: &Policy,
    source: &Path,
    revision: &Revision,
    directory: &Path,
    worker: Option<&crate::isolation::WorkerConfig>,
) -> Result<(usize, Vec<String>)> {
    let job = recheck_job(store, policy, source, revision, directory, worker)?;
    let names = order(policy, &risks::Register::default());
    ensure!(!names.is_empty(), "no mandatory checks");
    let row = run_full(
        &job,
        store,
        &names,
        &AtomicBool::new(false),
        &mut Vec::new(),
    )?;
    let mut failed = Vec::new();
    for (index, &name) in names.iter().enumerate() {
        let gate = &row["gates"][index];
        if gate["name"] != name
            || gate["outcome"] != "passed"
            || gate["policy"] != policy.digest
            || proof(gate).as_ref() != Some(revision)
        {
            failed.push(name.to_owned());
        }
    }
    ensure!(
        !failed.is_empty()
            || (row["status"] == "green"
                && row["revision"] == revision.as_str()
                && row["gates"]
                    .as_array()
                    .is_some_and(|items| items.len() == names.len())),
        "invalid full check result"
    );
    save(&directory.join("checks.json"), &row)?;
    Ok((names.len(), failed))
}

// All the operations see the preceding outputs, but each has a separate
// timeout, resource reservation and private receipt.
pub(crate) fn rebuild(
    store: &Store,
    policy: &Policy,
    source: &Path,
    revision: &Revision,
    worker: Option<&crate::isolation::WorkerConfig>,
    (directory, programs): (&Path, &[Gate]),
    mut inspect: impl FnMut(usize, &Path) -> Result<()>,
) -> Result<()> {
    let job = recheck_job(store, policy, source, revision, directory, worker)?;
    let cancel = AtomicBool::new(false);
    with_suite(&job, store, &cancel, |suite| {
        suite.with_copy(revision, &directory.join("copy"), &cancel, |checkout| {
            crate::gates::verify_revision(checkout.path(), revision)?;
            for (index, gate) in programs.iter().enumerate() {
                slots::check_cancel(&cancel)?;
                job.available()
                    .map_err(|error| WorkflowError::Resources(error.to_string()))?;
                let dir = directory.join(format!("program-{index}"));
                fs::create_dir(&dir)?;
                let record =
                    suite.execute(gate.name(), revision, &dir, &cancel, checkout, Some(gate))?;
                let log = record
                    .diagnostics
                    .as_ref()
                    .and_then(|data| data.output_artifact.as_ref())
                    .map_or_else(|| dir.join("receipt.json"), |path| dir.join(path));
                let code = record
                    .exit_code
                    .map_or_else(|| "unavailable".into(), |n| n.to_string());
                let problem = |reason: &str| {
                    WorkflowError::GateHeld(format!(
                        "{}: {reason} (exit code {code}, private log {})",
                        gate.name(),
                        log.display()
                    ))
                };
                if record.outcome != GateOutcome::Passed {
                    let reason = record
                        .diagnostics
                        .as_ref()
                        .and_then(|data| data.failure_reason);
                    return Err(problem(&json!(reason).to_string()));
                }
                checkout
                    .check_parent(revision)
                    .and_then(|()| checkout.check_links(&[]))
                    .map_err(|error| problem(&error.to_string()))?;
                inspect(index, checkout.path()).map_err(|error| problem(&format!("{error:#}")))?;
            }
            Ok(())
        })?;
        Ok(json!({"status":"green"}))
    })?;
    Ok(())
}

pub(super) fn run(
    job: &Job<'_>,
    store: &Store,
    order: &[&str],
    cancel: &AtomicBool,
    decisions: &mut Vec<String>,
) -> Result<Value> {
    run_full(&job.into(), store, order, cancel, decisions)
}

fn run_full(
    job: &Full<'_>,
    store: &Store,
    order: &[&str],
    cancel: &AtomicBool,
    decisions: &mut Vec<String>,
) -> Result<Value> {
    with_suite(job, store, cancel, |suite| {
        suite.collect(order, cancel, decisions)
    })
}

fn with_suite(
    job: &Full<'_>,
    store: &Store,
    cancel: &AtomicBool,
    run_checks: impl FnOnce(&Suite<'_>) -> Result<Value>,
) -> Result<Value> {
    let _environment = job
        .policy
        .document
        .gates
        .iter()
        .any(|g| matches!(g.operation, Operation::Orcargo { .. }))
        .then(|| store.lock_orcargo())
        .transpose()?;
    job.available()?;
    // Use the normal run ID namespace for resource and process recovery.
    let run = store
        .register(TaskRef::new(job.tracker.into(), NonZeroU32::MIN)?)?
        .id;
    let _lease = store.lock_workflow(run)?;
    let _scope = safety::for_run(run);
    store.set_status(run, RunStatus::Checking)?;
    save(&job.directory.join("run.json"), &run)?;
    let result = (|| -> Result<Value> {
        let worker = job
            .worker
            .map(|config| config.open_with_cancel(cancel))
            .transpose()?;
        let ticket = worker
            .as_ref()
            .map(|w| w.record(job.state, run))
            .transpose()?;
        let suite = Suite {
            job,
            store,
            run,
            worker: worker.as_ref(),
        };
        let result = run_checks(&suite);
        if let (Some(worker), Some(path)) = (worker, ticket) {
            worker.finish_recorded(&path)?;
        }
        result
    })();
    if result
        .as_ref()
        .is_ok_and(|value| value["status"] == "green")
    {
        store.set_status(run, RunStatus::ReportReady)?;
    } else {
        let failed = WorkflowError::GateHeld("weekly".into());
        let error = result
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<WorkflowError>())
            .unwrap_or(&failed);
        store.stop_with_error(run, RunStatus::Failed, error, job.policy.scanner(job.state))?;
    }
    result
}

impl Suite<'_> {
    fn collect(
        &self,
        order: &[&str],
        cancel: &AtomicBool,
        decisions: &mut Vec<String>,
    ) -> Result<Value> {
        let job = self.job;
        let mut gates = Vec::new();
        let mut failed_checks = Vec::new();
        let mut green = true;
        for (index, &name) in order.iter().enumerate() {
            let good = job
                .history()
                .join(format!("good-{}.json", digest(name.as_bytes())));
            if job.weekly.is_some_and(|batch| batch.resume_release) && good.try_exists()? {
                let saved: Value = serde_json::from_slice(&fs::read(&good)?)?;
                ensure!(
                    saved["name"] == name
                        && saved["policy"] == job.policy.digest
                        && proof(&saved).as_ref() == Some(job.revision),
                    "changed release gate receipt"
                );
                gates.push(saved);
                continue;
            }
            let dir = job.directory.join(format!("gate-{index}"));
            let check = self.check(name, job.revision, &dir, cancel);
            let record = match check {
                Ok(record) => record,
                Err(error) => {
                    green = false;
                    decisions.push(format!("{name}: {error}"));
                    gates.push(json!({"name":name,"outcome":"unavailable"}));
                    if error.unconfirmed_stop() {
                        return Err(error.into());
                    }
                    if error.cancelled() {
                        break;
                    }
                    continue;
                }
            };
            let receipt = dir.join("receipt.json");
            let evidence = json!({"name":name,"outcome":record.outcome,"receipt":receipt,
            "sha256":digest(&fs::read(&receipt)?),"revision":record.revision,"policy":job.policy.digest});
            if record.outcome == GateOutcome::Passed {
                save(&good, &evidence)?;
            } else {
                green = false;
                decisions.push(format!("Inspect {name} at {}", receipt.display()));
                if job.weekly.is_some() && record.outcome == GateOutcome::Failed {
                    failed_checks.push((record, dir, good));
                }
            }
            gates.push(evidence);
        }
        // Give every primary gate a chance before spending time on diagnosis.
        let mut failures = Vec::new();
        for (record, dir, good) in failed_checks {
            failures.push(self.failure(&record, &dir, &good)?);
        }
        Ok(
            json!({"status":if green {"green"} else {"red"}, "revision":job.revision,
        "directory":job.directory,"run":self.run,"gates":gates,"failures":failures}),
        )
    }
}

fn proof(evidence: &Value) -> Option<Revision> {
    let bytes = fs::read(evidence["receipt"].as_str()?).ok()?;
    let record: GateRecord = serde_json::from_slice(&bytes).ok()?;
    (digest(&bytes) == evidence["sha256"]
        && record.outcome == GateOutcome::Passed
        && record.bound_to(evidence["policy"].as_str()?)
        && record.reused_from.is_none()
        && record.skipped.is_none()
        && record.revision.as_str() == evidence["revision"]
        && record.name == evidence["name"])
        .then_some(record.revision)
}

pub(super) fn verify_saved(row: &mut Value) -> bool {
    if row["status"] == "did not run" {
        return true;
    }
    let intact = row["gates"].as_array().is_some_and(|gates| {
        !gates.is_empty()
            && gates.iter().all(|gate| {
                gate["outcome"] != "passed"
                    || proof(gate).is_some_and(|revision| revision.as_str() == row["revision"])
            })
            && row["cleared"].as_array().is_some_and(|risks| {
                risks.iter().all(|risk| {
                    gates.iter().any(|gate| {
                        gate["outcome"] == "passed"
                            && gate["name"] == risk["gate"]
                            && gate["receipt"] == risk["proof"]
                    })
                })
            })
    });
    if !intact {
        row["cleared"] = json!([]);
        row["patch"] = json!("");
        row["status"] = json!("red");
        row["decisions"] = json!(["Missing or changed gate receipt. Inspect the saved batch."]);
    }
    intact
}

struct Suite<'a> {
    job: &'a Full<'a>,
    store: &'a Store,
    run: RunId,
    worker: Option<&'a Worker>,
}

impl Suite<'_> {
    fn check(
        &self,
        name: &str,
        revision: &Revision,
        dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<GateRecord, WorkflowError> {
        self.with_copy(revision, dir, cancel, |checkout| {
            self.execute(name, revision, dir, cancel, checkout, None)
        })
    }

    fn with_copy<T>(
        &self,
        revision: &Revision,
        dir: &Path,
        cancel: &AtomicBool,
        action: impl FnOnce(&Worktree) -> Result<T, WorkflowError>,
    ) -> Result<T, WorkflowError> {
        let job = self.job;
        let _watch = crate::supervisor::watch_run(self.store, self.run, cancel)?;
        slots::check_cancel(cancel)?;
        job.available()
            .map_err(|error| WorkflowError::Resources(error.to_string()))?;
        fs::create_dir(dir)?;
        if revision != job.revision {
            git::check_lfs(job.source, revision.as_str())
                .map_err(crate::worktree::WorktreeError::from)?;
        }
        let temp = tempfile::tempdir_in(dir)?;
        let mount = if self.worker.is_some() {
            let root = slots::state(self.store)?.join("worktrees");
            fs::create_dir_all(&root)?;
            if !root.symlink_metadata()?.is_dir() {
                return Err(WorkflowError::Policy);
            }
            Some(
                tempfile::Builder::new()
                    .prefix(&format!("run-{}", self.run.get()))
                    .rand_bytes(0)
                    .tempdir_in(root)?,
            )
        } else {
            None
        };
        let checkout = Worktree::private_copy(job.source, revision, temp.path(), mount.as_ref())?;
        let result = action(&checkout);
        if result.as_ref().is_err_and(WorkflowError::unconfirmed_stop) {
            let _ = temp.keep();
            if let Some(mount) = mount {
                let _ = mount.keep();
            }
        }
        result
    }

    fn execute(
        &self,
        name: &str,
        revision: &Revision,
        dir: &Path,
        cancel: &AtomicBool,
        checkout: &Worktree,
        rebuild: Option<&Gate>,
    ) -> Result<GateRecord, WorkflowError> {
        let job = self.job;
        let policy = job.policy;
        checkout.check_links(&policy.document.write_paths)?;
        checkout.link_targets(revision, &policy.document.write_paths)?;
        let input = Inputs {
            run: self.run,
            source: job.source,
            workspace_root: job.source,
            expected_base: revision,
            scope: Path::new("."),
            state_dir: self.store.state_dir()?,
            environment: "weekly",
            task: "",
            brief: None,
            policy,
            orcargo: None,
            worker: self.worker,
        };
        let receipt = dir.join("receipt.json");
        let result = slots::with_slot(self.store, &input, cancel, |slot| {
            let round = Round {
                proposal: None,
                slot,
                store: self.store,
                input: &input,
                checkout,
                cancel,
                verify_claim: &|| Ok(()),
                number: None,
                history: crate::workflow::review_repair::History::default(),
                artifacts: dir,
            };
            if let Some(gate) =
                rebuild.or_else(|| policy.document.gates.iter().find(|g| g.name() == name))
            {
                if let Operation::Orcargo { config, target, .. } = &gate.operation {
                    gate.verify_target(
                        checkout.path(),
                        Some((&checkout.path().join(config), target)),
                    )?;
                }
                return round.run_gate(gate, revision, &receipt, None);
            }
            let changes = Changes {
                base: revision.clone(),
                tested: revision.clone(),
                files: Vec::new(),
            };
            if name == migrations::NAME {
                return migrations::GateRun::new(&round, &changes).full(dir);
            }
            if name == browser::NAME
                && let Some(browser) = &policy.document.browser
            {
                return browser
                    .verify(&round, &changes, &receipt)?
                    .ok_or(WorkflowError::BrowserPolicy);
            }
            policy
                .hidden
                .as_ref()
                .ok_or(WorkflowError::HiddenPolicy)?
                .verify(&round, revision, &receipt)
        });
        let record = result?;
        self.store.ensure_resources_released(self.run)?;
        Ok(record)
    }

    fn failure(&self, record: &GateRecord, dir: &Path, good: &Path) -> Result<Value> {
        let key = fingerprint(self.job, record);
        let seen = self.job.history().join(format!("failure-{key}"));
        let kind = if seen.try_exists()? { "known" } else { "new" };
        save(&seen, self.job.revision)?;
        let until = self
            .job
            .weekly
            .context("missing weekly job")?
            .deadline
            .min(Instant::now() + Duration::from_secs(300));
        let first_bad = match timed(until, |cancel| self.diagnose(record, dir, good, cancel)) {
            Ok(outcome) => outcome,
            Err(error)
                if error
                    .downcast_ref::<WorkflowError>()
                    .is_some_and(WorkflowError::unconfirmed_stop) =>
            {
                return Err(error);
            }
            Err(_) => "unknown".into(),
        };
        Ok(
            json!({"gate":record.name,"kind":kind,"fingerprint":key,"first_bad":first_bad,
            "receipt":dir.join("receipt.json"),"issue":"preview"}),
        )
    }

    fn diagnose(
        &self,
        record: &GateRecord,
        dir: &Path,
        good: &Path,
        cancel: &AtomicBool,
    ) -> Result<String> {
        let expected = fingerprint(self.job, record);
        for attempt in 1..=2 {
            let replay = self.check(
                &record.name,
                &record.revision,
                &dir.join(format!("repeat-{attempt}")),
                cancel,
            )?;
            if replay.outcome != GateOutcome::Failed || fingerprint(self.job, &replay) != expected {
                return Ok("unreliable".into());
            }
        }
        let saved: Value = serde_json::from_slice(&fs::read(good)?)?;
        ensure!(
            saved["policy"] == self.job.policy.digest && saved["name"] == record.name,
            "different policy"
        );
        let base = proof(&saved).context("missing passing receipt")?;
        // A merge's second parent is never a valid lower bound.
        let history = git::text(
            self.job.source,
            &[
                "rev-list",
                "--first-parent",
                "--max-count=4097",
                record.revision.as_str(),
            ],
        )?;
        let chain: Vec<_> = history.lines().collect();
        let mut passed = chain
            .iter()
            .position(|&id| id == base.as_str())
            .context("no first-parent bound")?;
        if passed == 0 {
            return Ok("unreliable".into());
        }
        let mut failed = 0;
        for step in 0..12 {
            if passed - failed <= 1 {
                break;
            }
            let mid = usize::midpoint(failed, passed);
            let revision = Revision::try_from(chain[mid].to_owned())?;
            let probe = self.check(
                &record.name,
                &revision,
                &dir.join(format!("bisect-{step}")),
                cancel,
            )?;
            match probe.outcome {
                GateOutcome::Passed => passed = mid,
                GateOutcome::Failed if fingerprint(self.job, &probe) == expected => failed = mid,
                _ => return Ok("unknown".into()),
            }
        }
        ensure!(failed + 1 == passed, "step limit");
        Ok(chain[failed].to_owned())
    }
}

fn fingerprint(job: &Full<'_>, record: &GateRecord) -> String {
    let names = crate::workflow::affected::failures(record);
    let log = if names.is_empty() {
        repair::normalize(record.redacted_log())
    } else {
        names.into_iter().collect::<Vec<_>>().join(" ")
    };
    let location = job.directory.to_string_lossy();
    let normalized = log
        .split_whitespace()
        .map(|word| {
            if word.contains(location.as_ref()) {
                "<checkout>"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    digest(
        format!(
            "{}\0{}\0{}\0{:?}\0{normalized}",
            job.weekly.map_or("integration", |batch| batch.name),
            job.source.display(),
            record.name,
            record.exit_code
        )
        .as_bytes(),
    )
}
