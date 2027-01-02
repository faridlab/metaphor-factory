//! Runner-owned gate selection on the final Git diff of each candidate.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Changes, Gate, GateError, Policy, PolicyDocument, Round, WorkflowError, verify_revision,
};
use crate::gates::{GateFailure, Operation};

pub(super) mod chaos;
mod failure;
pub(super) use failure::failures;
mod reuse;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Affected,
    Full,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Probe {
    program: String,
    args: Vec<String>,
}

impl Probe {
    fn valid(&self) -> bool {
        Path::new(&self.program).is_absolute()
            && !self.program.contains('\0')
            && self.args.iter().all(|arg| !arg.contains('\0'))
    }

    fn gate(&self) -> Gate {
        Gate::auxiliary("gate probe", &self.program, &self.args)
    }

    fn output(&self, round: &Round<'_>, stdin: Vec<u8>) -> Result<Option<Vec<u8>>, WorkflowError> {
        let input = round.input;
        let root = round.checkout.path();
        let gate = self.gate();
        round.check_owner()?;
        if input.worker.is_some() {
            if gate.verify_worker().is_err() {
                return Ok(None);
            }
            crate::isolation::verify_gate_mount(
                input.state_dir,
                &round.store.path,
                input.run,
                root,
            )
            .map_err(GateError::from)?;
        } else if Path::new(&self.program)
            .canonicalize()
            .is_ok_and(|p| p.starts_with(root))
        {
            return Ok(None);
        }
        let version = stdin.is_empty();
        let result = gate.run_probe(
            root,
            stdin,
            input.worker,
            Duration::from_secs(input.policy.document.timeout_seconds.min(30)),
            round.cancel,
        )?;
        if result.failure == Some(GateFailure::Cancelled) {
            return Err(WorkflowError::Cancelled);
        }
        Ok((result.failure.is_none()
            && result.code == Some(0)
            && (!version || result.stderr.complete().is_empty())
            && !result.stdout.complete().trim_ascii().is_empty())
        .then(|| result.stdout.complete().to_vec()))
    }
}

impl Policy {
    /// Force fresh verification, including after an interruption.
    pub fn force_full(&mut self) {
        self.document.selection = Some(Mode::Full);
    }
}

impl PolicyDocument {
    pub(super) fn probes(&self) -> impl Iterator<Item = Gate> + '_ {
        self.graph
            .iter()
            .chain(self.gates.iter().flat_map(|gate| &gate.reuse))
            .map(Probe::gate)
    }

    pub(super) fn selecting(&self) -> bool {
        !self.chaos.is_empty()
            || self.selection.is_some()
            || self.repeat_failed
            || self.graph.is_some()
            || !self.gate_dependencies.is_empty()
            || self.gates.iter().any(|gate| !gate.inputs.is_empty())
    }

    pub(super) fn selection_plan(&self) -> BTreeMap<&'static str, Value> {
        if !self.selecting() {
            return BTreeMap::new();
        }
        let inputs: BTreeMap<_, _> = self
            .gates
            .iter()
            .filter(|g| !g.inputs.is_empty())
            .map(|g| (g.name(), &g.inputs))
            .collect();
        let reusable: Vec<_> = self
            .gates
            .iter()
            .filter(|g| !g.reuse.is_empty())
            .map(Gate::name)
            .collect();
        let mut plan = BTreeMap::from([
            ("mode", json!(self.selection.unwrap_or(Mode::Affected))),
            ("inputs", json!(inputs)),
            ("dependencies", json!(self.gate_dependencies)),
            ("graph", json!(self.graph.is_some())),
            ("reuse", json!(reusable)),
            ("repeat_failed", json!(self.repeat_failed)),
        ]);
        if !self.chaos.is_empty() {
            plan.insert("chaos", json!(self.chaos));
        }
        plan
    }

    pub(super) fn validate_selection(&self) -> Result<(), WorkflowError> {
        let known = |name: &str| self.gates.iter().any(|g| g.name() == name);
        if self.chaos.iter().any(|rule| !rule.valid())
            || self.graph.as_ref().is_some_and(|command| !command.valid())
            || self.gate_dependencies.iter().any(|(name, deps)| {
                !known(name) || deps.iter().any(|dep| dep == name || !known(dep))
            })
            || self.gates.iter().any(|gate| {
                gate.inputs.iter().any(|p| !literal(p))
                    || (!gate.reuse.is_empty()
                        && (!selectable(gate) || gate.reuse.iter().any(|tool| !tool.valid())))
            })
        {
            return Err(WorkflowError::Policy);
        }
        Ok(())
    }
}

fn literal(path: &Path) -> bool {
    path.to_str().is_some_and(|s| {
        !s.chars().any(char::is_control)
            && !s.contains(['\\', '*', '?', '[', ']'])
            && s.strip_suffix('/')
                .unwrap_or(s)
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".." | ".git"))
    })
}

fn selectable(gate: &Gate) -> bool {
    gate.baseline.is_none()
        && matches!(gate.operation, Operation::Native { .. })
        && !gate.inputs.is_empty()
}

pub(crate) fn global(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    path.starts_with(".github/workflows")
        || path.starts_with(".cargo")
        || name.starts_with("lock.")
        || name.contains("-lock.")
        || name.contains(".lock.")
        || name.ends_with("lockfile")
        || name.contains("toolchain")
        || name.contains("config")
        || name.starts_with("build.")
        || name.starts_with("makefile")
        || name.starts_with("dockerfile")
        || name.starts_with("requirements")
        || matches!(
            name.as_str(),
            "justfile"
                | "rakefile"
                | "gemfile"
                | "go.mod"
                | "go.sum"
                | "go.work"
                | "gradlew"
                | "cmakelists.txt"
                | "conftest.py"
                | "setup.py"
                | "test.sh"
                | "test"
                | "build"
                | ".tool-versions"
                | ".nvmrc"
                | ".python-version"
                | ".rust-version"
                | ".node-version"
                | "meson.build"
                | "workspace"
                | "justfile.local"
                | "test.bash"
                | "test.py"
                | "build.gradle.kts"
                | "settings.gradle.kts"
                | ".gitmodules"
                | ".gitattributes"
                | ".npmrc"
                | "phpunit.xml.dist"
        )
        || matches!(
            name.rsplit('.').next(),
            Some(
                "json"
                    | "jsonc"
                    | "toml"
                    | "yaml"
                    | "yml"
                    | "xml"
                    | "ini"
                    | "cfg"
                    | "neon"
                    | "gradle"
                    | "properties"
                    | "mk"
                    | "lock"
                    | "lockb"
            )
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Graph {
    complete: bool,
    entries: Vec<Users>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Users {
    file: PathBuf,
    users: Vec<PathBuf>,
}

impl Graph {
    fn files(self, changed: &[PathBuf], root: &Path) -> Option<Vec<PathBuf>> {
        let mut pending: BTreeSet<_> = changed.iter().cloned().collect();
        let mut files = pending.clone();
        if !self.complete || self.entries.len() != pending.len() {
            return None;
        }
        for entry in self.entries {
            if !pending.remove(&entry.file) {
                return None;
            }
            for user in entry.users {
                if !literal(&user) || !root.join(&user).is_file() {
                    return None;
                }
                files.insert(user);
            }
        }
        pending.is_empty().then(|| files.into_iter().collect())
    }
}

#[derive(Default)]
pub(super) struct Selection {
    files: Vec<PathBuf>,
    required: BTreeSet<String>,
    tree: Option<String>,
}

impl Round<'_> {
    pub(super) fn select_gates(&self, changes: &Changes) -> Result<Selection, WorkflowError> {
        let policy = &self.input.policy.document;
        policy.check_chaos(&changes.files, None)?;
        if policy.selecting() {
            self.check_prior_failure(&changes.tested)?;
        }
        let Some(command) = &policy.graph else {
            return Ok(Selection::default());
        };
        if policy.selection == Some(Mode::Full)
            || !policy.gates.iter().any(selectable)
            || changes.files.is_empty()
            || changes.files.iter().any(|p| !literal(p) || global(p))
        {
            return Ok(Selection::default());
        }
        let root = self.checkout.path();
        verify_revision(root, &changes.tested)?;
        let bytes = command.output(self, serde_json::to_vec(&changes.files)?)?;
        verify_revision(root, &changes.tested)?;
        let Some(files) = bytes
            .and_then(|b| serde_json::from_slice::<Graph>(&b).ok())
            .and_then(|graph| graph.files(&changes.files, root))
        else {
            return Ok(Selection::default());
        };
        let mut required = BTreeSet::new();
        for path in &files {
            let mut claimed = false;
            for gate in &policy.gates {
                if gate.inputs.iter().any(|input| path.starts_with(input)) {
                    claimed = true;
                    required.insert(gate.name().to_owned());
                }
            }
            if !claimed
                || self
                    .input
                    .scanner()
                    .check("graph path", &path.to_string_lossy())
                    .is_err()
            {
                return Ok(Selection::default());
            }
        }
        // Take one edge from the changed modules, never a transitive closure.
        let direct: Vec<_> = policy
            .gates
            .iter()
            .filter(|gate| {
                changes
                    .files
                    .iter()
                    .any(|file| gate.inputs.iter().any(|p| file.starts_with(p)))
            })
            .map(Gate::name)
            .collect();
        for (name, deps) in &policy.gate_dependencies {
            if deps.iter().any(|dep| direct.contains(&dep.as_str())) {
                required.insert(name.clone());
            }
        }
        let tree = policy
            .gates
            .iter()
            .any(|g| !g.reuse.is_empty())
            .then(|| {
                crate::git::text(
                    root,
                    &[
                        "--no-replace-objects",
                        "ls-tree",
                        "-rz",
                        changes.tested.as_str(),
                    ],
                )
                .ok()
            })
            .flatten();
        Ok(Selection {
            files,
            required,
            tree,
        })
    }
}
