use super::{
    Adapter, AtomicBool, BTreeSet, Deserialize, Duration, Files, Inputs, InvalidReport, Ordering,
    PathBuf, Policy, Revision, Role, RunId, RunStatus, Scanner, Serialize, Session, Store, Value,
    WorkflowError, digest, fs, git, json, location_error, unchanged, write_private,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Audit {
    findings: Vec<Finding>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    title: String,
    severity: String,
    file: String,
    line: i64,
    #[serde(default, skip_serializing_if = "AttackPath::missing")]
    attack_path: AttackPath,
    proof: String,
}

// Preserve the distinction for the strict JSON round trip, even on refused rows.
#[derive(Default, Deserialize, Serialize)]
#[serde(untagged)]
enum AttackPath {
    Text(String),
    Null,
    #[default]
    #[serde(skip)]
    Missing,
}

impl AttackPath {
    fn missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Challenge {
    verdicts: Vec<Verdict>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Verdict {
    id: usize,
    disproved: bool,
    reason: String,
}

// Each check gets a fresh copy without Git metadata, sibling folders or prior check output.
fn gates(
    files: &Files,
    input: &Inputs<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<Value>, WorkflowError> {
    let mut checks = Vec::new();
    let mut remaining = super::MAX_INPUT_BYTES;
    let policy = &input.policy.document;
    for gate in &policy.gates {
        let copy = tempfile::tempdir_in(input.state_dir)?;
        for (name, text) in files {
            let path = copy.path().join(name);
            fs::create_dir_all(path.parent().ok_or(InvalidReport)?)?;
            write_private(&path, text.as_bytes())?;
        }
        let result = gate.run_private(
            copy.path(),
            "",
            input.worker,
            Duration::from_secs(policy.timeout_seconds),
            cancel,
        )?;
        if result.failure.is_some()
            || result.stdout.exceeds_limit()
            || result.stderr.exceeds_limit()
            || !matches!(result.code, Some(0..=124))
        {
            return Err(WorkflowError::GateHeld(
                "local audit check unavailable".into(),
            ));
        }
        let mut logs = Vec::new();
        for bytes in [result.stdout.complete(), result.stderr.complete()] {
            remaining = remaining
                .checked_sub(bytes.len())
                .ok_or(WorkflowError::Input)?;
            let text = std::str::from_utf8(bytes).map_err(|_| InvalidReport)?;
            Scanner::new(input.state_dir, &[]).check("local audit check", text)?;
            logs.push(text);
        }
        checks.push(
            json!({"check":gate.name(),"exit":result.code,"stdout":logs[0],"stderr":logs[1]}),
        );
    }
    Ok(checks)
}

pub(super) fn audit(
    session: &Session<'_>,
    files: &Files,
    input: &Inputs<'_>,
    author: &mut impl Adapter,
    critic: &mut impl Adapter,
) -> Result<(Value, Option<String>), WorkflowError> {
    let worker = input
        .worker
        .map(|w| w.record(input.state_dir, input.run).map(|path| (w, path)))
        .transpose()?;
    let checks = gates(files, input, session.cancel);
    if let Some((worker, path)) = worker {
        worker.finish_recorded(&path)?;
    }
    let checks = checks?;
    unchanged(input.source, session.revision)?;
    session
        .store
        .set_status(session.run, RunStatus::Reviewing)?;
    let mut data = json!({"task":input.task,"files":files,"checks":checks});
    let (audit, _) = session.ask::<Audit>(author, Role::Implement, "security-engineer",
        r#"Review only these files for defensive control failures. Return {"findings":[{"title":"...","severity":"high","file":"...","line":1,"attack_path":"...","proof":"..."}]}. Use high, medium or low. Describe the precondition and impact, without exploit instructions. Give code evidence. Return at most 64 findings."#,&data)?;
    if audit.findings.len() > 64 {
        return Err(InvalidReport);
    }
    let mut rows = Vec::new();
    let mut refused = Vec::new();
    let mut high = BTreeSet::new();
    for finding in audit.findings {
        if !matches!(finding.severity.as_str(), "high" | "medium" | "low") {
            return Err(InvalidReport);
        }
        let mut row = json!(finding);
        let reason = match &finding.attack_path {
            AttackPath::Text(s) if !s.trim().is_empty() => {
                location_error(files, &finding.file, finding.line)
            }
            _ => Some("missing attack path"),
        };
        if let Some(reason) = reason {
            row["reason"] = json!(reason);
            refused.push(row);
            continue;
        }
        let id = rows.len() + 1;
        if finding.severity == "high" {
            high.insert(id);
        }
        row["id"] = json!(id);
        row["status"] = json!("open");
        rows.push(row);
    }
    if !high.is_empty() {
        data["findings"] = json!(rows);
        let (challenge, _) = session.ask::<Challenge>(critic, Role::Review, "finding-critic",
            r#"Return {"verdicts":[{"id":1,"disproved":false,"reason":"..."}]} with exactly one reasoned verdict for each high finding and no others."#,&data)?;
        for verdict in challenge.verdicts {
            if !high.remove(&verdict.id) {
                return Err(InvalidReport);
            }
            let row = &mut rows[verdict.id - 1];
            row["reason"] = json!(verdict.reason);
            if verdict.disproved {
                row["status"] = json!("disproved");
            }
        }
        if !high.is_empty() {
            return Err(InvalidReport);
        }
    }
    Ok((
        json!({"kind":"security","checks":checks,"findings":rows,"refused":refused}),
        None,
    ))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Verification {
    fixed: bool,
    file: String,
    line: u32,
    proof: String,
}

impl Store {
    /// Save a verified re-check and return whether the finding was fixed.
    ///
    /// # Errors
    /// Rejects a different scope, unrelated revision, missing proof or failed review.
    pub fn recheck_report(
        &self,
        run: RunId,
        id: u32,
        revision: &Revision,
        policy: &Policy,
        reviewer: &mut impl Adapter,
        cancel: &AtomicBool,
    ) -> anyhow::Result<bool> {
        let _lease = self.lock_workflow(run)?;
        let _scope = crate::safety::for_store(self)?;
        let _run = crate::safety::for_run(run);
        self.check_schedule()?;
        self.ensure_current(run)?;
        let mut report = self.local_report(run)?;
        let settings = policy.document.security.as_ref().ok_or(InvalidReport)?;
        let base = settings.revision.as_str();
        let source = PathBuf::from(self.connection.query_row(
            "SELECT source FROM local_reports WHERE run_id=?1",
            [run.get()],
            |row| row.get::<_, String>(0),
        )?);
        if report["kind"] != "security"
            || report["policy"] != policy.digest
            || report["revision"] != base
            || revision.as_str() == base
            || report["workflow"] != policy.flow.sha256
        {
            return Err(InvalidReport.into());
        }
        let finding = report["findings"]
            .as_array_mut()
            .ok_or(InvalidReport)?
            .iter_mut()
            .find(|row| row["id"] == id && row["status"] == "open")
            .ok_or(InvalidReport)?;
        git::output(
            &source,
            &[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                base,
                revision.as_str(),
            ],
        )?;
        let session = Session {
            store: self,
            run,
            source: &source,
            revision,
            policy,
            cancel,
        };
        let files = session.collect()?;
        // Keep prior receipts local and out of the reviewer's context.
        let mut context = finding.clone();
        let fields = context.as_object_mut().ok_or(InvalidReport)?;
        fields.remove("receipt");
        fields.remove("receipts");
        let result = session.ask::<Verification>(
            reviewer, Role::Review, "finding-critic",
            r#"Re-check only this finding. Return {"fixed":true,"file":"...","line":1,"proof":"..."}. Explain how a changed line prevents the original condition. For a pure deletion cite a surviving line immediately before or after it in the original file. If that file was deleted, cite its original path and line. Use false if uncertain and explain why, citing the remaining condition."#,
            &json!({"finding":context,"files":files}),
        );
        unchanged(&source, revision)?;
        let (proof, attempt) = result?;
        if cancel.load(Ordering::Relaxed) {
            return Err(WorkflowError::Cancelled.into());
        }
        let hash = proof.check(&session, base, &files, finding)?;
        let receipt =
            json!({"revision":revision,"attempt":attempt,"evidence":proof,"diff_sha256":hash});
        if finding["receipts"].is_null() {
            finding["receipts"] = json!([]);
        }
        finding["receipts"]
            .as_array_mut()
            .ok_or(InvalidReport)?
            .push(receipt.clone());
        finding["receipt"] = receipt;
        if proof.fixed {
            finding["status"] = json!("fixed");
        }
        self.update_report(run, &report)?;
        Ok(proof.fixed)
    }
}

impl Verification {
    fn check(
        &self,
        session: &Session<'_>,
        base: &str,
        files: &Files,
        finding: &Value,
    ) -> anyhow::Result<String> {
        let original = finding["file"] == self.file;
        let missing = !files.contains_key(&self.file);
        if missing {
            if !original || finding["line"] != self.line {
                return Err(InvalidReport.into());
            }
        } else if location_error(files, &self.file, i64::from(self.line)).is_some() {
            return Err(InvalidReport.into());
        }
        let diff = git::text(
            session.source,
            &[
                "--no-replace-objects",
                "--literal-pathspecs",
                "diff",
                "--no-color",
                "--no-renames",
                "--unified=0",
                base,
                session.revision.as_str(),
                "--",
                &self.file,
            ],
        )?;
        let supported = if missing {
            diff.lines()
                .any(|line| line.starts_with("deleted file mode "))
        } else {
            !self.fixed
                || diff
                    .lines()
                    .any(|line| changed_line(line, self.line, original))
        };
        if !supported {
            return Err(InvalidReport.into());
        }
        Ok(digest(diff.as_bytes()))
    }
}

fn changed_line(header: &str, line: u32, original: bool) -> bool {
    let Some(range) = header
        .strip_prefix("@@ -")
        .and_then(|h| h.split_whitespace().nth(1))
        .and_then(|s| s.strip_prefix('+'))
    else {
        return false;
    };
    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
    let (Ok(start), Ok(count)) = (start.parse::<u32>(), count.parse::<u32>()) else {
        return false;
    };
    // With zero new lines Git names the line immediately before the deletion.
    if count == 0 {
        return original && (line == start || line == start.saturating_add(1));
    }
    (start..start.saturating_add(count)).contains(&line)
}
