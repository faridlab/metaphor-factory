use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use metaphor_factory::{
    claude::Claude,
    codex::Codex,
    context,
    dit::Tracker,
    handoff::Revision,
    run::RunId,
    store::Store,
    workflow::{self, Inputs, Policy, ReviewReady},
};
use sha2::{Digest, Sha256};

use crate::{Config, ExecutionSpec, read_input, workspace::Selection};

pub(crate) struct Prepared<'a> {
    config: &'a Config,
    spec: &'a ExecutionSpec,
    selected: Selection<'a>,
    policy: Policy,
    policy_digest: [u8; 32],
    task: String,
    base: Revision,
}

impl<'a> Prepared<'a> {
    pub(crate) fn read(spec: &'a ExecutionSpec, config: &'a Config) -> anyhow::Result<Self> {
        let selected = spec.target.resolve(config)?;
        let policy = read_input(&spec.policy)?;
        Ok(Self {
            config,
            spec,
            selected,
            policy: Policy::decode(&policy)?,
            policy_digest: Sha256::digest(&policy).into(),
            task: String::from_utf8(read_input(&spec.task)?)?,
            base: spec.base.clone().try_into()?,
        })
    }

    pub(crate) fn fingerprint(&self) -> anyhow::Result<[u8; 32]> {
        let orcargo = self
            .selected
            .orcargo_target()
            .map(|(path, _)| read_input(path))
            .transpose()?;
        let target = serde_json::to_vec(&self.selected)?;
        let mut digest = Sha256::new();
        digest.update(self.policy_digest);
        digest.update(Sha256::digest(&self.task));
        digest.update(Sha256::digest(target));
        digest.update(Sha256::digest(orcargo.as_deref().unwrap_or_default()));
        Ok(digest.finalize().into())
    }

    pub(crate) fn execute(
        &self,
        store: &Store,
        id: RunId,
        cancel: &AtomicBool,
        queued_checkout: Option<&Path>,
    ) -> anyhow::Result<ReviewReady> {
        let record = store.run(id)?;
        let tracker = match queued_checkout {
            Some(path) => Tracker::Checkout(path),
            None => Tracker::Registered(record.task.tracker()),
        };
        let brief = if self.spec.with_metaphor_brief {
            Some(context::metaphor_brief(
                &self.selected.workspace_root,
                &self.spec.target.project,
                record.task.tracker(),
                record.task.issue(),
            )?)
        } else {
            None
        };
        let inputs = Inputs {
            run: id,
            source: &self.selected.project_root,
            workspace_root: &self.selected.workspace_root,
            expected_base: &self.base,
            scope: &self.spec.scope,
            state_dir: self.config.state_dir(),
            environment: &self.spec.target.environment,
            task: &self.task,
            brief: brief.as_deref(),
            policy: &self.policy,
            orcargo: self.selected.orcargo_target(),
        };
        let execute = if queued_checkout.is_some() {
            workflow::execute_queued
        } else {
            workflow::execute
        };
        Ok(execute(
            store,
            &tracker,
            &inputs,
            &mut Codex::default(),
            &mut Claude,
            cancel,
        )?)
    }
}

pub(crate) fn cancellation(terminal: bool) -> anyhow::Result<Arc<AtomicBool>> {
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&cancel);
    ctrlc::set_handler(move || {
        if !signal.swap(true, Ordering::Relaxed) && terminal {
            eprintln!("Cancellation requested. Waiting for the runner to stop.");
        }
    })?;
    Ok(cancel)
}
