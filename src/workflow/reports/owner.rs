use super::{
    DitError, InvalidReport, RunId, RunStatus, Scanner, Store, Tracker, Value, check_strings,
    digest, json, params,
};
use anyhow::{Result, ensure};
use rusqlite::OptionalExtension;

fn architecture_options(report: &Value) -> Result<&[Value]> {
    Ok(report["options"]
        .as_array()
        .ok_or(InvalidReport)?
        .as_slice())
}

impl Store {
    /// Read the full private report including owner actions and re-checks.
    ///
    /// # Errors
    /// The run must have a completed local report.
    pub fn local_report(&self, run: RunId) -> Result<Value> {
        ensure!(
            self.run(run)?.status == RunStatus::ReportReady,
            "no completed report"
        );
        let text: String = self.connection.query_row(
            "SELECT document FROM local_reports WHERE run_id=?1",
            [run.get()],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&text)?)
    }

    // Writers hold the workflow lease across the read and all side effects.
    pub(super) fn update_report(&self, run: RunId, report: &Value) -> Result<()> {
        let tx = crate::history::immediate(&self.connection)?;
        crate::history::report(&tx, run, report)?;
        ensure!(
            self.connection.execute(
                "UPDATE local_reports SET document=?2 WHERE run_id=?1",
                params![run.get(), report.to_string()]
            )? == 1,
            "missing local report"
        );
        tx.commit()?;
        Ok(())
    }

    fn architecture_decision(&self, run: RunId) -> Result<Value> {
        self.ensure_current(run)?;
        let report = self.local_report(run)?;
        ensure!(
            report["kind"] == "architecture" && report["decision"].is_null(),
            "expected an undecided architecture report"
        );
        Ok(report)
    }

    /// Read the IDs and descriptions that can still be accepted.
    ///
    /// # Errors
    /// Refuses stale, decided or non-architecture reports.
    pub fn architecture_choices(&self, run: RunId) -> Result<Vec<(String, String)>> {
        let report = self.architecture_decision(run)?;
        let scanner = Scanner::new(self.state_dir()?, &[]);
        // Rejecting a report needs no option, even for a legacy report without an array.
        Ok(architecture_options(&report)
            .unwrap_or_default()
            .iter()
            .filter_map(|option| {
                let id = option["id"].as_str()?;
                check_strings(&option["id"], scanner).ok()?;
                let label = option["title"]
                    .as_str()
                    .or_else(|| option["description"].as_str())
                    .unwrap_or(id);
                Some((id.to_owned(), label.to_owned()))
            })
            .collect())
    }

    /// Bind an owner decision to a single architecture report.
    ///
    /// # Errors
    /// Rejects unknown options, missing attribution or an existing decision.
    pub fn decide_report(
        &self,
        run: RunId,
        choice: Option<&str>,
        operator: &str,
        reason: &str,
    ) -> Result<()> {
        let _lease = self.lock_workflow(run)?;
        let mut report = self.architecture_decision(run)?;
        if let Some(id) = choice {
            ensure!(
                architecture_options(&report)?.iter().any(|o| o["id"] == id),
                "unknown option"
            );
        }
        let now: String = self
            .connection
            .query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0))?;
        let decision = json!({"status":if choice.is_some(){"accepted"}else{"rejected"},
            "option":choice,"operator":operator,"reason":reason,"at":now});
        check_strings(&decision, Scanner::new(self.state_dir()?, &[]))?;
        report["decision"] = decision;
        self.update_report(run, &report)
    }

    /// Explicitly create backlog tasks in the run's registered tracker.
    ///
    /// # Errors
    /// Refuses undecided or rejected options and propagates tracker errors.
    pub fn create_report_issues(&self, run: RunId, tracker: &Tracker<'_>) -> Result<Value> {
        let _scope = crate::safety::for_store(self)?;
        let task = self.run(run)?.task;
        let identity = self.issue_binding(run)?.ok_or(DitError::IssueIdentity)?;
        let report = self.local_report(run)?;
        follow(self, run, |marker, title, body, blocked_by| {
            self.check_schedule()?;
            let create = |snapshot: &Tracker<'_>| {
                if snapshot.issue_id(task.issue())? != identity {
                    return Err(DitError::IssueIdentity);
                }
                super::product::verify_links(&report, snapshot)?;
                snapshot.propose_task(self, marker, title, body, blocked_by)
            };
            Ok(match tracker {
                Tracker::Shared(shared) => shared.update(create)?,
                _ => create(tracker)?,
            })
        })
    }

    pub(crate) fn report_summary(&self, run: RunId) -> rusqlite::Result<Option<Value>> {
        self.connection.query_row(
            "SELECT json_extract(document,'$.kind'),json_extract(document,'$.decision.status'),
               (SELECT count(*) FROM json_each(document,'$.findings')
                  WHERE json_extract(value,'$.status')='open' AND json_extract(value,'$.severity')='high'),
               coalesce(json_array_length(document,'$.refused'),0)
             FROM local_reports WHERE run_id=?1",[run.get()],|row|{
            Ok(json!({"kind":row.get::<_,String>(0)?,"decision":row.get::<_,Option<String>>(1)?,
                "open_high":row.get::<_,u32>(2)?, "refused":row.get::<_,u32>(3)?}))
        }).optional()
    }
}

fn tasks(report: &Value) -> Result<Vec<(String, String)>> {
    if report["kind"] == "security" {
        return report["findings"]
            .as_array()
            .ok_or(InvalidReport)?
            .iter()
            .filter(|row| row["status"] == "open")
            .map(|row| {
                Ok((
                    row["id"].as_u64().ok_or(InvalidReport)?.to_string(),
                    "Follow up on a private review".to_owned(),
                ))
            })
            .collect();
    }
    let decision = &report["decision"];
    ensure!(decision["status"] == "accepted", "accept an option first");
    let choice = report["options"]
        .as_array()
        .ok_or(InvalidReport)?
        .iter()
        .find(|o| o["id"] == decision["option"])
        .ok_or(InvalidReport)?;
    choice["tasks"]
        .as_array()
        .ok_or(InvalidReport)?
        .iter()
        .enumerate()
        .map(|(i, task)| {
            Ok((
                (i + 1).to_string(),
                format!("Implement {}", task.as_str().ok_or(InvalidReport)?),
            ))
        })
        .collect()
}

pub(super) struct Issue {
    pub key: String,
    pub title: String,
    pub reference: String,
    pub dependencies: Vec<String>,
    pub link: Option<String>,
}

fn proposals(report: &Value, number: i64) -> Result<Vec<Issue>> {
    if report["kind"] == "product" {
        return super::product::tasks(report, number);
    }
    tasks(report)?
        .into_iter()
        .map(|(key, title)| {
            let reference = if report["kind"] == "security" {
                format!("Local finding {key}")
            } else {
                format!(
                    "Accepted decision {}",
                    report["decision"]["option"].as_str().ok_or(InvalidReport)?
                )
            };
            Ok(Issue {
                key,
                title,
                reference: format!("{reference} · metaphor-factory run report show {number}"),
                dependencies: Vec::new(),
                link: None,
            })
        })
        .collect()
}

pub(super) fn follow(
    store: &Store,
    run: RunId,
    mut create: impl FnMut(&str, &str, &str, &[String]) -> Result<String>,
) -> Result<Value> {
    let _lease = store.lock_workflow(run)?;
    store.ensure_current(run)?;
    let mut report = store.local_report(run)?;
    let number = run.get();
    for issue in proposals(&report, number)? {
        let key = issue.key;
        if report["issues"].get(&key).is_some() {
            continue;
        }
        let handle = if let Some(handle) = issue.link {
            handle
        } else {
            let binding = report.get("hash").unwrap_or(&report["policy"]);
            let marker = format!(
                "factoryreport{}",
                digest(format!("{number}:{binding}:{key}").as_bytes())
            );
            let body = format!("{marker}\n\n{}", issue.reference);
            let blocked_by = issue
                .dependencies
                .iter()
                .map(|id| {
                    report["issues"][id]
                        .as_str()
                        .map(str::to_owned)
                        .ok_or(InvalidReport)
                })
                .collect::<Result<Vec<_>, _>>()?;
            create(&marker, &issue.title, &body, &blocked_by)?
        };
        report["issues"][key] = json!(handle);
        store.update_report(run, &report)?;
    }
    Ok(report["issues"].take())
}
