use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::Path;

use metaphor_factory::run::{RunId, TaskRef};
use metaphor_factory::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::execution::Prepared;
use crate::queue_cli::{Request, SharedRequest, identify_issue};
use crate::{Config, ExecutionSpec, read_input, write_json};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    entries: Vec<Entry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    tracker: String,
    issue: NonZeroU32,
    issue_id: String,
    policy_sha256: String,
    task_sha256: String,
    execution: ExecutionSpec,
}

#[derive(clap::Args)]
pub(crate) struct DraftArgs {
    #[arg(long)]
    tracker: String,
    #[arg(long)]
    issue: NonZeroU32,
    #[command(flatten)]
    execution: ExecutionSpec,
}

pub(crate) fn draft(args: DraftArgs, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    let task = TaskRef::new(args.tracker, args.issue)?;
    let (_, issue_id) = identify_issue(&task)?;
    write_draft(&task, issue_id, args.execution, config, read_input, stdout)
}

pub(crate) fn write_draft(
    task: &TaskRef,
    issue_id: String,
    mut execution: ExecutionSpec,
    config: &Config,
    read: impl Fn(&Path) -> anyhow::Result<Vec<u8>>,
    mut stdout: impl Write,
) -> anyhow::Result<()> {
    execution.policy = execution.policy.canonicalize()?;
    execution.task = execution.task.canonicalize()?;
    let prepared = Prepared::read_with(&execution, config, None, read)?;
    let (policy_sha256, task_sha256) = prepared.approved_checksums();
    let entry = Entry {
        tracker: task.tracker().to_owned(),
        issue: task.issue(),
        issue_id,
        policy_sha256,
        task_sha256,
        execution,
    };
    serde_json::to_writer_pretty(
        &mut stdout,
        &Catalog {
            version: 1,
            entries: vec![entry],
        },
    )?;
    writeln!(stdout)?;
    Ok(())
}

pub(crate) fn describe(bytes: &[u8], store: Option<&Store>) -> anyhow::Result<serde_json::Value> {
    let catalog: Catalog = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        catalog.version == 1 && catalog.entries.len() == 1,
        "invalid draft"
    );
    let entry = &catalog.entries[0];
    let task = TaskRef::new(entry.tracker.clone(), entry.issue)?;
    let run = store
        .map(|s| s.known_intake_run(&task, &entry.issue_id))
        .transpose()?
        .flatten();
    let target = &entry.execution.target;
    Ok(json!({"tracker":entry.tracker,"issue":entry.issue,
        "workspace":target.workspace,"project":target.project,
        "base":entry.execution.base,"has_run":run.is_some()}))
}

impl Entry {
    fn import(
        mut self,
        directory: &Path,
        config: &Config,
        store: &Store,
        warn: bool,
    ) -> anyhow::Result<(RunId, bool)> {
        let task = TaskRef::new(self.tracker, self.issue)?;
        if let Some(run) = store.known_intake_run(&task, &self.issue_id)? {
            return Ok((run, false));
        }
        let (tracker_path, issue) = identify_issue(&task)?;
        anyhow::ensure!(
            issue == self.issue_id,
            "the catalog names a different DIT issue identity"
        );
        self.execution.policy = directory.join(&self.execution.policy).canonicalize()?;
        self.execution.task = directory.join(&self.execution.task).canonicalize()?;
        let mut prepared = Prepared::read(&self.execution, config)?;
        prepared.bind_rules(store, None, false)?;
        prepared.guard(store, task.tracker())?;
        let (policy_sha256, task_sha256) = prepared.approved_checksums();
        anyhow::ensure!(
            policy_sha256 == self.policy_sha256 && task_sha256 == self.task_sha256,
            "task or policy bytes differ from the catalog checksums"
        );
        let fingerprint = prepared.fingerprint()?;
        let warning = prepared.review_access_warning().filter(|_| warn);
        let request = Request::new(
            self.execution,
            fingerprint,
            tracker_path,
            SharedRequest::create(config)?,
        );
        let (run, enqueued) = store.import_run(task, &issue, &serde_json::to_string(&request)?)?;
        if enqueued && let Some(warning) = warning {
            crate::workflow_cli::review_access_warning(&warning, Some(run));
        }
        Ok((run, enqueued))
    }
}

pub(crate) fn import(
    path: &Path,
    config: &Config,
    store: &Store,
    mut stdout: impl Write,
    show_existing: bool,
) -> anyhow::Result<usize> {
    let path = path.canonicalize()?;
    let directory = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("catalog path has no parent"))?;
    let catalog: Catalog = serde_json::from_slice(&read_input(&path)?)?;
    anyhow::ensure!(catalog.version == 1, "unsupported queue catalog version");
    let _intake = store.lock_intake()?;
    let mut failures = 0;
    for entry in catalog.entries {
        metaphor_factory::safety::check()?;
        let issue = entry.issue.get();
        match entry.import(directory, config, store, show_existing) {
            Ok((run, enqueued)) => {
                if enqueued || show_existing {
                    write_json(
                        &mut stdout,
                        &json!({ "source": "intake", "run_id": run, "issue": issue, "enqueued": enqueued }),
                    )?;
                }
            }
            Err(error) => {
                failures += 1;
                write_json(
                    io::stderr().lock(),
                    &json!({ "source": "intake", "issue": issue, "error": error.to_string() }),
                )?;
            }
        }
    }
    Ok(failures)
}
