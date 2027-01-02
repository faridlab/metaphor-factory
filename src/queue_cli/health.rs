//! Re-evaluate limits before dispatch so a finished repair can release later work.

use anyhow::Result;
use metaphor_factory::{dit::Tracker, queue::QueueRequest, store::Store};
use serde_json::{Value, json};

use super::{Config, Request};

pub(super) fn choice(
    config: &Config,
    store: &Store,
    entry: &QueueRequest,
    dispatch: bool,
) -> Result<Option<Value>> {
    if entry.hotfix || entry.resume_publication || config.health_limits.is_empty() {
        return Ok(None);
    }
    let Ok(request) = serde_json::from_str::<Request>(&entry.request) else {
        return Ok(None);
    };
    let target = &request.spec.target;
    let Some(rule) = config.health_limit(&target.workspace, &target.project) else {
        return Ok(None);
    };
    let Some(mut report) = store.health_excess(&target.workspace, &target.project, &rule.limits)?
    else {
        return Ok(None);
    };
    let task = store.run(entry.run)?.task;
    let labelled = || -> Result<bool> {
        let shared = if dispatch {
            super::require_shared_config(config, &request)?;
            request
                .shared
                .as_ref()
                .map(|s| s.open(store, task.tracker(), entry.run))
                .transpose()?
        } else {
            None
        };
        let tracker = shared
            .as_ref()
            .map_or(Tracker::Checkout(&request.tracker_path), Tracker::Shared);
        Ok(tracker.has_repair_label(task.issue(), &entry.issue, &rule.repair_label)?)
    };
    let repair = labelled().ok();
    report["run_id"] = json!(entry.run);
    report["project"] = json!([target.workspace, target.project]);
    report["repair_label"] = json!(rule.repair_label);
    report["reason"] = json!(if repair == Some(true) {
        "health_repair"
    } else {
        "health_limit"
    });
    report["held"] = json!(repair != Some(true));
    if repair.is_none() {
        report["label_unavailable"] = json!(true);
    }
    Ok(Some(report))
}

pub(super) fn preview(config: &Config, store: &Store) -> Result<Vec<Value>> {
    if config.health_limits.is_empty() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for entry in store.queued_requests()? {
        if let Some(report) = choice(config, store, &entry, false)? {
            result.push(report);
        }
    }
    Ok(result)
}
