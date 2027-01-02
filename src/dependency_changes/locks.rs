//! Keep the complete document after validating it with the dependency reader.
//! The review summary alone omits fields such as Cargo's dependency lists.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use serde_json::Value;

use super::{Snapshot, decode, identify, readers};

#[cfg(test)]
#[path = "locks_tests.rs"]
mod tests;

pub(crate) fn supported(name: &str) -> bool {
    identify(name).is_some_and(|ecosystem| ecosystem.files()[0] != name)
}

#[derive(Default)]
pub(crate) struct Lock {
    facts: BTreeSet<Fact>,
    snapshot: Snapshot,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Fact {
    package: Option<String>,
    path: Vec<String>,
    value: String,
}

impl Lock {
    pub(crate) fn parse(name: &str, bytes: &[u8]) -> Option<Self> {
        let value = decode(name, bytes)?;
        let snapshot = readers::parse(name, &value)?;
        for entries in snapshot.packages.values() {
            let mut seen = BTreeSet::new();
            for entry in entries {
                if !seen.insert((&entry.version, &entry.source)) {
                    return None;
                }
            }
        }
        let mut lock = Self {
            snapshot,
            ..Self::default()
        };
        for (section, contents) in value.as_object()? {
            let mut path = vec![section.clone()];
            match (name, section.as_str()) {
                ("composer.lock", "content-hash") => {}
                ("Cargo.lock", "package") | ("composer.lock", "packages" | "packages-dev") => {
                    lock.insert(None, &path, "array");
                    for entry in contents.as_array()? {
                        let package = entry["name"].as_str()?;
                        path.push(
                            serde_json::json!([
                                package,
                                entry["version"],
                                entry["source"],
                                entry["dist"]["url"]
                            ])
                            .to_string(),
                        );
                        lock.flatten(Some(package), &mut path, entry);
                        path.pop();
                    }
                }
                ("pnpm-lock.yaml", "snapshots") => {
                    lock.insert(None, &path, "object");
                    for (key, entry) in contents.as_object()? {
                        let package = key
                            .split('(')
                            .next()?
                            .rsplit_once('@')
                            .map(|(name, _)| name);
                        path.push(key.clone());
                        lock.flatten(package, &mut path, entry);
                        path.pop();
                    }
                }
                ("package-lock.json" | "npm-shrinkwrap.json" | "pnpm-lock.yaml", "packages") => {
                    lock.insert(None, &path, "object");
                    for (key, entry) in contents.as_object()? {
                        let package = if name == "pnpm-lock.yaml" {
                            key.rsplit_once('@')?.0
                        } else {
                            entry["name"].as_str().unwrap_or_else(|| {
                                key.rsplit_once("node_modules/")
                                    .map_or(key.as_str(), |(_, n)| n)
                            })
                        };
                        path.push(
                            serde_json::json!([
                                key,
                                entry["version"],
                                entry["resolved"],
                                entry["resolution"]["tarball"],
                                entry["resolution"]["directory"],
                                entry["resolution"]["repo"],
                                entry["resolution"]["registry"]
                            ])
                            .to_string(),
                        );
                        lock.flatten(Some(package), &mut path, entry);
                        path.pop();
                    }
                }
                _ => lock.flatten(None, &mut path, contents),
            }
        }
        Some(lock)
    }

    fn insert(&mut self, package: Option<&str>, path: &[String], value: &str) {
        self.facts.insert(Fact {
            package: package.map(str::to_owned),
            path: path.to_vec(),
            value: value.to_owned(),
        });
    }

    fn flatten(&mut self, package: Option<&str>, path: &mut Vec<String>, value: &Value) {
        match value {
            Value::Object(map) => {
                self.insert(package, path, "object");
                for (key, child) in map {
                    path.push(key.clone());
                    self.flatten(package, path, child);
                    path.pop();
                }
            }
            Value::Array(list) => {
                self.insert(package, path, "array");
                let mut counts = BTreeMap::new();
                for item in list {
                    let text = item.to_string();
                    let count = counts.entry(text.clone()).or_insert(0u32);
                    *count += 1;
                    self.insert(package, path, &format!("{count}:{text}"));
                }
            }
            _ => self.insert(package, path, &value.to_string()),
        }
    }

    fn versions(&self, name: &str) -> String {
        self.snapshot.packages.get(name).map_or_else(
            || "absent".to_owned(),
            |packages| {
                packages
                    .iter()
                    .map(|p| p.version.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            },
        )
    }

    pub(crate) fn differences(&self, approved: &Self, target: &Self, result: &Self) -> Vec<String> {
        let mut differences = BTreeSet::new();
        for (before, after, old, new) in [
            (self, approved, target, result),
            (approved, self, result, target),
        ] {
            let expected: BTreeSet<_> = after.facts.difference(&before.facts).collect();
            let actual: BTreeSet<_> = new.facts.difference(&old.facts).collect();
            for fact in expected.symmetric_difference(&actual) {
                if let Some(name) = fact.package.as_deref().filter(|s| !s.is_empty()) {
                    let from = target.versions(name);
                    let to = result.versions(name);
                    let wanted = approved.versions(name);
                    differences.insert(if self.versions(name) == wanted && from != to {
                        format!("{name} {from} -> {to}")
                    } else {
                        format!("{name} {wanted} (approved) {to} (rebuilt)")
                    });
                } else {
                    differences.insert(format!("section {}", fact.path[0]));
                }
            }
        }
        differences.into_iter().collect()
    }

    pub(crate) fn arguments(&self, approved: &Self) -> Result<Vec<String>> {
        fn safe(word: &str) -> bool {
            word.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && word
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        }
        let changed: BTreeSet<_> = self
            .facts
            .symmetric_difference(&approved.facts)
            .filter_map(|fact| fact.package.as_ref())
            .collect();
        let after = &approved.snapshot.packages;
        let mut args = Vec::new();
        for name in changed {
            ensure!(
                name.split_once('/')
                    .is_some_and(|(vendor, project)| safe(vendor) && safe(project)),
                "unsafe Composer package name"
            );
            if let Some(packages) = after.get(name) {
                for package in packages {
                    ensure!(safe(&package.version), "unsafe Composer package version");
                    args.push(format!("{name}:{}", package.version));
                }
            } else {
                args.push(name.clone());
            }
        }
        args.sort();
        if args.is_empty() {
            args.push("--lock".into());
        }
        Ok(args)
    }
}
