//! Build a reviewable policy from a pinned tree without consulting the working files.

mod cargo;
mod commands;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use super::Policy;
use crate::context::{self, selection};
use crate::gates::Gate;
use crate::git;
use crate::handoff::{GateOutcome, Revision};
use crate::isolation::Worker;
use crate::secret_scan::Scanner;

#[derive(Serialize)]
pub struct Proposal {
    revision: Revision,
    kinds: BTreeSet<&'static str>,
    pub policy: Option<Value>,
    notes: Vec<Value>,
}

#[derive(Default)]
struct Discovery {
    kinds: BTreeSet<&'static str>,
    files: Vec<String>,
    protected: BTreeSet<PathBuf>,
    gates: Vec<Value>,
    commands: BTreeSet<Vec<String>>,
    manifests: Vec<(String, Value)>,
    has_test: bool,
    notes: Vec<Value>,
}

fn workflow(file: &str) -> bool {
    file.strip_prefix(".github/workflows/").is_some_and(|name| {
        !name.contains('/')
            && matches!(
                Path::new(name)
                    .extension()
                    .and_then(std::ffi::OsStr::to_str),
                Some("yml" | "yaml")
            )
    })
}

fn doc(file: &str) -> bool {
    matches!(
        file.rsplit('.').next(),
        Some("md" | "mdx" | "rst" | "txt" | "adoc" | "markdown")
    )
}

fn source_file(file: &str) -> bool {
    let Some((_, ext)) = file.rsplit_once('.') else {
        return false;
    };
    match ext {
        "py" | "swift" | "kt" | "dart" => true,
        "php" | "js" | "ts" | "tsx" | "jsx" | "rs" => !file.contains('/'),
        _ => false,
    }
}

impl Discovery {
    fn skip(&mut self, file: &str, key: &str, reason: &str) {
        self.notes
            .push(json!({"source":{"file":file,"key":key},"verified":false,"reason":format!("{reason}, review manually")}));
    }

    fn gate(&mut self, file: &str, key: &str, words: &[&str]) {
        let name = if matches!(key, "package" | "workspace") {
            format!("{file} cargo {}", words[1])
        } else {
            format!("{file} {key}")
        };
        let gate = json!({"name":name, "baseline":"must_pass",
            "operation":{"kind":"native","program":words[0],"args":&words[1..]}});
        if !self
            .commands
            .insert(words.iter().map(|word| (*word).to_owned()).collect())
        {
            return;
        }
        if !serde_json::from_value::<Gate>(gate.clone()).is_ok_and(|g| g.verify_worker().is_ok()) {
            self.skip(file, key, "This command requires host access");
            return;
        }
        self.has_test |= words.iter().any(|word| {
            matches!(
                word.rsplit('/').next(),
                Some("pytest" | "phpunit" | "jest" | "vitest" | "test" | "unittest")
            ) || word.starts_with("test:")
        });
        self.gates.push(gate);
        self.notes
            .push(json!({"gate":name,"source":{"file":file,"key":key},"verified":false}));
    }

    fn protect<'a>(&mut self, dir: &str, words: impl Iterator<Item = &'a str>) {
        for word in words {
            let path = word.split_once('=').map_or(word, |(_, value)| value);
            if path.contains('/') || path.contains('.') {
                let mut relative = PathBuf::from(dir);
                for part in path.split('/') {
                    match part {
                        "" | "." => {}
                        ".." => {
                            relative.pop();
                        }
                        name => relative.push(name),
                    }
                }
                self.protected.insert(relative);
            }
        }
    }

    fn visit(&mut self, file: &str, text: &str) {
        let name = file.rsplit('/').next().unwrap_or(file);
        // Selection may return just a checked prefix. Never parse a partial command.
        if text.len() >= context::DOCUMENT_LIMIT
            && (workflow(file) || matches!(name, "package.json" | "composer.json" | "Cargo.toml"))
        {
            self.protected.insert(file.into());
            self.skip(file, "file", "Too large to read commands safely");
            return;
        }
        if workflow(file) {
            self.workflow(file, text);
            return;
        }
        if name.contains(".config.")
            || matches!(name, "build.rs" | "setup.py" | "conftest.py")
            || file
                .split('/')
                .any(|part| part.starts_with('.') || matches!(part, "scripts" | "ci" | "tools"))
        {
            self.protected.insert(file.into());
            return;
        }
        match name {
            "package.json" | "composer.json" => self.manifest(file, text, name == "package.json"),
            "Cargo.toml" => match toml::from_str::<Value>(text) {
                Ok(manifest) => self.manifests.push((file.to_owned(), manifest)),
                Err(_) => self.skip(file, "manifest", "Invalid Cargo manifest"),
            },
            "metaphor.yaml" => {
                self.kinds.insert("metaphor");
            }
            "pubspec.yaml" => {
                self.kinds.insert("mobile");
            }
            _ => {
                self.files.push(file.into());
                return;
            }
        }
        self.protected.insert(file.into());
    }

    fn scope(&mut self) -> BTreeSet<String> {
        let mut paths = BTreeSet::new();
        let docs = self.kinds.is_empty()
            && !self.files.is_empty()
            && self.files.iter().all(|file| doc(file) || file == "LICENSE");
        if docs {
            self.kinds.insert("documentation");
        }
        let mut python = false;
        let mut tests = false;
        let mut android = false;
        let mut ios = false;
        for file in &self.files {
            let mut path = PathBuf::new();
            let mut candidate = None;
            for part in file.split('/') {
                path.push(part);
                if path == Path::new(file) {
                    break;
                }
                android |= part == "android";
                ios |= part == "ios";
                tests |= matches!(part, "test" | "tests");
                if (matches!(part, "src" | "lib" | "test" | "tests" | "__tests__")
                    || (part == "app" && !file.contains("android/app/"))
                    || (docs && part == "docs"))
                    && candidate.is_none()
                {
                    candidate = Some(path.clone());
                }
            }
            python |= Path::new(file).extension().is_some_and(|ext| ext == "py")
                && !file.starts_with("tests/")
                && !file.starts_with("test/");
            if self.protected.contains(&path) {
                continue;
            }
            if let Some(dir) = candidate {
                if self
                    .protected
                    .range(dir.clone()..)
                    .next()
                    .is_some_and(|p| p.starts_with(&dir))
                {
                    paths.insert(file.clone());
                } else {
                    paths.insert(dir.to_string_lossy().into_owned());
                }
            } else if (docs && doc(file)) || source_file(file) {
                paths.insert(file.clone());
            }
        }
        if android && ios {
            self.kinds.insert("mobile");
        }
        if python && tests {
            self.kinds.insert("python_cli");
        }
        paths
    }
}

impl Proposal {
    /// Inspect only committed, screened files at the requested repository root.
    ///
    /// # Errors
    /// Returns an error if Git cannot resolve the tree or validation rejects a proposal.
    pub fn read(root: &Path, base: &str) -> Result<Self> {
        ensure!(
            git::text(root, &["rev-parse", "--show-prefix"])?
                .trim()
                .is_empty(),
            "use the repository root for --root"
        );
        let revision = Revision::try_from(context::commit(root, base)?.trim().to_owned())?;
        let mut found = Discovery::default();
        selection::visit_sources(
            root,
            revision.as_str(),
            |_| true,
            |file, text| found.visit(file, text),
        )?;
        found.cargo_gates();
        let paths = found.scope();
        if !found.has_test {
            found
                .notes
                .push(json!({"reason":"No test command identified. Review coverage before use."}));
        }
        let policy = if paths.is_empty() || found.gates.is_empty() {
            if paths.is_empty() {
                found
                    .notes
                    .push(json!({"reason":"No safe write path found."}));
            }
            if found.gates.is_empty() {
                found.notes.push(json!({"reason":"No eligible gate found. Supply a repository check before generating a policy."}));
            }
            None
        } else {
            let value = json!({
                "version":1, "write_paths":paths, "attempts":1, "timeout_seconds":180,
                "gate_isolation":"container", "gates":found.gates,
                "review":{"require_criteria":true,"mode":"context"},
                "context":{"budget_bytes":context::DEFAULT_BUDGET}
            });
            Policy::decode(&serde_json::to_vec_pretty(&value)?)?.verify_worker()?;
            Some(value)
        };
        Ok(Self {
            revision,
            kinds: found.kinds,
            notes: found.notes,
            policy,
        })
    }

    /// Run each proposed gate on a clean copy, without creating a run or invoking a provider.
    ///
    /// # Errors
    /// Returns an error for checkout, validation, runner or worker cleanup failures.
    pub fn check(&mut self, root: &Path, worker: &Worker) -> Result<()> {
        let value = self
            .policy
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No runnable policy"))?;
        let policy = Policy::decode(&serde_json::to_vec(value)?)?;
        policy.verify_worker()?;
        let timeout = Duration::from_secs(policy.document.timeout_seconds);
        let cancel = AtomicBool::new(false);
        for gate in &policy.document.gates {
            let temp = tempfile::tempdir()?;
            let checkout = checkout(root, &self.revision, temp.path())?;
            let result = gate.run_with_worker(
                &checkout,
                &self.revision,
                "baseline",
                timeout,
                &cancel,
                (Some(worker), Scanner::default()),
            );
            worker.finish()?;
            let record = result?;
            let note = self
                .notes
                .iter_mut()
                .find(|n| n["gate"] == gate.name())
                .ok_or_else(|| anyhow::anyhow!("Missing gate source"))?;
            let unavailable = matches!(record.exit_code, Some(125..=127));
            let outcome = if unavailable {
                GateOutcome::Unavailable
            } else {
                record.outcome
            };
            note["verified"] = json!(outcome == GateOutcome::Passed);
            note["outcome"] = json!(outcome);
            note["exit_code"] = json!(record.exit_code);
            note["reason"] = json!(record.diagnostics.and_then(|d| d.failure_reason));
        }
        Ok(())
    }
}

// Keep Git administration outside the worker mount. A private object alternate
// reads the pinned tree without adding worktree records or locks to the source.
fn checkout(root: &Path, revision: &Revision, temp: &Path) -> Result<PathBuf> {
    let objects = git::text(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )?;
    let objects = objects.strip_suffix('\n').unwrap_or(&objects);
    ensure!(
        !objects.contains(['\r', '\n']),
        "Unsupported Git object directory"
    );
    let format = if revision.as_str().len() == 64 {
        "sha256"
    } else {
        "sha1"
    };
    git::output(
        temp,
        &[
            "init",
            "--template=",
            &format!("--object-format={format}"),
            "--separate-git-dir=metadata",
            "work",
        ],
    )?;
    fs::create_dir_all(temp.join("metadata/objects/info"))?;
    fs::write(
        temp.join("metadata/objects/info/alternates"),
        format!("{objects}\n"),
    )?;
    let path = temp.join("work").canonicalize()?;
    git::output(&path, &["checkout", "--detach", revision.as_str()])?;
    Ok(path)
}
