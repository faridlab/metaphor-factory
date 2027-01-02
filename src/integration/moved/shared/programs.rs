use std::{collections::BTreeMap, fs, io, os::unix::fs::PermissionsExt, path::Path};

use anyhow::{Context, Result, bail, ensure};

use super::{
    Decision, Entry, Kind, Revision, Rule, Scanner, Selected, Tree, Trees, Turn, hold, safe_names,
};
use crate::{
    gates::{Gate, Operation},
    git,
    workflow::weekly,
    worktree,
};

pub(super) struct Batch<'a> {
    pub turn: &'a Turn<'a>,
    pub trees: &'a Trees<'a>,
    pub directory: &'a Path,
    pub scanner: Scanner<'a>,
}

type Changes = BTreeMap<String, Option<Entry>>;

impl Batch<'_> {
    pub(super) fn run(
        &self,
        decision: &mut Decision,
        selected: &Selected<'_>,
        input: &Revision,
        result: &mut Tree,
    ) -> Result<bool> {
        let mut programs = Vec::new();
        let mut rules = Vec::new();
        for &rule in &selected.rules {
            let Some(rebuild) = &rule.rebuild else {
                continue;
            };
            let mut gate: Gate = serde_json::from_value(serde_json::to_value(&rebuild.0)?)?;
            gate.rebuilding = true;
            if rule.kind == Kind::Lockfile {
                let path = &rule.paths[0];
                ensure!(
                    self.trees.lock(&self.trees.target, path)?.is_some(),
                    "{}: unreadable target lock file {path}, fix the target first",
                    gate.name()
                );
                let (Some(base), Some(approved)) = (
                    self.trees.lock(&self.trees.base, path)?,
                    self.trees.lock(&self.trees.approved, path)?,
                ) else {
                    hold(
                        decision,
                        "changed",
                        "Unreadable lock file or repeated package identity needs a new review",
                        &rule.paths,
                        self.scanner,
                    );
                    return Ok(false);
                };
                if let Operation::Native { args, .. } = &mut gate.operation
                    && let Some(index) = args.iter().position(|arg| arg == "{packages}")
                {
                    args.splice(index..=index, base.arguments(&approved)?);
                }
            }
            rules.push(rule);
            programs.push(gate);
        }
        for (index, (&rule, gate)) in rules.iter().zip(&programs).enumerate() {
            if rule.kind != Kind::Generated {
                continue;
            }
            let probe = |label: &str, revision: &Revision| -> Result<Vec<String>> {
                let changes = self.execute(
                    &format!("{label}-{index}"),
                    revision,
                    &[rule],
                    std::slice::from_ref(gate),
                )?;
                Ok(changes.into_keys().collect())
            };
            let target = probe("target", &decision.target_revision)?;
            ensure!(
                target.is_empty(),
                "{} does not reproduce {}. Please fix the target first",
                gate.name(),
                safe_names(&target, self.scanner).join(", ")
            );
            let approved = probe("approved", &decision.approved_revision)?;
            if !approved.is_empty() {
                hold(
                    decision,
                    "changed",
                    "Found a hand-written change in a generated file",
                    &approved,
                    self.scanner,
                );
                return Ok(false);
            }
        }
        if !programs.is_empty() {
            for (path, file) in self.execute("rebuild", input, &rules, &programs)? {
                if let Some(entry) = file {
                    result.insert(path, entry);
                } else {
                    result.remove(&path);
                }
            }
        }
        Ok(true)
    }

    fn execute(
        &self,
        label: &str,
        revision: &Revision,
        rules: &[&Rule],
        programs: &[Gate],
    ) -> Result<Changes> {
        let directory = self.directory.join(label);
        fs::create_dir(&directory)?;
        let mut changes = Changes::new();
        weekly::rebuild(
            self.turn.store,
            self.turn.document,
            self.trees.root,
            revision,
            self.turn.options.worker,
            (&directory, programs),
            |index, checkout| {
                let rule = rules[index];
                let mut next = Changes::new();
                let mut outside = Vec::new();
                for row in git::status(checkout)?.split_terminator('\0') {
                    let name = row.get(3..).context("invalid status for rebuilt file")?;
                    if !rule.covers(name) && !changes.contains_key(name) {
                        outside.push(name.to_owned());
                        continue;
                    }
                    next.insert(name.to_owned(), output(self.trees.root, checkout, name)?);
                }
                // A later program may neither edit nor undo an earlier output.
                for (name, entry) in &changes {
                    if next.get(name) != Some(entry) {
                        outside.push(name.clone());
                    }
                }
                ensure!(
                    outside.is_empty(),
                    "changed paths outside the rule: {}",
                    safe_names(&outside, self.scanner).join(", ")
                );
                changes = next;
                Ok(())
            },
        )?;
        Ok(changes)
    }
}

fn output(root: &Path, checkout: &Path, name: &str) -> Result<Option<Entry>> {
    let path = Path::new(name);
    worktree::approve_path(path, &[path.to_owned()])?;
    let mut file = checkout.to_owned();
    for component in path {
        file.push(component);
        let meta = match fs::symlink_metadata(&file) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if file == checkout.join(path) {
            ensure!(
                meta.is_file(),
                "rebuilt path must be a regular file: {name}"
            );
            let mode = if meta.permissions().mode() & 0o100 == 0 {
                "100644"
            } else {
                "100755"
            };
            return Ok(Some(Entry::store(root, mode.into(), &fs::read(file)?)?));
        }
        ensure!(meta.is_dir(), "unsafe parent of rebuilt path: {name}");
    }
    bail!("empty rebuilt path")
}
