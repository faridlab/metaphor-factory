//! Compare operation bodies, shared path parameters and reachable local references.
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{GateError, Receipt, ResultRow, Revision, Target, digest};
use crate::{
    git,
    handoff::GateOutcome,
    review::{ReportedFinding, Severity},
};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Changes {
    pub(super) added: BTreeSet<String>,
    pub(super) changed: BTreeSet<String>,
    pub(super) removed: BTreeSet<String>,
}

fn blob(root: &Path, revision: &Revision, path: &str) -> Result<Option<Vec<u8>>, GateError> {
    let entry = git::text(
        root,
        &[
            "--no-replace-objects",
            "ls-tree",
            "-l",
            revision.as_str(),
            "--",
            path,
        ],
    )?;
    if entry.is_empty() {
        return Ok(None);
    }
    let mut fields = entry.split_ascii_whitespace();
    if !matches!(fields.next(), Some("100644" | "100755")) || fields.next() != Some("blob") {
        return Err(GateError::MorsePolicy);
    }
    let id = fields.next().ok_or(GateError::MorsePolicy)?;
    if fields
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .is_none_or(|n| n > 1_048_576)
        || fields.next() != Some(path)
    {
        return Err(GateError::MorsePolicy);
    }
    Ok(Some(git::output(
        root,
        &["--no-replace-objects", "cat-file", "blob", id],
    )?))
}

pub(super) fn required(root: &Path, revision: &Revision, path: &str) -> Result<Vec<u8>, GateError> {
    blob(root, revision, path)?.ok_or(GateError::MorsePolicy)
}

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

pub(super) fn operation(op: &str) -> bool {
    op.split_once(' ').is_some_and(|(method, path)| {
        METHODS.iter().any(|m| m.to_ascii_uppercase() == method)
            && path.starts_with('/')
            && !path.starts_with("//")
            && path.len() <= 512
            && path
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"?#\\".contains(&b))
    })
}

// A spec must not create a second destination, even if the installed DIT
// version falls back to its server instead of the selected environment.
pub(super) fn check_servers(bytes: &[u8], socket: SocketAddr) -> Result<(), GateError> {
    let doc: Value = serde_json::from_slice(bytes).map_err(|_| GateError::MorsePolicy)?;
    let origin = format!("http://{socket}");
    let safe = |url: &str| {
        let path = url.strip_prefix(&origin).unwrap_or(url);
        (url == origin || path.starts_with('/'))
            && !path.starts_with("//")
            && !path.contains(['\\', '{', '}'])
    };
    let check = |node: &Value| -> Result<(), GateError> {
        if let Some(servers) = node.get("servers") {
            for entry in servers.as_array().ok_or(GateError::MorsePolicy)? {
                if !entry["url"].as_str().is_some_and(safe) {
                    return Err(GateError::MorsePolicy);
                }
            }
        }
        Ok(())
    };
    check(&doc)?;
    for item in doc["paths"]
        .as_object()
        .ok_or(GateError::MorsePolicy)?
        .values()
    {
        check(item)?;
        for method in METHODS {
            check(&item[method])?;
        }
    }
    Ok(())
}

// Keep a set per operation so recursive schemas terminate.
fn references<'a>(
    doc: &'a Value,
    value: &'a Value,
) -> Result<BTreeMap<&'a str, &'a Value>, GateError> {
    let mut seen = BTreeMap::new();
    let mut pending = vec![value];
    while let Some(node) = pending.pop() {
        match node {
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref") {
                    let path = reference
                        .as_str()
                        .and_then(|s| s.strip_prefix('#'))
                        .filter(|s| s.starts_with('/'))
                        .ok_or(GateError::MorsePolicy)?;
                    if let std::collections::btree_map::Entry::Vacant(entry) = seen.entry(path) {
                        let target = doc.pointer(path).ok_or(GateError::MorsePolicy)?;
                        entry.insert(target);
                        pending.push(target);
                    }
                }
                pending.extend(map.values());
            }
            Value::Array(values) => pending.extend(values),
            _ => {}
        }
    }
    Ok(seen)
}

fn operations(bytes: &[u8]) -> Result<BTreeMap<String, String>, GateError> {
    let doc: Value = serde_json::from_slice(bytes).map_err(|_| GateError::MorsePolicy)?;
    if doc["openapi"].as_str().is_none_or(|s| !s.starts_with("3.")) {
        return Err(GateError::MorsePolicy);
    }
    let mut operations = BTreeMap::new();
    for (path, item) in doc["paths"].as_object().ok_or(GateError::MorsePolicy)? {
        if path.starts_with("x-") {
            continue;
        }
        if !item.is_object() || item.get("$ref").is_some() {
            return Err(GateError::MorsePolicy);
        }
        for method in METHODS {
            let Some(body) = item.get(method) else {
                continue;
            };
            let name = format!("{} {path}", method.to_ascii_uppercase());
            if !operation(&name) || !body.is_object() {
                return Err(GateError::MorsePolicy);
            }
            let parts = json!([
                body,
                item["parameters"],
                item["servers"],
                doc["servers"],
                doc["security"]
            ]);
            let links = references(&doc, &parts)?;
            operations.insert(name, digest(&serde_json::to_vec(&(&parts, links))?));
        }
    }
    Ok(operations)
}

fn compare(base: Option<&[u8]>, tested: &[u8]) -> Result<Changes, GateError> {
    let before = base.map(operations).transpose()?.unwrap_or_default();
    let after = operations(tested)?;
    let mut changes = Changes::default();
    for (name, hash) in &after {
        match before.get(name) {
            None => {
                changes.added.insert(name.clone());
            }
            Some(old) if old != hash => {
                changes.changed.insert(name.clone());
            }
            Some(_) => {}
        }
    }
    changes
        .removed
        .extend(before.into_keys().filter(|key| !after.contains_key(key)));
    Ok(changes)
}

fn finding(summary: String) -> ReportedFinding {
    ReportedFinding {
        severity: Severity::Major,
        category: "api_contract".into(),
        file: None,
        line: None,
        summary,
        failure_scenario: "The flow can pass without checking the original public contract.".into(),
        suggested_fix: "Review the scenario assertions and cover the affected operation.".into(),
    }
}

impl Receipt {
    pub(super) fn inspect(
        &mut self,
        root: &Path,
        base: &Revision,
        target: &Target,
        selected: &[String],
    ) -> Result<(), GateError> {
        let spec = required(root, &self.revision, &target.specification)?;
        self.specification_sha256 = digest(&spec);
        let prior = blob(root, base, &target.specification)?;
        self.changes = compare(prior.as_deref(), &spec)?;
        let mut covered = BTreeSet::new();
        for name in selected {
            let scenario = &target.scenarios[name];
            let content = required(root, &self.revision, &scenario.file)?;
            if blob(root, base, &scenario.file)?.as_ref() != Some(&content) {
                self.findings.push(finding(format!(
                    "Morse scenario changed in this revision: {name}"
                )));
            }
            covered.extend(scenario.operations.iter().map(String::as_str));
            self.scenarios.push(ResultRow {
                name: name.clone(),
                sha256: digest(&content),
                affected: scenario
                    .operations
                    .iter()
                    .filter(|op| {
                        self.changes.changed.contains(*op)
                            || self.changes.added.contains(*op)
                            || self.changes.removed.contains(*op)
                    })
                    .cloned()
                    .collect(),
                outcome: GateOutcome::Unavailable,
                exit_code: None,
            });
        }
        for endpoint in self.changes.added.iter().chain(&self.changes.changed) {
            if !covered.contains(endpoint.as_str()) {
                self.findings.push(finding(format!(
                    "No configured Morse scenario for {endpoint}"
                )));
            }
        }
        Ok(())
    }
}

#[test]
fn local_reference_changes_affect_only_consumers() -> anyhow::Result<()> {
    let mut doc = json!({"openapi":"3.0.3","paths":{"/a":{"get":{"responses":{"200":{"$ref":"#/components/responses/item"}}}},"/b":{"post":{}}},"components":{"responses":{"item":{"description":"first"}}}});
    let base = serde_json::to_vec(&doc)?;
    doc["components"]["responses"]["item"]["description"] = json!("second");
    let diff = compare(Some(&base), &serde_json::to_vec(&doc)?)?;
    assert_eq!(diff.changed, BTreeSet::from(["GET /a".to_owned()]));
    Ok(())
}
