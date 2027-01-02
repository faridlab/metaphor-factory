use anyhow::{Result, ensure};
use std::sync::atomic::{AtomicBool, Ordering};

use super::super::{RunId, Store, Tracker, fs, owner::Issue, safety, unchanged, write_private};
use super::{
    Adapter, DitError, InvalidReport, Path, PathBuf, Plan, Policy, Scanner, Search, Session, Value,
    check_strings, hash, json, round, seal,
};

impl Store {
    pub(in crate::workflow::reports) fn report_source(&self, run: RunId) -> Result<PathBuf> {
        let path: String = self.connection.query_row(
            "SELECT source FROM local_reports WHERE run_id=?1",
            [run.get()],
            |row| row.get(0),
        )?;
        Ok(path.into())
    }

    fn pending_product(&self, run: RunId) -> Result<Value> {
        self.ensure_current(run)?;
        let report = self.local_report(run)?;
        ensure!(
            report["kind"] == "product"
                && report["run"] == run.get()
                && report["decision"].is_null()
                && report["hash"] == hash(&report)?,
            "expected a current undecided product report"
        );
        Ok(report)
    }

    pub(in crate::workflow::reports) fn report_receipt(
        &self,
        operator: &str,
        expected: &str,
    ) -> Result<Value> {
        let at: String = self
            .connection
            .query_row("SELECT CURRENT_TIMESTAMP", [], |row| row.get(0))?;
        Ok(json!({"operator":self.approval_operator(operator)?,"at":at,"hash":expected}))
    }

    /// Record one answer per question before starting a fresh call.
    ///
    /// # Errors
    /// Refuses stale questions, unsafe answers or missing attribution.
    pub fn answer_product(
        &self,
        run: RunId,
        expected: &str,
        operator: &str,
        answers: &[String],
    ) -> Result<()> {
        let _lease = self.lock_workflow(run)?;
        let mut report = self.pending_product(run)?;
        ensure!(
            report["hash"] == expected
                && report["questions"]
                    .as_array()
                    .is_some_and(|q| q.len() == answers.len()),
            "supply the current hash and one answer per question in order"
        );
        let mut decision = self.report_receipt(operator, expected)?;
        decision["questions"] = report["questions"].take();
        decision["answers"] = json!(answers);
        check_strings(&decision, Scanner::new(self.state_dir()?, &[]))?;
        report["owner_decisions"]
            .as_array_mut()
            .ok_or(InvalidReport)?
            .push(decision);
        seal(&mut report)?;
        self.update_report(run, &report)
    }

    /// Continue a saved product conversation without claiming the source issue.
    ///
    /// # Errors
    /// Rejects changed inputs, a different issue or an invalid provider reply.
    pub fn continue_product(
        &self,
        run: RunId,
        policy: &Policy,
        tracker: &Tracker<'_>,
        providers: (&mut impl Adapter, &mut impl Adapter),
        cancel: &AtomicBool,
    ) -> Result<()> {
        if let Tracker::Shared(shared) = tracker {
            shared.refresh()?;
        }
        let identity = self.issue_binding(run)?.ok_or(DitError::IssueIdentity)?;
        tracker.ready_issue(self.run(run)?.task.issue(), Some(&identity), None)?;
        self.advance_product(run, policy, providers, cancel, tracker)
    }

    pub(in crate::workflow::reports) fn advance_product(
        &self,
        run: RunId,
        policy: &Policy,
        (author, critic): (&mut impl Adapter, &mut impl Adapter),
        cancel: &AtomicBool,
        search: &dyn Search,
    ) -> Result<()> {
        let _lease = self.lock_workflow(run)?;
        let _scope = safety::for_store(self)?;
        let _run = safety::for_run(run);
        self.check_schedule()?;
        policy.check_assignment(author, critic, false)?;
        let mut report = self.pending_product(run)?;
        ensure!(
            report["policy"] == policy.digest
                && report["workflow"] == policy.flow.sha256
                && report["questions"].is_null()
                && report["plan"].is_null()
                && report["owner_decisions"][0].is_object(),
            "expected an answered product report and the original policy"
        );
        let source = self.report_source(run)?;
        let revision = serde_json::from_value(report["revision"].clone())?;
        let session = Session {
            store: self,
            run,
            source: &source,
            revision: &revision,
            policy,
            cancel,
        };
        let files = session.collect()?;
        let result = round(&session, &files, &mut report, author, critic, search);
        unchanged(&source, &revision)?;
        result?;
        safety::check()?;
        ensure!(!cancel.load(Ordering::Relaxed), "cancelled");
        self.ensure_current(run)?;
        seal(&mut report)?;
        self.update_report(run, &report)
    }

    /// Read the verified hash of the undecided product plan.
    ///
    /// # Errors
    /// Refuses a stale plan or a report still waiting for answers.
    pub fn product_approval_hash(&self, run: RunId) -> Result<String> {
        let report = self.product_for_approval(run, None)?;
        Ok(report["hash"].as_str().ok_or(InvalidReport)?.to_owned())
    }

    fn product_for_approval(&self, run: RunId, expected: Option<&str>) -> Result<Value> {
        let report = self.pending_product(run)?;
        ensure!(
            expected.is_none_or(|hash| report["hash"] == hash) && report["plan"].is_object(),
            "expected the current plan hash"
        );
        Ok(report)
    }

    /// Authorize only the exact reviewed set of tasks, matches and policies.
    ///
    /// # Errors
    /// Rejects stale hashes, open questions or a previous decision.
    pub fn approve_product(&self, run: RunId, expected: &str, operator: &str) -> Result<()> {
        let _lease = self.lock_workflow(run)?;
        let mut report = self.product_for_approval(run, Some(expected))?;
        let mut decision = self.report_receipt(operator, expected)?;
        decision["status"] = json!("approved");
        check_strings(&decision, Scanner::new(self.state_dir()?, &[]))?;
        report["decision"] = decision;
        self.update_report(run, &report)
    }

    /// Export private task files to an operator-selected directory.
    ///
    /// # Errors
    /// Requires approval, valid policies, a permitted destination and fresh names.
    pub fn export_product(
        &self,
        run: RunId,
        directory: &Path,
        allow_repository: bool,
    ) -> Result<Vec<PathBuf>> {
        let _lease = self.lock_workflow(run)?;
        self.ensure_current(run)?;
        let report = self.local_report(run)?;
        let issues = tasks(&report, run.get())?;
        let mut files = vec![(
            "requirement.md".to_owned(),
            report["document"]
                .as_str()
                .ok_or(InvalidReport)?
                .as_bytes()
                .to_vec(),
        )];
        for issue in issues {
            if issue.link.is_some() {
                continue;
            }
            let id = issue.key;
            let bytes = serde_json::to_vec_pretty(&report["policies"][&id])?;
            Policy::decode(&bytes)?;
            files.push((format!("{id}.md"), issue.reference.into_bytes()));
            files.push((format!("{id}.policy.json"), bytes));
        }
        let root = destination(directory, &self.report_source(run)?, allow_repository)?;
        let mut written = Vec::new();
        for (name, _) in &files {
            let path = root.join(name);
            ensure!(
                !path.try_exists()?,
                "output already exists: {}",
                path.display()
            );
        }
        for (name, bytes) in files {
            let path = root.join(name);
            write_private(&path, &bytes)?;
            written.push(path);
        }
        Ok(written)
    }
}

fn destination(directory: &Path, source: &Path, allow: bool) -> Result<PathBuf> {
    let path = std::path::absolute(directory)?;
    let existing = path.ancestors().find(|p| p.exists()).ok_or(InvalidReport)?;
    let parent = existing.canonicalize()?;
    let tail = path.strip_prefix(existing)?;
    ensure!(
        tail.components()
            .all(|part| matches!(part, std::path::Component::Normal(_))),
        "resolve parent directory components before creating new directories"
    );
    let path = parent.join(tail);
    let check = |dir: &Path| -> Result<()> {
        if !allow {
            ensure!(
                !dir.starts_with(source)
                    && !dir
                        .ancestors()
                        .any(|p| p.join(".git").try_exists().unwrap_or(true)),
                "use an output directory outside repositories or specify --allow-repository"
            );
        }
        Ok(())
    };
    check(&parent)?;
    fs::create_dir_all(&path)?;
    let root = path.canonicalize()?;
    check(&root)?;
    Ok(root)
}

pub(in crate::workflow::reports) fn tasks(report: &Value, number: i64) -> Result<Vec<Issue>> {
    let expected = hash(report)?;
    ensure!(
        report["kind"] == "product"
            && report["run"] == number
            && report["hash"] == expected
            && report["decision"]["status"] == "approved"
            && report["decision"]["hash"] == expected,
        "approve the current product plan first"
    );
    let plan: Plan = serde_json::from_value(report["plan"].clone())?;
    let mut issues = Vec::new();
    for task in plan.tasks {
        if report["drafts"].get(&task.id).is_some() {
            continue;
        }
        let link = report["links"][&task.id]["handle"]
            .as_str()
            .map(str::to_owned);
        ensure!(task.evidenced() || link.is_some(), "missing evidence");
        issues.push(Issue {
            reference: task.body(number, &expected)?,
            key: task.id,
            title: task.title,
            dependencies: task.dependencies,
            link,
        });
    }
    Ok(issues)
}

pub(in crate::workflow::reports) fn verify_links(
    report: &Value,
    tracker: &Tracker<'_>,
) -> Result<(), DitError> {
    if let Some(links) = report["links"].as_object() {
        for link in links.values() {
            let reference = link["handle"].as_str().ok_or(DitError::IssueIdentity)?;
            if link["id"] != tracker.issue_context(reference)?.id {
                return Err(DitError::IssueIdentity);
            }
        }
    }
    Ok(())
}
