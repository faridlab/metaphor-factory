use crate::Config;
#[cfg(unix)]
use crate::read_input;
use metaphor_factory::{
    estimate::{Target, rest::Remaining},
    run::{Run, RunId},
    store::Store,
};
#[cfg(unix)]
use metaphor_factory::{queue::QueueItem, workflow::definition};
use serde_json::Value;
#[cfg(unix)]
use serde_json::json;

fn remaining(config: &Config, store: &Store, history: &Remaining, run: &Run) -> Value {
    history.for_run(run, || stored_target(config, store, run.id))
}

#[cfg(unix)]
pub(crate) fn list(
    config: &Config,
    store: &Store,
    items: &[QueueItem],
) -> serde_json::Result<Vec<Value>> {
    let history = Remaining::load(store);
    items
        .iter()
        .map(|item| {
            let mut value = serde_json::to_value(item)?;
            value["remaining"] = remaining(config, store, &history, &item.run);
            Ok(value)
        })
        .collect()
}

pub(crate) fn show(config: &Config, store: &Store, id: RunId) -> anyhow::Result<Value> {
    store.read_snapshot(|| {
        let audit = config.audit(store, id)?;
        let mut details = serde_json::to_value(&audit.run)?;
        details["remaining"] = remaining(config, store, &Remaining::load(store), &audit.run);
        #[cfg(unix)]
        {
            if store.baseline_open(&audit.run)? {
                details["step"] = json!("baseline");
            }
            if let Some(stop) = audit.stop {
                details["stop"] = serde_json::to_value(stop)?;
            }
            if let Some(view) = store.preview(id)? {
                details["preview"] = serde_json::to_value(view)?;
            }
        }
        Ok(details)
    })
}

#[cfg(not(unix))]
fn stored_target(_: &Config, _: &Store, _: RunId) -> Option<Target> {
    None
}

#[cfg(unix)]
fn stored_target(config: &Config, store: &Store, id: RunId) -> Option<Target> {
    let spec = if let Some(request) = store.queue_request(id).ok()? {
        serde_json::from_str::<crate::queue_cli::Request>(&request)
            .ok()?
            .spec
    } else {
        serde_json::from_str::<crate::ExecutionSpec>(&store.resume_request(id).ok()?).ok()?
    };
    let bytes = read_input(&spec.policy).ok()?;
    let selection = spec.target.resolve(config).ok()?;
    let worker = config
        .unattended_worker
        .as_ref()
        .map(metaphor_factory::isolation::WorkerConfig::limits);
    let rules = match store.checkpoint_rules(id).ok()? {
        metaphor_factory::workspace_rules::Checkpoint::Started(saved) => saved,
        metaphor_factory::workspace_rules::Checkpoint::New => store
            .project_rules(
                &selection.project_root,
                &config.workspace_rules,
                &config.source_path,
            )
            .ok()?,
    };
    definition::preview_with_rules(
        &bytes,
        None,
        &config.workflows,
        &config.providers,
        &config.agents,
        (worker, false),
        (&selection.project_root, &spec.base, rules),
    )
    .ok()?
    .1
}
