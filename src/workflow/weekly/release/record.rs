use std::io::Write;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    Job, Refused, Settings, Store, checks, database, digest, extensions, fs, git, package, read,
    risks, save, timed,
};

fn validate(job: &Job<'_>, row: &mut Value) -> Result<()> {
    checks::verify_saved(row);
    let order = checks::order(&job.policy, &risks::Register::default());
    ensure!(
        row["status"] == "green"
            && row["revision"] == job.revision.as_str()
            && row["gates"]
                .as_array()
                .is_some_and(|items| items.len() == order.len()
                    && items
                        .iter()
                        .zip(order)
                        .all(|(gate, name)| gate["outcome"] == "passed"
                            && gate["name"] == name
                            && gate["policy"] == job.policy.digest)),
        Refused::Evidence("full check failed or receipt changed")
    );
    Ok(())
}

fn suite(job: &mut Job<'_>, store: &Store) -> Result<()> {
    let file = job.history.join("checks.json");
    if file.try_exists()? {
        return validate(job, &mut read(&file)?);
    }
    job.resume_release = true;
    job.directory = tempfile::Builder::new()
        .prefix("checks-")
        .tempdir_in(&job.history)?
        .keep();
    let order = checks::order(&job.policy, &risks::Register::default());
    let mut decisions = Vec::new();
    let mut row = timed(job.deadline, |cancel| {
        checks::run(job, store, &order, cancel, &mut decisions)
    })?;
    row["cleared"] = json!([]);
    validate(job, &mut row)?;
    save(&file, &row)
}

fn notes(plan: &Value) -> Result<&str> {
    plan["notes"].as_str().context("missing release notes")
}

fn identity(job: &Job<'_>, plan: &Value) -> Result<String> {
    Ok(format!(
        "{} {}",
        plan["version"].as_str().context("missing version")?,
        job.revision.as_str()
    ))
}

fn receipt(job: &Job<'_>, step: &str, build: &Value) -> Result<Value> {
    Ok(
        json!({"step":step,"commit":job.revision,"build":digest(&serde_json::to_vec(build)?),"outcome":"passed"}),
    )
}

impl Settings {
    pub(super) fn prepare(&self, job: &mut Job<'_>, store: &Store, plan: &Value) -> Result<()> {
        let root = job.history.clone();
        let record = root.join("record.json");
        if record.try_exists()? {
            return Ok(());
        }
        store.check_schedule()?;
        ensure!(!store.queue_stopped()?, "queue stopped");
        let _queue = store.lock_queue().context("busy Factory queue")?;
        job.available()?;
        job.policy.resource_limits.check_disk(&root)?;
        git::check_lfs(&job.source, job.revision.as_str())?;
        save(
            &root.join("database.json"),
            &self.database_comparison(job, plan)?,
        )?;
        let mut file = tempfile::NamedTempFile::new_in(&root)?;
        file.write_all(notes(plan)?.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(root.join("notes.md"))?;
        suite(job, store)?;
        timed(job.deadline, |cancel| -> Result<()> {
            let runner = package::Runner {
                job,
                settings: self,
                programs: &plan["inputs"]["programs"],
                cancel,
            };
            let path = root.join("build.json");
            if !path.try_exists()? {
                let build = runner.build(plan["version"].as_str().context("missing version")?)?;
                save(&path, &build)?;
            }
            let build = read(&path)?;
            ensure!(
                build["identity"] == identity(job, plan)?,
                "changed package identity"
            );
            for (step, upgrade) in [("install", false), ("upgrade", true)] {
                ensure!(
                    self.files(&root.join("files"))? == build["files"],
                    "changed release files"
                );
                let proof = receipt(job, step, &build)?;
                let file = root.join(format!("{step}.json"));
                if file.try_exists()? {
                    ensure!(read(&file)? == proof, "changed {step} receipt");
                } else {
                    runner
                        .test(upgrade)
                        .with_context(|| format!("release {step} test failed"))?;
                    save(&file, &proof)?;
                }
            }
            Ok(())
        })?;
        ensure!(
            self.binding(job)? == plan["inputs"],
            "release inputs changed while preparing"
        );
        let prepared = self.record(job, plan)?;
        ensure!(
            prepared.get("database").is_some(),
            Refused::Evidence("missing migration comparison, prepare the release again")
        );
        save(&record, &prepared)
    }

    fn record(&self, job: &Job<'_>, plan: &Value) -> Result<Value> {
        let root = &job.history;
        let mut record = plan.clone();
        record["state"] = json!("prepared");
        record["directory"] = json!(root);
        let file = root.join("notes.md");
        ensure!(
            extensions::operator_file(&file) && fs::read_to_string(file)? == notes(plan)?,
            Refused::Evidence("changed release notes")
        );
        record["notes_sha256"] = json!(digest(notes(plan)?.as_bytes()));
        for step in ["checks", "build", "install", "upgrade"] {
            let file = root.join(format!("{step}.json"));
            record[step] = read(&file)?;
            record["receipts"][step] = json!(digest(&fs::read(file)?));
        }
        if let Some((saved, hash)) = database::receipt(root)? {
            ensure!(
                saved == self.database_comparison(job, plan)?,
                Refused::Evidence(
                    "The migration comparison differs from the saved result. Restore the previous release tag to its original state or prepare a new record with --version set to the committed version and --reason set to a new reason."
                )
            );
            record["database"] = saved;
            record["receipts"]["database"] = json!(hash);
        }
        validate(job, &mut record["checks"])?;
        let build = &record["build"];
        ensure!(
            self.files(&root.join("files"))? == build["files"]
                && build["identity"] == identity(job, plan)?,
            Refused::Evidence("package identity or digest changed")
        );
        for step in ["install", "upgrade"] {
            ensure!(
                record[step] == receipt(job, step, build)?,
                "invalid {step} receipt"
            );
        }
        Ok(record)
    }

    pub(super) fn review(&self, job: &Job<'_>, plan: &Value) -> Result<Value> {
        ensure!(
            job.history.symlink_metadata()?.is_dir(),
            "unsafe release state"
        );
        let record = self.record(job, plan)?;
        let path = job.history.join("record.json");
        let bytes = serde_json::to_vec_pretty(&record)?;
        ensure!(
            extensions::operator_file(&path) && fs::read(path)? == bytes,
            Refused::Evidence("release record changed")
        );
        Ok(json!({"record":record,"digest":digest(&bytes),"database":database::words(&record)}))
    }
}
