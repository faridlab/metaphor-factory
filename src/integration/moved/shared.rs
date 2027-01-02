//! Compare an ordinary verbatim patch and independently proved shared files.
use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{ApprovedRun, Decision, Revision, Scanner, Turn, git_steps, safe_names};
use crate::{dependency_changes::locks::Lock, workflow::migrations};

mod policy;
mod programs;
#[cfg(test)]
mod tests;
mod tree;

use policy::Kind;
pub(super) use policy::{Rule, validate};
use tree::{Entry, Tree, lines};

struct Selected<'a> {
    rules: Vec<&'a Rule>,
    exports: BTreeSet<String>,
}

impl<'a> Selected<'a> {
    fn new(rules: &'a [Rule], changes: &[String], target: &[String]) -> Self {
        let mut selected = Self {
            rules: Vec::new(),
            exports: BTreeSet::new(),
        };
        for rule in rules {
            match rule.kind {
                Kind::Migrations => continue,
                Kind::Generated => {
                    if !changes.iter().any(|file| rule.covers(file)) {
                        continue;
                    }
                }
                Kind::Lockfile | Kind::ExportList => {
                    let both: Vec<_> = rule
                        .paths
                        .iter()
                        .filter(|file| changes.contains(file) && target.contains(file))
                        .collect();
                    if both.is_empty() {
                        continue;
                    }
                    if rule.kind == Kind::ExportList {
                        selected.exports.extend(both.into_iter().cloned());
                    }
                }
            }
            selected.rules.push(rule);
        }
        selected
    }

    fn paths(&self) -> impl Iterator<Item = &str> {
        self.rules
            .iter()
            .filter(|r| r.kind != Kind::ExportList)
            .flat_map(|r| &r.paths)
            .chain(&self.exports)
            .map(String::as_str)
    }

    fn covers(&self, name: &str) -> bool {
        self.exports.contains(name)
            || self
                .rules
                .iter()
                .any(|r| r.kind != Kind::ExportList && r.covers(name))
    }

    fn detail(
        &self,
        trees: &Trees,
        result: &Tree,
        scanner: Scanner<'_>,
        exports_only: bool,
    ) -> Value {
        let mut left = 50;
        Value::Array(
            self.rules
                .iter()
                .filter(|rule| !exports_only || rule.kind == Kind::ExportList)
                .map(|rule| {
                    let files: Vec<_> = trees
                        .paths(result)
                        .into_iter()
                        .filter(|&p| {
                            rule.covers(p)
                                && self.covers(p)
                                && (trees.base.get(p) != trees.approved.get(p)
                                    || trees.target.get(p) != result.get(p))
                        })
                        .take(left)
                        .map(str::to_owned)
                        .collect();
                    left -= files.len();
                    json!({"kind":rule.kind,"files":safe_names(&files,scanner)})
                })
                .collect(),
        )
    }
}

fn numbered(files: &[String]) -> impl Iterator<Item = (&str, Vec<u128>)> {
    files.iter().filter_map(|name| {
        let path = Path::new(name);
        if let Some((up, down)) = migrations::pair(path)
            && path == down
            && files.iter().any(|f| Path::new(f) == up)
        {
            return None;
        }
        Some((name.as_str(), migrations::version(path)?))
    })
}

fn migration_conflict(
    changes: &[String],
    target: &[String],
) -> Option<(&'static str, Vec<String>)> {
    let mut lower = None;
    let numbers: Vec<_> = numbered(target).collect();
    for (path, version) in numbered(changes) {
        for (other, number) in &numbers {
            if Path::new(path).parent() != Path::new(other).parent() {
                continue;
            }
            if &version == number {
                return Some((
                    "New migrations have the same number. A person must choose the number in a new run",
                    vec![path.into(), (*other).into()],
                ));
            }
            if &version < number {
                lower = Some((
                    "The approved migration has a lower number than a new target migration. A person must choose the number in a new run",
                    vec![path.into(), (*other).into()],
                ));
            }
        }
    }
    lower
}

fn hold(
    decision: &mut Decision,
    outcome: &str,
    reason: &str,
    files: &[String],
    scanner: Scanner<'_>,
) {
    decision.outcome = outcome.into();
    decision.detail["files"] = json!(safe_names(files, scanner));
    decision.detail["reason"] = json!(reason);
}

// False means that no shared path needs rebuilding. Continue the normal replay.
pub(super) fn check(
    decision: &mut Decision,
    turn: &Turn<'_>,
    run: &ApprovedRun,
    rules: &[Rule],
    scanner: Scanner<'_>,
) -> Result<bool> {
    let root = &run.worktree;
    let base = &decision.approved_base;
    let tip = &decision.target_revision;
    if rules.iter().any(|rule| rule.kind == Kind::Migrations) {
        let added = |head: &Revision| -> Result<Vec<String>> {
            Ok(tree::diff(root, base, head, true)?
                .into_iter()
                .filter(|path| {
                    rules
                        .iter()
                        .any(|rule| rule.kind == Kind::Migrations && rule.covers(path))
                })
                .collect())
        };
        if let Some((reason, files)) = migration_conflict(&added(&run.revision)?, &added(tip)?) {
            hold(decision, "conflict", reason, &files, scanner);
            return Ok(true);
        }
    }
    let changes = tree::diff(root, base, &run.revision, false)?;
    let selected = Selected::new(rules, &changes, &tree::diff(root, base, tip, false)?);
    if selected.rules.is_empty() {
        return Ok(false);
    }
    let trees = Trees {
        root,
        base: tree::read(root, base, &selected)?,
        approved: tree::read(root, &run.revision, &selected)?,
        target: tree::read(root, tip, &selected)?,
    };
    let commits = tree::chain(root, base, &run.revision)?;
    let stripped = trees.strip(base, &commits, &selected)?;
    let replay = git_steps::replay(
        root,
        &stripped,
        base,
        tip,
        turn.store.state_dir()?,
        turn.run,
        true,
    )?;
    let head = match replay {
        git_steps::Replay::Conflict(files) => {
            decision.outcome = "conflict".into();
            decision.detail = json!({"files":safe_names(&files,scanner)});
            return Ok(true);
        }
        git_steps::Replay::Head(head) => head,
    };
    // Both diffs have their shared paths fixed to their own starting trees.
    ensure!(
        tree::read(root, &head, &selected)? == trees.target,
        "replay changed shared files"
    );
    let original = git_steps::patch_id(root, base.as_str(), stripped.as_str())?;
    decision.patch_id = git_steps::patch_id(root, tip.as_str(), head.as_str())?;
    if decision.patch_id.is_none() && (original.is_some() || trees.target == trees.approved) {
        if trees.target == trees.approved {
            decision.outcome = "already_merged".into();
            decision.final_revision = Some(tip.clone());
        } else {
            hold(
                decision,
                "changed",
                "Target contains the ordinary patch but the shared files differ",
                &changes,
                scanner,
            );
        }
        return Ok(true);
    }
    let replayed = tree::chain(root, tip, &head)?;
    if original != decision.patch_id || replayed.len() != commits.len() {
        hold(
            decision,
            "changed",
            "Reviewed patch outside shared files or commit count changed",
            &changes,
            scanner,
        );
        return Ok(true);
    }
    let parent = replayed.iter().rev().nth(1).unwrap_or(tip).clone();
    trees.finish(decision, turn, &selected, &head, &parent, scanner)?;
    Ok(true)
}

struct Trees<'a> {
    root: &'a Path,
    base: Tree,
    approved: Tree,
    target: Tree,
}

impl Trees<'_> {
    fn strip(
        &self,
        base: &Revision,
        commits: &[Revision],
        selected: &Selected<'_>,
    ) -> Result<Revision> {
        let root = self.root;
        let mut stripped = base.clone();
        for commit in commits {
            let files = tree::read(root, commit, selected)?;
            stripped = tree::commit(root, commit, &stripped, &files, &self.base)?;
            ensure!(
                tree::diff(root, commit, &stripped, false)?
                    .iter()
                    .all(|p| selected.covers(p)),
                "unexpected change while setting files aside"
            );
        }
        Ok(stripped)
    }

    fn paths<'a>(&'a self, result: &'a Tree) -> BTreeSet<&'a str> {
        [&self.base, &self.approved, &self.target, result]
            .into_iter()
            .flat_map(|t| t.keys().map(String::as_str))
            .collect()
    }

    fn bytes(&self, tree: &Tree, path: &str) -> Result<Vec<u8>> {
        tree.get(path)
            .map(|file| file.read(self.root))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn export(&self, path: &str) -> Result<Option<Entry>> {
        let (Some(current), Some(approved)) = (self.target.get(path), self.approved.get(path))
        else {
            return Ok(None);
        };
        let base = self.bytes(&self.base, path)?;
        let target = current.read(self.root)?;
        let change = approved.read(self.root)?;
        let Some(result) = tree::union(&target, &base, &change)? else {
            return Ok(None);
        };
        if lines(&base, &change)? != lines(&target, &result)? {
            return Ok(None);
        }
        if !self.base.contains_key(path) && current.mode != approved.mode {
            return Ok(None);
        }
        let mode = if self
            .base
            .get(path)
            .is_some_and(|old| old.mode == approved.mode)
        {
            &current.mode
        } else {
            &approved.mode
        };
        Ok(Some(Entry::store(self.root, mode.clone(), &result)?))
    }

    fn finish(
        &self,
        decision: &mut Decision,
        turn: &Turn<'_>,
        selected: &Selected<'_>,
        head: &Revision,
        parent: &Revision,
        scanner: Scanner<'_>,
    ) -> Result<()> {
        let mut result = self.target.clone();
        for name in &selected.exports {
            let Some(entry) = self.export(name)? else {
                hold(
                    decision,
                    "conflict",
                    "Conflicting export list edits",
                    std::slice::from_ref(name),
                    scanner,
                );
                return Ok(());
            };
            result.insert(name.clone(), entry);
        }
        let input = if selected.exports.is_empty() {
            head.clone()
        } else {
            tree::commit(self.root, head, parent, &self.target, &result)?
        };
        let checks = tempfile::Builder::new()
            .prefix("recheck-")
            .tempdir_in(turn.artifacts)?
            .keep();
        let programs = programs::Batch {
            turn,
            trees: self,
            directory: &checks,
            scanner,
        };
        if !programs.run(decision, selected, &input, &mut result)? {
            if !selected.exports.is_empty() {
                decision.detail["rebuilt"] = selected.detail(self, &result, scanner, true);
            }
            return Ok(());
        }
        decision.detail["rebuilt"] = selected.detail(self, &result, scanner, false);
        for rule in &selected.rules {
            let differences = match rule.kind {
                Kind::Generated => self.generated(rule, &result)?,
                Kind::Lockfile => self.lock_changes(&rule.paths[0], &result)?,
                _ => continue,
            };
            if !differences.is_empty() {
                let reason = if rule.kind == Kind::Generated {
                    "Rebuilt generated files differ from the approved change and need a new review"
                } else {
                    "The rebuilt lock file differs from the approved change and needs a new review"
                };
                hold(decision, "changed", reason, &differences, scanner);
                return Ok(());
            }
        }
        let final_head = tree::commit(self.root, head, parent, &self.target, &result)?;
        let tip = &decision.target_revision;
        ensure!(
            git_steps::ancestor(self.root, tip, &final_head)?
                && tree::chain(self.root, tip, &final_head)?.len()
                    == git_steps::commits(
                        self.root,
                        &decision.approved_base,
                        &decision.approved_revision
                    )?
                    .len()
                && tree::diff(self.root, head, &final_head, false)?
                    .iter()
                    .all(|p| selected.covers(p))
                && tree::read(self.root, &final_head, selected)? == result,
            "unexpected rebuilt commit"
        );
        decision.recheck(turn, self.root, final_head, &checks, scanner)
    }

    fn generated(&self, rule: &Rule, result: &Tree) -> Result<Vec<String>> {
        let mut changed = Vec::new();
        for path in self.paths(result).into_iter().filter(|p| rule.covers(p)) {
            if self.base.get(path) == self.approved.get(path)
                && self.target.get(path) == result.get(path)
            {
                continue;
            }
            if mode_change(&self.base, &self.approved, path)
                != mode_change(&self.target, result, path)
                || lines(
                    &self.bytes(&self.base, path)?,
                    &self.bytes(&self.approved, path)?,
                )? != lines(&self.bytes(&self.target, path)?, &self.bytes(result, path)?)?
            {
                changed.push(path.to_owned());
            }
        }
        Ok(changed)
    }

    fn lock(&self, tree: &Tree, path: &str) -> Result<Option<Lock>> {
        let name = Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .context("missing lock file name")?;
        Ok(Lock::parse(name, &self.bytes(tree, path)?))
    }

    fn lock_changes(&self, path: &str, result: &Tree) -> Result<Vec<String>> {
        let mut changes = vec![path.to_owned()];
        let (Some(base), Some(approved), Some(target), Some(rebuilt)) = (
            self.lock(&self.base, path)?,
            self.lock(&self.approved, path)?,
            self.lock(&self.target, path)?,
            self.lock(result, path)?,
        ) else {
            changes.push("unreadable lock file or repeated package identity".into());
            return Ok(changes);
        };
        changes.extend(base.differences(&approved, &target, &rebuilt));
        if changes.len() == 1
            && mode_change(&self.base, &self.approved, path)
                == mode_change(&self.target, result, path)
        {
            changes.clear();
        }
        Ok(changes)
    }
}

// A target-only mode change is safe when the rebuild preserves it.
fn mode_change<'a>(
    before: &'a Tree,
    after: &'a Tree,
    path: &str,
) -> Option<(Option<&'a str>, Option<&'a str>)> {
    let old = before.get(path).map(|e| e.mode.as_str());
    let new = after.get(path).map(|e| e.mode.as_str());
    (old != new).then_some((old, new))
}
