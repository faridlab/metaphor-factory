//! Each strongly connected group counts once, regardless of traversal order.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::{Finding, Site};

type Graph = BTreeMap<String, BTreeSet<String>>;

fn resolve(path: &str, import: &str, files: &BTreeSet<&str>) -> Option<String> {
    let mut parts: Vec<_> = path.split('/').collect();
    parts.pop();
    for part in import.split('/') {
        match part {
            "." => {}
            ".." => {
                parts.pop()?;
            }
            "" => return None,
            _ => parts.push(part),
        }
    }
    let target = parts.join("/");
    if files.contains(target.as_str()) {
        return Some(target);
    }
    if parts.last()?.contains('.') {
        return None;
    }
    let mut matches = [".ts", ".tsx", "/index.ts", "/index.tsx"]
        .into_iter()
        .map(|suffix| format!("{target}{suffix}"))
        .filter(|file| files.contains(file.as_str()));
    let hit = matches.next()?;
    matches.next().is_none().then_some(hit)
}

fn visit<'a>(
    graph: &'a Graph,
    node: &'a str,
    seen: &mut BTreeSet<&'a str>,
    order: &mut Vec<&'a str>,
    check_time: &impl Fn() -> Result<()>,
) -> Result<()> {
    // A long import chain can exceed the worker thread's call stack.
    let mut stack = vec![(node, false)];
    while let Some((current, finished)) = stack.pop() {
        if finished {
            order.push(current);
        } else if seen.insert(current) {
            check_time()?;
            stack.push((current, true));
            for next in graph.get(current).into_iter().flatten().rev() {
                stack.push((next.as_str(), false));
            }
        }
    }
    Ok(())
}

pub(super) fn groups(
    imports: &BTreeMap<String, Vec<String>>,
    check_time: impl Fn() -> Result<()>,
) -> Result<Vec<Finding>> {
    let files = imports.keys().map(String::as_str).collect();
    let mut forward = Graph::new();
    let mut reverse = Graph::new();
    for (path, paths) in imports {
        check_time()?;
        for import in paths {
            if let Some(target) = resolve(path, import, &files) {
                forward
                    .entry(path.clone())
                    .or_default()
                    .insert(target.clone());
                reverse.entry(target).or_default().insert(path.clone());
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut order = Vec::new();
    for node in forward.keys() {
        visit(&forward, node, &mut seen, &mut order, &check_time)?;
    }
    let mut assigned = BTreeSet::new();
    let mut result = Vec::new();
    for node in order.into_iter().rev() {
        let mut group = Vec::new();
        visit(&reverse, node, &mut assigned, &mut group, &check_time)?;
        if group.len() > 1
            || (group.len() == 1 && forward.get(node).is_some_and(|edges| edges.contains(node)))
        {
            group.sort_unstable();
            let size = group.len();
            result.push(Finding::new(
                group.into_iter().map(Site::file).collect(),
                size,
            ));
        }
    }
    Ok(result)
}
