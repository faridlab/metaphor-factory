use std::{fmt::Write as _, path::Path};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Result, params};
use serde_json::{Value, json};

use super::{
    Entry, append, begin, digest, effect, finish, identifier, immediate, latest, refusal,
    refusals::classify,
};
use crate::{
    approval::Approval,
    run::RunId,
    store::{Store, StoreError},
};

/// Best-effort logging after the failed command has released all its locks.
pub fn failed_command(
    path: &Path,
    action: &'static str,
    run: Option<RunId>,
    error: &anyhow::Error,
) {
    let record = || -> Result<()> {
        if !path.exists() {
            return Ok(());
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        if action == "stop-all" {
            db.busy_timeout(std::time::Duration::from_secs(1))?;
        }
        if crate::store::schema_version(&db)? != crate::store::SCHEMA_VERSION {
            return Ok(());
        }
        let mut entry = run.map_or_else(
            || Entry::factory(action, "factory"),
            |id| Entry::run(action, id),
        );
        entry.actor = "operator";
        refusal(&db, &entry, classify(error))
    };
    if let Err(problem) = record() {
        crate::commands::diagnostic(format!(
            "warning: could not record command failure: {problem}"
        ));
    }
}

pub(crate) fn comment(store: &Store, text: &mut String) -> Result<()> {
    let tip = latest(&store.connection)?;
    let _ = write!(text, " History {}:{}.", tip.seq, tip.hash);
    Ok(())
}

pub(crate) fn approval(db: &Connection, approval: &Approval, changed: usize) -> Result<()> {
    if changed == 0 {
        return Ok(());
    }
    let statement = db
        .query_row(
            "SELECT statement FROM approval_proofs WHERE run_id=? AND attempt_id=?",
            (approval.run.get(), approval.attempt),
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let mut data = json!({"operator":approval.operator,"reason":approval.reason,
        "method":"operator","statement":statement.as_deref().map(digest)});
    if let Some(proof) = &approval.proof {
        let proof = json!(proof);
        data["method"] = proof["method"].clone();
        data["key"] = proof["key"].clone();
    }
    append(
        db,
        &Entry::run("run-approval", approval.run)
            .revision(approval.tested.as_str())
            .policy(&approval.policy)
            .decision("approved")
            .details(data),
    )
}

pub(crate) fn dismissed(
    db: &Connection,
    run: RunId,
    policy: &str,
    item: &crate::review::Dismissal,
) -> Result<()> {
    let mut event = Entry::run("finding-dismissed", run)
        .revision(&item.revision)
        .policy(policy)
        .details(json!(item));
    event.actor = "factory";
    event.reason = "verified-citations";
    append(db, &event)
}

pub(crate) fn finding(
    db: &Connection,
    run: RunId,
    input: &crate::finding_decisions::DecisionInput<'_>,
    policy: &str,
    attempt: i64,
    summary: &str,
) -> Result<()> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM finding_decisions WHERE attempt_id=? AND finding_id=?)",
        (attempt, input.finding),
        |r| r.get(0),
    )?;
    if !exists {
        append(
            db,
            &Entry::run("finding", run)
                .revision(input.revision.as_str())
                .policy(policy)
                .decision(input.disposition.label())
                .details(json!({
                    "operator":input.operator,"reason":input.reason,
                    "finding":input.finding,"summary":summary
                })),
        )?;
    }
    Ok(())
}

pub(crate) fn report(db: &Connection, id: RunId, document: &Value) -> Result<()> {
    let previous: String = db.query_row(
        "SELECT document FROM local_reports WHERE run_id=?",
        [id.get()],
        |r| r.get(0),
    )?;
    let old: Value = serde_json::from_str(&previous).unwrap_or_default();
    let choice = &document["decision"];
    if !choice.is_null() && old["decision"] != *choice {
        let decision = match choice["status"].as_str() {
            Some("accepted") => "accepted",
            Some("rejected") => "rejected",
            _ => "approved",
        };
        append(
            db,
            &Entry::run("report-decision", id)
                .decision(decision)
                .details(choice.clone()),
        )?;
    }
    if let Some(answers) = document["owner_decisions"].as_array()
        && answers.len() > old["owner_decisions"].as_array().map_or(0, Vec::len)
        && let Some(answer) = answers.last()
    {
        append(db, &Entry::run("report-answer", id).details(answer.clone()))?;
    }
    Ok(())
}

pub(crate) fn solution(db: &Connection, id: i64, action: &'static str, data: Value) -> Result<()> {
    let mut event = Entry::factory(action, "factory").details(data);
    event.target = format!("solution:{id}");
    event.actor = "operator";
    append(db, &event)
}

pub(crate) fn control(db: &Connection, action: &'static str, data: Value) -> Result<()> {
    let mut event = Entry::factory(action, "queue");
    event.actor = "operator";
    if !data.is_null() {
        event.data = Some(data);
    }
    append(db, &event)
}

/// Silences the alarm of a stopped watcher, so an operator must own it.
pub(crate) fn watch_off(db: &Connection, reason: &str) -> Result<()> {
    let mut event = Entry::factory("watch-off", "watch").details(json!({"reason":reason}));
    event.actor = "operator";
    append(db, &event)
}

/// A substitute changes who does the work, so it belongs to the chain
/// although Factory chooses it from the approved list.
pub(crate) fn switch(
    db: &Connection,
    id: RunId,
    revision: &str,
    policy: &str,
    change: [&str; 4],
) -> Result<()> {
    let [role, from, to, reason] = change;
    let mut event = Entry::run("provider-switch", id)
        .revision(revision)
        .policy(policy)
        .details(json!({"role":role,"from":from,"to":to}));
    event.actor = "factory";
    event.reason = match reason {
        "not_installed" => "not-installed",
        "signed_out" => "signed-out",
        "rate_limited" => "rate-limited",
        "review_independence" => "review-independence",
        _ => "unavailable",
    };
    append(db, &event)
}

pub(crate) fn delivery<T, E: From<rusqlite::Error>>(
    store: &Store,
    id: RunId,
    revision: &str,
    action: &'static str,
    work: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let mut event = Entry::run(action, id).revision(revision);
    event.actor = "factory";
    effect(&store.connection, &event, work)
}

pub(crate) fn tracker<T>(
    store: &Store,
    id: RunId,
    action: &'static str,
    work: impl FnOnce() -> Result<T, crate::dit::DitError>,
) -> Result<T, crate::dit::DitError> {
    let mut entry = Entry::run(action, id);
    entry.actor = "factory";
    effect(&store.connection, &entry, work)
}

fn stop(db: &Connection, state: &Path, manual: bool) -> Result<()> {
    let Some(reason) = crate::safety::reason(state) else {
        return Ok(());
    };
    let last = db
        .query_row(
            "SELECT action FROM history_entries WHERE action IN ('stop-all','start-all')
         AND decision='recorded' AND reason!='limit-reached' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if last.as_deref() != Some("stop-all") {
        let mut event = Entry::factory("stop-all", "factory").details(json!({"reason":reason}));
        if manual {
            event.actor = "operator";
        } else {
            event.reason = "stop-found";
        }
        append(db, &event)?;
    }
    Ok(())
}

/// Called only after the emergency flag is durable.
pub fn stopped(state: &Path, manual: bool) {
    let record = || -> anyhow::Result<()> {
        let path = state.join("factory.sqlite3");
        if !path.try_exists()? {
            anyhow::bail!("no run database yet, the stop flag remains active");
        }
        let db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(std::time::Duration::from_secs(1))?;
        let tx = immediate(&db)?;
        anyhow::ensure!(
            crate::store::schema_version(&tx)? == crate::store::SCHEMA_VERSION,
            "protected history unavailable, the stop flag remains active"
        );
        stop(&tx, state, manual)?;
        tx.commit()?;
        Ok(())
    };
    if let Err(error) = record() {
        crate::commands::diagnostic(format!("warning: could not record emergency stop: {error}"));
    }
}

pub(crate) fn restart(state: &Path, operator: &str) -> anyhow::Result<()> {
    let store = Store::open_for_write(&state.join("factory.sqlite3"))?;
    let tx = immediate(&store.connection)?;
    stop(&tx, state, false)?;
    let mut event = Entry::factory("start-all", "factory").details(json!({"operator":operator}));
    event.actor = "operator";
    append(&tx, &event)?;
    tx.commit()?;
    Ok(())
}

fn changed(db: &Connection, event: &Entry) -> Result<()> {
    let previous: Option<String> = db
        .query_row(
            "SELECT policy FROM history_entries WHERE action=? AND target=?
         AND policy IS NOT NULL ORDER BY seq DESC LIMIT 1",
            params![event.action, event.target],
            |r| r.get(0),
        )
        .optional()?;
    if previous != event.policy {
        append(db, event)?;
    }
    Ok(())
}

pub(super) fn observe(
    db: &Connection,
    project: &str,
    policy: &str,
    config: &Configuration,
    enrolment: Option<&Configuration>,
) -> Result<()> {
    let tx = immediate(db)?;
    let mut event = Entry::factory("policy-change", "factory").policy(policy);
    event.target = format!("policy:{}", identifier(project));
    changed(&tx, &event)?;
    config.record(&tx, "configuration-change")?;
    if let Some(file) = enrolment {
        file.record(&tx, "enrolment-change")?;
    }
    tx.commit()
}

/// Compare the inputs actually loaded by a direct, queued or resumed execution.
///
/// # Errors
/// Returns an error if the chain cannot be updated.
pub fn run_start(
    store: &Store,
    project: &str,
    policy: &str,
    config: &Configuration,
    settings: Option<&crate::presence::Settings>,
) -> anyhow::Result<()> {
    let state = store.state_dir()?;
    if crate::safety::reason(state).is_some() {
        let tx = immediate(&store.connection)?;
        stop(&tx, state, false)?;
        tx.commit()?;
    }
    let enrolment = settings.and_then(|s| {
        let path = s.enrolment_path()?;
        let bytes = s.enrolment_bytes();
        Some(Configuration::new(
            path,
            bytes.as_deref().unwrap_or(b"enrolment unavailable"),
        ))
    });
    observe(
        &store.connection,
        project,
        policy,
        config,
        enrolment.as_ref(),
    )?;
    Ok(())
}

fn receipt(
    store: &Store,
    action: &'static str,
    target: Option<&str>,
    revision: Option<&str>,
    private: Value,
    work: impl FnOnce(&mut dyn FnMut() -> anyhow::Result<()>) -> anyhow::Result<Value>,
) -> anyhow::Result<Value> {
    let db = &store.connection;
    let mut event = Entry::factory(action, "factory");
    event.actor = "operator";
    if let Some(name) = target {
        event.target = format!("deployment:{}", identifier(name));
    }
    if let Some(value) = revision {
        let hash = if super::is_hash(value) {
            value.to_owned()
        } else {
            digest(value)
        };
        if target.is_some() {
            event = event.revision(&hash);
        } else {
            event.target = format!("release:{hash}");
        }
    }
    if !private.is_null() {
        event.data = Some(private);
    }
    // Deployment approvals and recovery may still refuse a digest or confirmation.
    // Only pair an outcome with a start that was actually committed.
    let mut started = false;
    let result = work(&mut || {
        begin(db, &event)?;
        started = true;
        Ok(())
    });
    if !started {
        return result;
    }
    let data = result.as_ref().ok();
    let state = data.and_then(|v| v["state"].as_str());
    let success = match state {
        Some("restored") => !matches!(action, "deployment-start" | "deployment-widen"),
        Some("staged") => matches!(action, "deployment-start" | "deployment-widen"),
        Some("practice failed" | "needs a decision" | "no deployment") => false,
        Some("approved" | "verified" | "settled" | "practised") => true,
        _ => result.is_ok() && target.is_none(),
    };
    let details = data.map(|v| {
        let mut fields = json!({"receipt":v["digest"],"state":state,"key":v["key"]});
        let confirmation = match action {
            "release-approval" | "deployment-approval" => Some(&v["confirmation"]),
            "deployment-widen" | "deployment-back" | "deployment-settle" | "deployment-start" => v
                ["record"]["confirmations"]
                .as_array()
                .and_then(|items| items.last())
                .filter(|item| {
                    matches!(
                        (action, item["operation"].as_str()),
                        ("deployment-back", Some("approve-way-back"))
                            | ("deployment-widen", Some("widen-deployment"))
                            | ("deployment-settle", Some("settle-deployment"))
                            | ("deployment-start", Some("approve-deployment"))
                    )
                }),
            _ => None,
        };
        if let Some(item) = confirmation
            && item["method"].is_string()
        {
            fields["method"] = item["method"].clone();
            fields["key"] = item["key"].clone();
        }
        fields
    });
    super::preserve(result, finish(db, &event, success, details))
}

/// Distinguish files sharing a run database without recording their paths.
#[derive(Default)]
pub struct Configuration {
    target: String,
    digest: String,
}

impl Configuration {
    #[must_use]
    pub fn new(path: &Path, bytes: &[u8]) -> Self {
        let key = crate::prompts::digest(path.as_os_str().as_encoded_bytes());
        Self {
            target: format!("configuration:sha256-{}", &key[..12]),
            digest: crate::prompts::digest(bytes),
        }
    }

    fn record(&self, db: &Connection, action: &'static str) -> Result<()> {
        let mut event = Entry::factory(action, "configuration").policy(&self.digest);
        event.target.clone_from(&self.target);
        changed(db, &event)
    }
}

pub(crate) fn pause(db: &Connection, id: RunId, reason: Option<&str>) -> Result<()> {
    let previous: Option<String> = db
        .query_row(
            "SELECT hold_reason FROM queue_entries WHERE run_id=?",
            [id.get()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if previous.as_deref() == reason
        || (reason.is_none()
            && !matches!(
                previous.as_deref(),
                Some("operator_paused" | "question" | "exception")
            ))
    {
        return Ok(());
    }
    let action = match reason {
        None => "queue-resume",
        Some("operator_paused") => "queue-pause",
        Some(_) => "queue-wait",
    };
    append(
        db,
        &Entry::run(action, id).details(json!({"reason":reason})),
    )
}

pub(crate) fn recovery<T, E: From<crate::store::StoreError>>(
    store: &Store,
    id: RunId,
    action: &'static str,
    work: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let entry = Entry::run(action, id);
    begin(&store.connection, &entry).map_err(crate::store::StoreError::from)?;
    let result = work();
    let recorded =
        finish(&store.connection, &entry, result.is_ok(), None).map_err(StoreError::from);
    super::preserve(result, recorded)
}

pub(crate) fn return_issue(
    store: &Store,
    id: RunId,
    returning: bool,
    work: impl FnOnce() -> Result<(), crate::dit::DitError>,
) -> Result<(), crate::dit::DitError> {
    if returning {
        tracker(store, id, "tracker-return", work)
    } else {
        work()
    }
}

/// Cover publication to both a local checkout and the shared tracker's remote.
///
/// # Errors
/// Propagates history and publication failures.
pub(crate) fn publish(
    store: &Store,
    id: RunId,
    complete: bool,
    work: impl FnOnce() -> Result<(), crate::dit::DitError>,
) -> Result<(), crate::dit::DitError> {
    tracker(
        store,
        id,
        if complete {
            "tracker-complete"
        } else {
            "tracker-comment"
        },
        work,
    )
}

pub(crate) fn resume<T, E: From<crate::store::StoreError>>(
    store: &Store,
    id: RunId,
    confirmed: bool,
    work: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    if confirmed {
        recovery(store, id, "resume-confirmed", work)
    } else {
        work()
    }
}

/// Record key creation after checking for an interactive operator.
///
/// # Errors
/// Propagates a failed enrolment or history write.
pub fn enrol(path: &Path, settings: &crate::presence::Settings) -> anyhow::Result<Value> {
    settings.require_operator()?;
    let store = Store::open_for_write(path)?;
    receipt(&store, "approval-key", None, None, Value::Null, |start| {
        start()?;
        settings.enrol()
    })
}

pub(crate) fn release(
    store: &Store,
    action: &crate::workflow::weekly::release::Action,
    work: impl FnOnce() -> anyhow::Result<Value>,
) -> anyhow::Result<Value> {
    if let crate::workflow::weekly::release::Action::Approve {
        digest, operator, ..
    } = action
    {
        receipt(
            store,
            "release-approval",
            None,
            Some(digest),
            json!({"operator":operator}),
            |start| {
                start()?;
                work()
            },
        )
    } else {
        work()
    }
}

use crate::workflow::weekly::deploy::Action as Deployment;

#[must_use]
pub fn deployment_name(action: &Deployment) -> Option<&'static str> {
    Some(match action {
        Deployment::Due | Deployment::Show { .. } => return None,
        Deployment::Approve { .. } => "deployment-approval",
        Deployment::Start { .. } => "deployment-start",
        Deployment::Widen { .. } => "deployment-widen",
        Deployment::Back { .. } => "deployment-back",
        Deployment::Settle { .. } => "deployment-settle",
        Deployment::Practise { .. } => "deployment-practise",
    })
}

pub(crate) fn reconcile(store: &Store, target: &str, before: &Value, after: &Value) -> Result<()> {
    if before["digest"] != after["digest"] {
        let mut event = Entry::factory("deployment-reconcile", "factory").details(
            json!({"previous":before["digest"], "receipt":after["digest"],"state":after["state"]}),
        );
        event.target = format!("deployment:{}", identifier(target));
        append(&store.connection, &event)?;
    }
    Ok(())
}

pub(crate) fn deploy(
    store: &Store,
    action: &Deployment,
    target: &str,
    work: impl FnOnce(&mut dyn FnMut() -> anyhow::Result<()>) -> anyhow::Result<Value>,
) -> anyhow::Result<Value> {
    let name =
        deployment_name(action).ok_or_else(|| anyhow::anyhow!("missing deployment action"))?;
    let (revision, mut private) = match action {
        Deployment::Approve {
            operator, release, ..
        } => (Some(release), json!({"operator":operator})),
        Deployment::Settle { reason, digest, .. } => (Some(digest), json!({"reason":reason})),
        Deployment::Start { release, .. } => (Some(release), Value::Null),
        Deployment::Widen { digest, .. } | Deployment::Back { digest, .. } => {
            (Some(digest), Value::Null)
        }
        _ => (None, Value::Null),
    };
    if let Some(owner) = action.recovery_operator() {
        private["operator"] = json!(owner.trim());
    }
    receipt(
        store,
        name,
        Some(target),
        revision.map(String::as_str),
        private,
        work,
    )
}

pub(crate) struct Delivery<'a> {
    store: &'a Store,
    run: RunId,
    revision: &'a str,
}
impl<'a> Delivery<'a> {
    pub(crate) fn new(store: &'a Store, run: RunId, revision: &'a str) -> Self {
        Self {
            store,
            run,
            revision,
        }
    }
    pub(crate) fn record<T, E: From<rusqlite::Error>>(
        &self,
        action: &'static str,
        work: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        delivery(self.store, self.run, self.revision, action, work)
    }
}
