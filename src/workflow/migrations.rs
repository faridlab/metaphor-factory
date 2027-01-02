//! Compare committed migration trees before running any project commands.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{Policy, Round, WorkflowError, slots, write_record};
use crate::{
    gates::GateRecord,
    git,
    handoff::Revision,
    review::{ReportedFinding, Severity},
    run::RunId,
    store::Store,
    worktree::{Changes, WorktreeError},
};

mod database;
mod postgres;
mod proof;
mod sql;
#[cfg(test)]
mod tests;

pub(super) use database::cleanup;
pub(super) const NAME: &str = "migrations";

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Engine {
    Sqlite,
    Postgres,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    paths: Vec<PathBuf>,
    engine: Engine,
    postgres: Option<postgres::Server>,
    #[serde(default)]
    paired: bool,
    #[serde(default)]
    require_rls: bool,
    apply_all: Vec<String>,
    apply_one: Vec<String>,
    rollback_one: Vec<String>,
    load_data: Option<Vec<String>>,
}

impl Settings {
    fn commands(&self) -> impl Iterator<Item = &Vec<String>> {
        [&self.apply_all, &self.apply_one, &self.rollback_one]
            .into_iter()
            .chain(&self.load_data)
    }

    pub(super) fn valid(&self) -> bool {
        !self.paths.is_empty()
            && self.paths.iter().all(|path| {
                !path.as_os_str().is_empty()
                    && path
                        .components()
                        .all(|part| matches!(part, Component::Normal(_)))
                    && !path.as_os_str().as_encoded_bytes().contains(&0)
            })
            && self.commands().all(|cmd| {
                cmd.first()
                    .is_some_and(|program| Path::new(program).is_absolute())
                    && cmd.iter().all(|arg| !arg.contains('\0'))
            })
            && match (&self.engine, &self.postgres) {
                (Engine::Sqlite, None) => true,
                (Engine::Postgres, Some(server)) => server.valid(),
                _ => false,
            }
    }

    pub(super) fn outside(&self, source: &Path) -> Result<bool, WorkflowError> {
        for cmd in self.commands() {
            if Path::new(&cmd[0]).canonicalize()?.starts_with(source) {
                return Ok(false);
            }
        }
        if let Some(server) = &self.postgres {
            return server.outside(source);
        }
        Ok(true)
    }

    pub(super) fn covers(&self, path: &Path) -> bool {
        self.paths.iter().any(|dir| path.starts_with(dir))
    }
}

pub(super) struct GateRun<'a> {
    root: &'a Path,
    store: &'a Store,
    run: RunId,
    policy: &'a Policy,
    pub(super) changes: &'a Changes,
    cancel: &'a AtomicBool,
    environment: &'a str,
}

#[derive(Default, Serialize)]
pub(super) struct Assessment {
    held: bool,
    pub(super) findings: Vec<ReportedFinding>,
    steps: Vec<Step>,
    #[serde(skip)]
    base: Vec<PathBuf>,
}

#[derive(Serialize)]
struct Step {
    up: PathBuf,
    down: PathBuf,
}

impl Assessment {
    fn refuse(&mut self, path: &Path, summary: &str) {
        self.held = true;
        self.findings
            .push(finding(path, 1, summary, Severity::Critical));
    }
}

fn finding(path: &Path, line: u32, summary: &str, severity: Severity) -> ReportedFinding {
    ReportedFinding {
        severity,
        category: "migration".into(),
        file: Some(path.to_owned()),
        line: Some(line),
        summary: summary.into(),
        failure_scenario: "The migration may lose data, block writes or expose rows.".into(),
        suggested_fix: "Keep released files intact and test a reversible change with data.".into(),
    }
}

impl<'a> GateRun<'a> {
    pub(super) fn new(round: &Round<'a>, changes: &'a Changes) -> Self {
        Self {
            root: round.checkout.path(),
            store: round.store,
            run: round.input.run,
            policy: round.input.policy,
            changes,
            cancel: round.cancel,
            environment: round.input.environment,
        }
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.policy.document.timeout_seconds)
    }

    fn settings(&self) -> Result<&Settings, WorkflowError> {
        self.policy
            .document
            .migrations
            .as_ref()
            .ok_or(WorkflowError::MigrationPolicy)
    }

    pub(super) fn assess(&self) -> Result<Option<Assessment>, WorkflowError> {
        let Some(settings) = &self.policy.document.migrations else {
            return Ok(None);
        };
        if !self.changes.files.iter().any(|path| settings.covers(path)) {
            return Ok(None);
        }
        let before = tree(self.root, &self.changes.base, settings)?;
        self.assess_from(settings, &before).map(Some)
    }

    // A full check replays the committed sequence from an empty database.
    pub(super) fn full(&self, directory: &Path) -> Result<GateRecord, WorkflowError> {
        let plan = self.assess_from(self.settings()?, &BTreeMap::new())?;
        self.record(&plan, directory)?;
        self.receipt(&plan, &directory.join("receipt.json"))
    }

    fn assess_from(
        &self,
        settings: &Settings,
        before: &BTreeMap<PathBuf, String>,
    ) -> Result<Assessment, WorkflowError> {
        let after = tree(self.root, &self.changes.tested, settings)?;
        let mut plan = Assessment::default();
        let mut added = BTreeSet::new();
        for (path, entry) in before {
            if after.get(path) != Some(entry) {
                plan.refuse(path, "A released migration was edited, removed or renamed");
            }
            plan.base.push(path.clone());
        }
        for (path, entry) in &after {
            if !regular_file(entry) {
                plan.refuse(
                    path,
                    "Migration file type is unknown. Only regular files are allowed",
                );
            }
            if !before.contains_key(path) {
                added.insert(path.as_path());
            }
        }
        let paired_dirs: BTreeSet<_> = after
            .keys()
            .filter(|path| pair(path).is_some())
            .filter_map(|path| path.parent())
            .collect();
        for &path in &added {
            let (up, down) =
                if settings.paired || path.parent().is_some_and(|dir| paired_dirs.contains(dir)) {
                    let Some((up, down)) = pair(path) else {
                        plan.refuse(path, "Expected matching .up.sql and .down.sql files");
                        continue;
                    };
                    if !added.contains(up.as_path()) || !added.contains(down.as_path()) {
                        plan.refuse(path, "Missing new up or down migration file");
                        continue;
                    }
                    if path == down {
                        continue;
                    }
                    (up, down)
                } else {
                    (path.to_path_buf(), path.to_path_buf())
                };
            if before
                .keys()
                .any(|old| old.parent() == path.parent() && out_of_order(old, path))
                || plan
                    .steps
                    .iter()
                    .any(|step| step.up.parent() == path.parent() && out_of_order(&step.up, path))
            {
                plan.refuse(
                    path,
                    "Migration order must follow the released sequence with a unique version",
                );
            }
            plan.steps.push(Step { up, down });
        }
        if !plan.held && plan.steps.is_empty() {
            return Err(WorkflowError::GateHeld("unknown migration change".into()));
        }
        if !plan.held {
            for path in after.keys() {
                self.inspect_file(path, added.contains(path.as_path()), &mut plan)?;
            }
        }
        Ok(plan)
    }

    fn inspect_file(
        &self,
        path: &Path,
        added: bool,
        plan: &mut Assessment,
    ) -> Result<(), WorkflowError> {
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
        {
            let bytes = self.blob(&self.changes.tested, path)?;
            let Ok(text) = std::str::from_utf8(&bytes) else {
                plan.refuse(path, "SQL effects unknown. Use UTF-8 migration files");
                return Ok(());
            };
            if let Some(line) = sql::redirection(text) {
                plan.held = true;
                plan.findings.push(finding(
                    path,
                    line,
                    "Database or client redirection is forbidden",
                    Severity::Critical,
                ));
            }
            if added {
                sql::inspect(path, text, self.settings()?.require_rls, &mut plan.findings);
            }
        } else if added {
            plan.findings.push(finding(
                path,
                1,
                "Migration effects unknown outside readable SQL",
                Severity::Minor,
            ));
        }
        Ok(())
    }

    pub(super) fn check(&self, directory: &Path) -> Result<Option<Assessment>, WorkflowError> {
        let assessment = self.assess()?;
        if let Some(plan) = &assessment {
            self.record(plan, directory)?;
        }
        Ok(assessment)
    }

    fn blob(&self, revision: &Revision, path: &Path) -> Result<Vec<u8>, WorkflowError> {
        let name = path.to_str().ok_or(WorktreeError::UnsupportedPath)?;
        Ok(git::output(
            self.root,
            &["cat-file", "blob", &format!("{}:{name}", revision.as_str())],
        )
        .map_err(WorktreeError::from)?)
    }

    pub(super) fn record(&self, plan: &Assessment, directory: &Path) -> Result<(), WorkflowError> {
        let report = serde_json::json!({"base":self.changes.base,"revision":self.changes.tested,
            "policy":self.policy.digest,"assessment":plan});
        let file = "migration-assessment.json";
        self.policy
            .scanner(self.store.state_dir()?)
            .check(file, &serde_json::to_string(&report)?)?;
        write_record(&directory.join(file), &report)?;
        if plan.held {
            let reason = plan
                .findings
                .first()
                .map_or("invalid migration", |f| f.summary.as_str());
            return Err(WorkflowError::GateHeld(format!(
                "migrations: {reason} (see {file})"
            )));
        }
        Ok(())
    }
}

fn regular_file(entry: &str) -> bool {
    entry.starts_with("100644 blob ") || entry.starts_with("100755 blob ")
}

fn tree(
    root: &Path,
    rev: &Revision,
    settings: &Settings,
) -> Result<BTreeMap<PathBuf, String>, WorkflowError> {
    let mut args = vec!["ls-tree", "-rz", rev.as_str(), "--"];
    for path in &settings.paths {
        args.push(path.to_str().ok_or(WorktreeError::UnsupportedPath)?);
    }
    let entries = git::text(root, &args).map_err(WorktreeError::from)?;
    let mut result = BTreeMap::new();
    for entry in entries.split_terminator('\0') {
        let (meta, path) = entry
            .split_once('\t')
            .ok_or(WorktreeError::UnsupportedPath)?;
        result.insert(PathBuf::from(path), meta.to_owned());
    }
    Ok(result)
}

pub(crate) fn pair(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let name = path.file_name()?.to_str()?;
    let stem = name
        .strip_suffix(".up.sql")
        .or_else(|| name.strip_suffix(".down.sql"))?;
    Some((
        path.with_file_name(format!("{stem}.up.sql")),
        path.with_file_name(format!("{stem}.down.sql")),
    ))
}

pub(crate) fn version(path: &Path) -> Option<Vec<u128>> {
    let name = path.file_name()?.to_str()?;
    let prefix = name.trim_start_matches(|c: char| c.is_ascii_digit() || c == '_');
    let numbers = name[..name.len() - prefix.len()].trim_end_matches('_');
    numbers.split('_').map(|part| part.parse().ok()).collect()
}

fn out_of_order(old: &Path, new: &Path) -> bool {
    match (version(old), version(new)) {
        (Some(a), Some(b)) => a >= b,
        _ => old >= new,
    }
}

pub(super) fn comparison(
    root: &Path,
    policy: &Policy,
    base: &Revision,
    release: &Revision,
) -> Result<Option<&'static str>, WorkflowError> {
    let settings = policy
        .document
        .migrations
        .as_ref()
        .ok_or(WorkflowError::MigrationPolicy)?;
    let before = tree(root, base, settings)?;
    let after = tree(root, release, settings)?;
    // Two empty trees cannot prove a misspelled migration path is safe.
    if !settings.paths.iter().all(|dir| {
        after
            .iter()
            .any(|(path, meta)| path != dir && path.starts_with(dir) && regular_file(meta))
    }) {
        return Ok(None);
    }
    Ok(Some(if before == after {
        "unchanged"
    } else {
        "changed"
    }))
}
