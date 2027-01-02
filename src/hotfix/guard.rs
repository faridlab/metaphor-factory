//! Compare the complete trees, including metadata that a path list would lose.
use super::{
    Context, Deserialize, Path, PathBuf, Result, Serialize, Value, ensure, git, json, release,
};
use crate::workflow::{affected, routing::scope::sensitive};

#[derive(Deserialize, Serialize)]
pub(super) struct Version {
    pub file: String,
    pub pointer: String,
    pub toml: bool,
}

impl Version {
    pub fn new(settings: &release::Settings) -> Result<Self> {
        let (pointer, toml) = match (&settings.toml_key, &settings.json_pointer) {
            (Some(key), None) => (format!("/{}", key.replace('.', "/")), true),
            (None, Some(pointer)) => (pointer.clone(), false),
            _ => anyhow::bail!("configure one version_file key"),
        };
        let file = Path::new(&settings.version_file);
        crate::worktree::approve_path(file, &[file.to_owned()])?;
        ensure!(!settings.version_file.contains(':'), "invalid version_file");
        Ok(Self {
            file: settings.version_file.clone(),
            pointer,
            toml,
        })
    }

    pub fn parse(&self, text: &str) -> Result<Value> {
        if self.toml {
            Ok(toml::from_str(text)?)
        } else {
            Ok(serde_json::from_str(text)?)
        }
    }

    fn package<'a>(&self, doc: &'a Value) -> Option<&'a str> {
        let (parent, _) = self.pointer.rsplit_once('/')?;
        doc.pointer(parent)?.get("name")?.as_str()
    }

    fn update_lock(
        &self,
        doc: &Value,
        file: &str,
        old: &str,
        from: &str,
        to: &str,
    ) -> Option<Value> {
        let name = self.package(doc)?;
        let mut parsed: Value = if file == "Cargo.lock" {
            toml::from_str(old).ok()?
        } else {
            serde_json::from_str(old).ok()?
        };
        let entry = if file == "Cargo.lock" {
            let mut matching = parsed["package"]
                .as_array_mut()?
                .iter_mut()
                .filter(|p| p["name"] == name && p["version"] == from && p.get("source").is_none());
            let project = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            project
        } else {
            if parsed["name"] != name {
                return None;
            }
            if matches!(parsed["lockfileVersion"].as_u64(), Some(2 | 3)) {
                if parsed["version"] != from {
                    return None;
                }
                parsed["version"] = json!(to);
                let project = parsed.pointer_mut("/packages/")?;
                if project["name"] != name {
                    return None;
                }
                project
            } else if parsed.get("packages").is_some() {
                return None;
            } else {
                &mut parsed
            }
        };
        if entry["version"] != from {
            return None;
        }
        entry["version"] = json!(to);
        Some(parsed)
    }

    pub fn accepts(
        &self,
        doc: &Value,
        file: &str,
        old: &str,
        new: &str,
        from: &str,
        to: &str,
    ) -> bool {
        if doc.pointer(&self.pointer) != Some(&json!(from)) {
            return false;
        }
        let (expected, actual) = if file == self.file {
            let mut expected = doc.clone();
            let Some(field) = expected.pointer_mut(&self.pointer) else {
                return false;
            };
            *field = json!(to);
            (Some(expected), self.parse(new).ok())
        } else {
            (
                self.update_lock(doc, file, old, from, to),
                if file == "Cargo.lock" {
                    toml::from_str(new).ok()
                } else {
                    serde_json::from_str(new).ok()
                },
            )
        };
        let edits = if matches!(file, "package-lock.json" | "npm-shrinkwrap.json")
            && expected
                .as_ref()
                .is_some_and(|v| v.get("packages").is_some())
        {
            2
        } else {
            1
        };
        expected.is_some() && actual == expected && exact_edits(old, new, from, to, edits)
    }
}

fn exact_edits(old: &str, new: &str, from: &str, to: &str, expected: u32) -> bool {
    let mut lines = new.split_inclusive('\n');
    let mut changed = 0;
    for original in old.split_inclusive('\n') {
        let Some(line) = lines.next() else {
            return false;
        };
        if original != line {
            if !original.match_indices(from).any(|(index, _)| {
                line.strip_prefix(&original[..index])
                    .and_then(|s| s.strip_prefix(to))
                    == Some(&original[index + from.len()..])
            }) {
                return false;
            }
            changed += 1;
        }
    }
    changed == expected && lines.next().is_none()
}

pub(super) struct Rules {
    tests: Vec<PathBuf>,
    sensitive: Vec<PathBuf>,
    migrations: Vec<PathBuf>,
    pub lines: u64,
    pub files: u64,
}

fn paths(value: &Value) -> Result<Vec<PathBuf>> {
    Ok(if value.is_null() {
        Vec::new()
    } else {
        serde_json::from_value(value.clone())?
    })
}

impl Rules {
    pub fn read(doc: &Value, branch: &str) -> Result<Self> {
        let tests = paths(&doc["bugfix"]["test_paths"])?;
        ensure!(
            !tests.is_empty() && doc["bugfix"]["gate"].is_string(),
            "bugfix.test_paths and bugfix.gate must prove a failing test first"
        );
        ensure!(doc["selection"] == "affected", "selection must be affected");
        let limit = &doc["change_size"]["limit"];
        let lines = limit["lines"]
            .as_u64()
            .filter(|n| (1..=200).contains(n))
            .context("change_size.limit.lines must be 1 to 200")?;
        let files = limit["files"]
            .as_u64()
            .filter(|n| (1..=10).contains(n))
            .context("change_size.limit.files must be 1 to 10")?;
        ensure!(
            doc["dependency_review"].is_object(),
            "dependency_review is required"
        );
        for profile in [
            doc,
            &doc["routing"]["economy"],
            &doc["routing"]["balanced"],
            &doc["routing"]["quality"],
        ] {
            ensure!(
                profile["providers"]["allow_same_adapter"] != true,
                "providers.allow_same_adapter must be false in every profile"
            );
        }
        let write = paths(&doc["write_paths"])?;
        ensure!(
            !write.is_empty()
                && write
                    .iter()
                    .all(|p| p != Path::new(".") && !p.as_os_str().is_empty()),
            "write_paths must be narrower than the repository"
        );
        ensure!(
            doc["integration"]["target"] == branch,
            "integration.target must be the release branch"
        );
        ensure!(
            doc["review"]["require_criteria"] != true,
            "review.require_criteria would import untrusted ticket text"
        );
        Ok(Self {
            tests,
            sensitive: paths(&doc["routing"]["sensitive_paths"])?,
            migrations: paths(&doc["migrations"]["paths"])?,
            lines,
            files,
        })
    }

    fn protected(&self, path: &Path) -> bool {
        sensitive(path, &self.sensitive)
            || self.migrations.iter().any(|p| path.starts_with(p))
            || path.iter().any(|part| {
                matches!(
                    part.to_string_lossy().to_ascii_lowercase().as_str(),
                    ".github"
                        | ".gitlab"
                        | ".circleci"
                        | ".buildkite"
                        | ".devcontainer"
                        | "ci"
                        | "docker"
                        | "containers"
                        | "jenkinsfile"
                )
            })
            || path.file_name().is_none_or(|part| {
                let name = part.to_string_lossy().to_ascii_lowercase();
                name == ".sql"
                    || path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
                    || name.contains("containerfile")
                    || name.contains("dockerfile")
                    || name.ends_with(".dockerignore")
                    || name.ends_with(".gemspec")
                    || name.ends_with(".csproj")
                    || name.ends_with(".fsproj")
                    || name.ends_with(".vbproj")
                    || name.ends_with(".podspec")
                    || name.starts_with("jenkinsfile.")
                    || name.starts_with("docker-compose.")
                    || matches!(
                        name.as_str(),
                        "pipfile"
                            | "podfile"
                            | "mix.exs"
                            | "package.swift"
                            | "package.resolved"
                            | "gopkg.lock"
                            | "cartfile"
                            | "cartfile.resolved"
                            | "build.sbt"
                            | "go.work.sum"
                            | "bun.lockb"
                            | "deps.edn"
                            | "jenkinsfile"
                            | "vagrantfile"
                    )
            })
    }

    pub fn allowed(&self, name: &str, old: &str, new: &str, status: &str) -> bool {
        let path = Path::new(name);
        !self.protected(path)
            && !affected::global(path)
            && match status {
                "M" => old == new && matches!(new, "100644" | "100755"),
                "A" => {
                    old == "000000"
                        && new == "100644"
                        && self.tests.iter().any(|p| path.starts_with(p))
                }
                _ => false,
            }
    }

    pub fn within(&self, lines: u64, files: u64) -> bool {
        lines <= self.lines && files <= self.files
    }
}

fn blob(root: &Path, tree: &str, file: &str) -> Result<String> {
    let spec = format!("{tree}:{file}");
    ensure!(
        git::text(root, &["cat-file", "-s", &spec])?
            .trim()
            .parse::<u64>()?
            <= 16 * 1024 * 1024,
        "version input too large"
    );
    Ok(String::from_utf8(git::output(
        root,
        &["cat-file", "blob", &spec],
    )?)?)
}

impl super::Fix {
    pub fn guard(&self, root: &Path, head: &str) -> Result<()> {
        let rules = self.rules()?;
        let version = &self.settings.version;
        let old = blob(root, &self.base, &version.file)?;
        let doc = version.parse(&old)?;
        let diff = |format: &str| {
            git::text(
                root,
                &[
                    "diff",
                    format,
                    "--diff-algorithm=myers",
                    "--no-indent-heuristic",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--ignore-submodules=none",
                    "-z",
                    &self.base,
                    head,
                    "--",
                ],
            )
        };
        let raw = diff("--raw")?;
        let totals = diff("--numstat")?;
        let mut counts = totals.split_terminator('\0');
        let mut entries = raw.split_terminator('\0');
        let (mut files, mut lines) = (0, 0_u64);
        let mut bumped = false;
        while let Some(meta) = entries.next() {
            let path = entries.next().context("missing diff path")?;
            let fields: Vec<_> = meta.trim_start_matches(':').split_whitespace().collect();
            let [before, after, _, _, status] = fields.as_slice() else {
                anyhow::bail!("invalid raw diff");
            };
            let mut columns = counts.next().context("missing numstat")?.splitn(3, '\t');
            let mut number = || {
                columns
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(u64::MAX)
            };
            lines = lines.saturating_add(number()).saturating_add(number());
            files += 1;
            ensure!(
                columns.next() == Some(path) && rules.within(lines, files),
                "{path}"
            );
            if path == version.file
                || matches!(
                    path,
                    "Cargo.lock" | "package-lock.json" | "npm-shrinkwrap.json"
                )
            {
                ensure!(
                    *status == "M"
                        && before == after
                        && matches!(*after, "100644" | "100755")
                        && !rules.protected(Path::new(path)),
                    "{path}"
                );
                let original = blob(root, &self.base, path)?;
                let changed = blob(root, head, path)?;
                ensure!(
                    version.accepts(&doc, path, &original, &changed, &self.running, &self.patch),
                    "{path}"
                );
                bumped |= path == version.file;
            } else {
                ensure!(rules.allowed(path, before, after, status), "{path}");
            }
        }
        ensure!(counts.next().is_none(), "{}", version.file);
        ensure!(
            bumped,
            MissingVersion(self.patch.clone(), version.file.clone())
        );
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("The version was not raised to {0} in {1}.")]
pub(super) struct MissingVersion(String, String);
