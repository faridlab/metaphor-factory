//! Resolve explicit workspace membership without executing Cargo or expanding arbitrary globs.

use std::collections::BTreeSet;

use serde_json::Value;

use super::Discovery;

struct Workspace<'a> {
    prefix: &'a str,
    members: Vec<&'a str>,
    exclude: Vec<&'a str>,
    uncertain: bool,
}

fn patterns<'a>(workspace: &'a Value, key: &str) -> Option<Vec<&'a str>> {
    let Some(value) = workspace.get(key) else {
        return Some(Vec::new());
    };
    value
        .as_array()?
        .iter()
        .map(|item| {
            let pattern = item.as_str()?;
            let path = pattern.strip_suffix("/*").unwrap_or(pattern);
            if pattern == "."
                || path.split('/').all(|part| {
                    !matches!(part, "" | "." | "..")
                        && !part.contains(['*', '?', '[', ']', '{', '}', '\\'])
                })
            {
                Some(pattern)
            } else {
                None
            }
        })
        .collect()
}

fn matches_dir(pattern: &str, dir: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix("/*") {
        dir.rsplit_once('/')
            .is_some_and(|(parent, _)| parent == prefix)
    } else {
        dir == pattern
    }
}

impl Workspace<'_> {
    fn covers(&self, file: &str) -> bool {
        let Some((dir, _)) = file
            .strip_prefix(self.prefix)
            .and_then(|path| path.rsplit_once('/'))
        else {
            return false;
        };
        self.uncertain
            || (self.members.iter().any(|p| matches_dir(p, dir))
                && !self.exclude.iter().any(|p| matches_dir(p, dir)))
    }
}

/// The subcommand, manifest and workspace scope of a check that is as wide as
/// the standard one. A package, target or test filter makes it narrower.
fn full_check(words: &[String]) -> Option<(&str, &str, bool)> {
    let [program, command, args @ ..] = words else {
        return None;
    };
    if program != "cargo" || !matches!(command.as_str(), "check" | "test") {
        return None;
    }
    let mut file = "Cargo.toml";
    let mut workspace = false;
    let mut flags = args.iter().map(String::as_str);
    while let Some(flag) = flags.next() {
        if flag == "--manifest-path" {
            file = flags.next()?;
        } else if let Some(path) = flag.strip_prefix("--manifest-path=") {
            file = path;
        } else if matches!(flag, "--workspace" | "--all") {
            workspace = true;
        } else if !matches!(
            flag,
            "--locked"
                | "--offline"
                | "--frozen"
                | "--release"
                | "--all-targets"
                | "--all-features"
        ) {
            return None;
        }
    }
    Some((command, file.trim_start_matches("./"), workspace))
}

impl Discovery {
    // Wait until every workflow and manifest is known. Tree order need not put
    // a workspace ahead of its members or its more specific CI checks.
    pub(super) fn cargo_gates(&mut self) {
        let ci: BTreeSet<_> = self
            .commands
            .iter()
            .filter_map(|words| full_check(words))
            .map(|(command, file, workspace)| (command.to_owned(), file.to_owned(), workspace))
            .collect();
        let mut manifests = std::mem::take(&mut self.manifests);
        manifests.sort_by_key(|(file, _)| file.matches('/').count());
        let mut workspaces = Vec::<Workspace<'_>>::new();
        for (file, manifest) in &manifests {
            if workspaces.iter().any(|workspace| workspace.covers(file)) {
                continue;
            }
            let key = if manifest["workspace"].is_object() {
                self.kinds.insert("cargo_workspace");
                let mut uncertain = false;
                let mut read = |key| {
                    patterns(&manifest["workspace"], key).unwrap_or_else(|| {
                        self.skip(
                            file,
                            &format!("workspace.{key}"),
                            "Unsupported workspace pattern, skipping descendant crates",
                        );
                        uncertain = true;
                        Vec::new()
                    })
                };
                workspaces.push(Workspace {
                    prefix: file.strip_suffix("Cargo.toml").unwrap_or_default(),
                    members: read("members"),
                    exclude: read("exclude"),
                    uncertain,
                });
                "workspace"
            } else if manifest["package"].is_object() {
                self.kinds.insert("cargo_crate");
                "package"
            } else {
                self.skip(file, "manifest", "No package or workspace table");
                continue;
            };
            for command in ["check", "test"] {
                let covered =
                    |workspace| ci.contains(&(command.to_owned(), file.clone(), workspace));
                if covered(true) || (key == "package" && covered(false)) {
                    continue;
                }
                let mut words = vec!["cargo", command];
                if file != "Cargo.toml" {
                    words.extend(["--manifest-path", file.as_str()]);
                }
                if key == "workspace" {
                    words.push("--workspace");
                }
                self.gate(file, key, &words);
            }
        }
    }
}
