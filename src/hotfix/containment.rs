//! All release paths consult the same local evidence. Only check fetches a target.
use super::{
    BTreeMap, Context, Controls, Fix, Path, Result, Revision, Store, Value, ensure, git, history,
    json, params, safety,
};
use crate::integration::{IntegrationPolicy, IntegrationReceipt, Mode, moved::git_steps};

pub(super) fn repository(store: &Store, name: &str, source: &Path) -> Result<Vec<Fix>> {
    let db = &store.connection;
    let roots = db
        .prepare("SELECT run FROM hotfixes WHERE repository=?1 OR source=?2 ORDER BY run")?
        .query_map(
            (name, source.to_str().context("invalid release checkout")?),
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    roots.into_iter().map(|root| Fix::load(db, root)).collect()
}

fn complete(root: &Path) -> Result<()> {
    ensure!(
        git::text(root, &["rev-parse", "--is-shallow-repository"])?.trim() == "false"
            && git::text(root, &["for-each-ref", "--count=1", "refs/replace"])?.is_empty(),
        "hotfix needs complete original Git history"
    );
    Ok(())
}

fn ancestor(root: &Path, base: &str, head: &str) -> Result<bool> {
    git_steps::ancestor(
        root,
        &base.to_owned().try_into()?,
        &head.to_owned().try_into()?,
    )
}

fn changed(root: &Path, base: &str, head: &str) -> Result<Vec<String>> {
    Ok(git::text(
        root,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            base,
            head,
            "--",
        ],
    )?
    .split_terminator('\0')
    .map(str::to_owned)
    .collect())
}

fn matching_patch(root: &Path, base: &str, fix: &str, head: &str) -> Result<Option<String>> {
    if !ancestor(root, base, head)? {
        return Ok(None);
    }
    let patch = git_steps::patch_id(root, base, fix)?.context("empty hotfix patch")?;
    let paths = changed(root, base, fix)?;
    let range = format!("{base}..{head}");
    let mut args = vec![
        "rev-list",
        "--first-parent",
        "--max-count=4097",
        &range,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    let commits = git::text(root, &args)?;
    for (index, id) in commits.lines().enumerate() {
        ensure!(index < 4096, "hotfix history exceeds 4096 changes");
        if git_steps::patch_id(root, &format!("{id}^1"), id)?.as_ref() == Some(&patch) {
            return Ok(Some(id.into()));
        }
    }
    Ok(None)
}

pub(super) fn conflicts(code: i32, text: &str) -> Result<Vec<String>> {
    let mut fields = text.split_terminator('\0');
    Revision::try_from(fields.next().context("cannot read merge tree")?.to_owned())?;
    if code == 0 && fields.next().is_none() {
        return Ok(vec![]);
    }
    let mut paths = Vec::new();
    for path in fields {
        if path.is_empty() && !paths.is_empty() && code == 1 {
            return Ok(paths);
        }
        paths.push(path.to_owned());
    }
    anyhow::bail!("cannot determine merge conflicts")
}

impl Fix {
    pub(super) fn delivered(&self, store: &Store) -> Result<Option<String>> {
        let Some(revision) = self.revision.as_deref() else {
            return Ok(None);
        };
        let state = store.state_dir()?;
        let path = state.join(format!("artifacts/run-{}/integration.json", self.run.get()));
        if !path.try_exists()? {
            return Ok(None);
        }
        let receipt: IntegrationReceipt =
            serde_json::from_slice(&crate::clean::read_evidence(state, &path)?)?;
        ensure!(
            receipt.approved().as_str() == revision
                && store.issue_binding(self.run)?.as_deref() == Some(receipt.issue.as_str()),
            "delivery receipt differs from approval"
        );
        if receipt.revision.as_str() != revision {
            let checked:bool=store.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM integration_rechecks WHERE run_id=?1 AND approved_base=?2
                 AND approved_revision=?3 AND final_revision=?4 AND outcome IN ('kept','already_merged'))",
                params![self.run.get(),self.base,revision,receipt.revision.as_str()],|r|r.get(0))?;
            ensure!(checked, "unproven delivery recheck");
        }
        Ok(Some(receipt.revision.as_str().into()))
    }

    pub(super) fn in_main(&self) -> bool {
        self.main["state"] == "included"
            && self.main["revision"].as_str() == self.revision.as_deref()
            && self.revision.is_some()
    }

    pub(super) fn contains(&self, store: &Store, root: &Path, head: &str) -> Result<Option<Value>> {
        let proof = self.evidence(store, root, head)?;
        Ok(proof["state"].is_null().then_some(proof))
    }

    fn evidence(&self, store: &Store, root: &Path, head: &str) -> Result<Value> {
        complete(root)?;
        let fix = self.revision()?;
        if ancestor(root, fix, head)? {
            return Ok(json!({"method":"ancestor","commit":fix}));
        }
        for (key, method) in [("confirmed", "operator"), ("merged_tree", "merge-tree")] {
            if let Some(commit) = self.main[key].as_str()
                && ancestor(root, commit, head)?
            {
                return Ok(json!({"method":method,"commit":commit}));
            }
        }
        if let Some(commit) = self.delivered(store)?
            && commit != fix
            && ancestor(root, &commit, head)?
        {
            return Ok(json!({"method":"recheck","commit":commit}));
        }
        if let Some(commit) = matching_patch(root, &self.base, fix, head)? {
            return Ok(json!({"method":"patch-id","commit":commit}));
        }
        let out = git::command(root)
            .args(["merge-tree", "--write-tree", "--name-only", "-z", head, fix])
            .output()?;
        let result = String::from_utf8(out.stdout)?;
        let paths = conflicts(
            out.status.code().context("merge-tree interrupted")?,
            &result,
        )?;
        if !paths.is_empty() {
            return Ok(json!({"state":"conflict","conflict":paths}));
        }
        let tree = git::text(
            root,
            &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
        )?;
        if result.trim_end_matches('\0') == tree.trim() {
            return Ok(json!({"method":"merge-tree","commit":head,"merged_tree":head}));
        }
        Ok(json!({"state":"waiting"}))
    }

    fn own_commits(&self, store: &Store) -> Result<Vec<String>> {
        let fix = self.revision()?;
        ensure!(
            ancestor(&self.source, &self.base, fix)?,
            "hotfix does not descend from the deployed base"
        );
        let proof = store
            .bugfix_audit(self.run)?
            .context("missing regression proof")?;
        ensure!(
            proof["base"] == self.base
                && proof["before"]["revision"] == proof["test"]
                && proof["before"]["outcome"] == "failed"
                && proof["after"]["outcome"] == "passed"
                && proof["after"]["revision"] == fix,
            "hotfix requires both regression proofs"
        );
        let test = proof["test"].as_str().context("missing test commit")?;
        let history = git::text(
            &self.source,
            &[
                "rev-list",
                "--parents",
                "--max-count=4097",
                &format!("{}..{fix}", self.base),
            ],
        )?;
        let mut owned = Vec::new();
        for row in history.lines() {
            let mut fields = row.split_whitespace();
            let id = fields.next().context("invalid commit")?;
            ensure!(fields.count()==1 && owned.len()<4096 && (id==test || store.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts a JOIN attempt_events e ON a.id=e.attempt_id JOIN event_details d ON e.id=d.event_id
                WHERE a.run_id=?1 AND e.name='round_revision' AND d.summary=?2)",(self.run.get(),id),|r|r.get::<_,bool>(0))?),"unexpected commit in hotfix {id}");
            owned.push(id.into());
        }
        ensure!(
            owned.last().map(String::as_str) == Some(test),
            "missing initial regression commit"
        );
        Ok(owned)
    }

    fn confirm(
        &self,
        store: &Store,
        tip: &str,
        commit: &str,
        owner: &str,
        reason: &str,
    ) -> Result<Value> {
        safety::require_operator()?;
        let owner = store.approval_operator(owner)?;
        let reason = super::reason(reason)?;
        ensure!(
            matches!(self.main["state"].as_str(), Some("waiting" | "conflict"))
                && commit != self.base
                && ancestor(&self.source, &self.base, commit)?
                && ancestor(&self.source, commit, tip)?,
            "confirm a waiting or conflicting fix on the target after the base"
        );
        let paths = changed(&self.source, &self.base, self.revision()?)?;
        let touched = changed(&self.source, &format!("{commit}^1"), commit)?;
        ensure!(
            paths.iter().any(|path| touched.contains(path)),
            "the commit touches no hotfix files"
        );
        let proof = store
            .bugfix_audit(self.run)?
            .context("missing test evidence")?;
        let files: Vec<String> = serde_json::from_value(proof["files"].clone())?;
        ensure!(!files.is_empty(), "missing regression paths");
        for file in files {
            let entry = |tree: &str| git::text(&self.source, &["ls-tree", "-z", tree, "--", &file]);
            let expected = entry(self.revision()?)?;
            ensure!(
                !expected.is_empty() && expected == entry(commit)?,
                "regression differs at {file}"
            );
        }
        Ok(
            json!({"method":"operator","commit":commit,"confirmed":commit,"operator":owner,"reason":reason}),
        )
    }
}

impl Controls<'_> {
    /// # Errors
    /// Requires a readable target and approved fix. A manual resolution also requires a terminal.
    pub fn check(
        &self,
        store: &Store,
        id: i64,
        manual: Option<(&str, &str, &str)>,
    ) -> Result<Value> {
        let fix = Fix::incident(&store.connection, id)?;
        let revision = fix.revision()?;
        let policy: IntegrationPolicy =
            serde_json::from_value(fix.document()?["integration"].clone())?;
        complete(&fix.source)?;
        let tip = if manual.is_none() || policy.mode == Mode::LocalBranch {
            git_steps::target(
                &fix.source,
                &policy,
                fix.run,
                &crate::spaces::Account::for_run(store, fix.run)?,
            )?
            .as_str()
            .to_owned()
        } else {
            fix.main["tip"]
                .as_str()
                .context("run hotfix check first")?
                .into()
        };
        let mut evidence = if let Some((commit, owner, reason)) = manual {
            fix.confirm(store, &tip, commit, owner, reason)?
        } else {
            fix.evidence(store, &fix.source, &tip)?
        };
        if evidence["state"].is_null() {
            evidence["state"] = json!("included");
        }
        for key in ["confirmed", "merged_tree", "conflict"] {
            if evidence[key].is_null() && !fix.main[key].is_null() {
                evidence[key] = fix.main[key].clone();
            }
        }
        evidence["tip"] = json!(tip);
        evidence["revision"] = json!(revision);
        let tx = history::immediate(&store.connection)?;
        tx.execute(
            "UPDATE hotfixes SET main=?2 WHERE run=?1",
            (fix.root, evidence.to_string()),
        )?;
        fix.record(&tx, "hotfix-main", manual.is_some(), evidence)?;
        tx.commit()?;
        let mut view = self.show(store, id, false)?;
        match view["main"]["state"].as_str() {
            Some("conflict") => {
                view["next"] = json!(format!(
                    "Resolve the listed paths on the target, then run hotfix check {id} before confirm-main."
                ));
            }
            Some("waiting") => {
                view["next"] = json!(format!(
                    "Bring the reviewed branch into the target, then run hotfix check {id}."
                ));
            }
            _ => {}
        }
        Ok(view)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Cannot prove the fix for incident {0}, run {1}, in this release. Run hotfix check {0}.")]
pub(crate) struct Missing(i64, i64);

pub(crate) fn require(store: &Store, name: &str, source: &Path, head: &Revision) -> Result<()> {
    for fix in repository(store, name, source)? {
        if fix.revision.is_some()
            && !fix.in_main()
            && (fix.cancelled.is_none() || fix.production_outstanding(store)?)
            && !matches!(fix.contains(store, source, head.as_str()), Ok(Some(_)))
        {
            return Err(Missing(fix.id, fix.run.get()).into());
        }
    }
    Ok(())
}

pub(crate) fn select(
    store: &Store,
    id: i64,
    name: &str,
    source: &Path,
    settings: Option<&crate::presence::Settings>,
) -> Result<Revision> {
    let fix = Fix::incident(&store.connection, id)?;
    ensure!(
        fix.active() && fix.repository == name && fix.source == source,
        "an active hotfix for this repository is required"
    );
    let revision = Revision::try_from(fix.revision()?.to_owned())?;
    ensure!(
        store.audit_with_presence(fix.run, settings)?.run.status == crate::run::RunStatus::Approved
            && fix.delivered(store)?.is_some(),
        "approve and deliver the hotfix first"
    );
    store.approval_proof(fix.run, &revision, settings)?;
    fix.own_commits(store)?;
    super::guard_change(store, fix.run, source, &revision)?;
    Ok(revision)
}

pub(crate) fn links(
    store: &Store,
    name: &str,
    source: &Path,
    head: &str,
) -> Result<BTreeMap<String, u32>> {
    let mut links = BTreeMap::new();
    for fix in repository(store, name, source)? {
        if let Some(revision) = fix.revision.as_deref()
            && (revision == head || (!fix.completed && ancestor(source, revision, head)?))
        {
            let number = store.run(fix.run)?.task.issue().get();
            for commit in fix.own_commits(store)? {
                links.insert(commit, number);
            }
        }
    }
    Ok(links)
}

pub(super) fn deferred(db: &rusqlite::Connection, run: i64, revision: &str) -> Result<Vec<String>> {
    Ok(db
        .prepare(
            "SELECT DISTINCT gate FROM gate_decisions WHERE run_id=?1 AND revision=?2
        AND (outcome='skipped' OR reason LIKE 'Reused %') ORDER BY gate",
        )?
        .query_map((run, revision), |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn full_check(
    store: &Store,
    name: &str,
    source: &Path,
    head: &Revision,
    view: &Value,
) -> Result<()> {
    for fix in repository(store, name, source)? {
        if fix.revision.is_none() || fix.completed {
            continue;
        }
        let gates = deferred(&store.connection, fix.run.get(), fix.revision()?)?;
        if gates.is_empty() || fix.contains(store, source, head.as_str())?.is_none() {
            continue;
        }
        let checks = &view["record"]["checks"];
        ensure!(
            checks["status"] == "green" && checks["revision"] == head.as_str(),
            "missing full check on the release commit"
        );
        let passed = checks["gates"]
            .as_array()
            .context("missing full check gates")?;
        for gate in gates {
            ensure!(
                passed
                    .iter()
                    .any(|g| g["name"] == gate && g["outcome"] == "passed"),
                "missing deferred gate {gate}"
            );
        }
    }
    Ok(())
}

pub(crate) fn prepared(store: &Store, id: i64, view: &Value) -> Result<()> {
    let fix = Fix::incident(&store.connection, id)?;
    ensure!(
        view["record"]["commit"] == fix.revision()? && view["record"]["version"] == fix.patch,
        "unexpected release commit or patch version"
    );
    ensure!(store.connection.execute("UPDATE hotfixes SET release=?2 WHERE run=?1 AND cancelled IS NULL AND completed IS NULL",
        (fix.root,view["digest"].as_str().context("missing release digest")?))?==1,"inactive hotfix");
    Ok(())
}
