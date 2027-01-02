//! A copy group is a connected component of the similarity graph.
//! Keep the members and discard each matching edge as soon as it is joined.

use std::collections::BTreeMap;

use anyhow::Result;
use sha2::{Digest, Sha256};

use super::{Copies, Finding, Measurement, Site};
use crate::check_changes::reuse::{self, Function};

pub(super) struct Groups {
    pub found: Vec<Finding>,
    pub singletons: Vec<Site>,
    pub skipped: u64,
}

struct Components {
    parent: Vec<usize>,
    size: Vec<usize>,
}

impl Components {
    fn new(count: usize) -> Self {
        Self {
            parent: (0..count).collect(),
            size: vec![1; count],
        }
    }

    fn root(&mut self, mut i: usize) -> usize {
        while self.parent[i] != i {
            self.parent[i] = self.parent[self.parent[i]];
            i = self.parent[i];
        }
        i
    }

    fn join(&mut self, a: usize, b: usize) {
        let (mut a, mut b) = (self.root(a), self.root(b));
        if a == b {
            return;
        }
        if self.size[a] < self.size[b] {
            std::mem::swap(&mut a, &mut b);
        }
        self.parent[b] = a;
        self.size[a] += self.size[b];
    }
}

pub(super) fn identity(function: &Function) -> Site {
    let mut site = super::scan::location(function);
    site.fingerprint = Some(Sha256::digest(&function.body).into());
    site
}

pub(super) fn groups(
    mut functions: Vec<Function>,
    check_time: impl Fn() -> Result<()>,
) -> Result<Groups> {
    // The index processes candidates in stable length order. Break ties by
    // content so even a saturated lookup is independent of traversal order.
    functions.sort_unstable_by(|a, b| {
        (a.body.len(), a.kind, &a.body).cmp(&(b.body.len(), b.kind, &b.body))
    });
    let mut representatives: Vec<Function> = Vec::new();
    let mut members: Vec<Vec<Site>> = Vec::new();
    for function in functions {
        check_time()?;
        let site = identity(&function);
        if let Some(last) = representatives.last()
            && last.kind == function.kind
            && last.body == function.body
            && let Some(sites) = members.last_mut()
        {
            sites.push(site);
        } else {
            representatives.push(function);
            members.push(vec![site]);
        }
    }

    let mut components = Components::new(members.len());
    let skipped = reuse::indexed_pairs(
        representatives,
        reuse::WINDOW_LIMIT,
        check_time,
        |i, j, _, _, _| {
            components.join(i, j);
            Ok(())
        },
    )?;
    let mut by_root = BTreeMap::<_, Vec<Site>>::new();
    for (i, sites) in members.into_iter().enumerate() {
        by_root.entry(components.root(i)).or_default().extend(sites);
    }
    let mut groups = Vec::new();
    let mut singletons = Vec::new();
    for mut sites in by_root.into_values() {
        let size = sites.len();
        if size == 1 {
            singletons.extend(sites);
        } else {
            sites.sort_unstable();
            groups.push(Finding::new(sites, size));
        }
    }
    groups.sort_unstable_by(|a, b| a.sites.cmp(&b.sites));
    Ok(Groups {
        found: groups,
        singletons,
        skipped,
    })
}

fn consume<K: Ord>(counts: &mut BTreeMap<K, usize>, key: &K) -> bool {
    if let Some(n) = counts.get_mut(key)
        && *n > 0
    {
        *n -= 1;
        return true;
    }
    false
}

// Both scans consume each prior occurrence at most once, including repeated
// names at a single path. Only singletons require an identical body.
pub(super) fn survivors<'a>(
    members: impl Iterator<Item = &'a Site>,
    singletons: impl Iterator<Item = &'a Site>,
    moves: &'a BTreeMap<&str, &'a str>,
) -> impl FnMut(&'a Site) -> bool {
    let mut old = BTreeMap::new();
    for site in members {
        *old.entry((site.path.as_str(), site.function.as_deref()))
            .or_default() += 1;
    }
    // When a first copy appears the unchanged original also enters a group.
    // Count the new member only. A rewritten singleton can itself be new.
    let mut single = BTreeMap::new();
    for site in singletons {
        *single
            .entry((
                site.path.as_str(),
                site.function.as_deref(),
                site.fingerprint,
            ))
            .or_default() += 1;
    }
    move |site: &'a Site| {
        let path = moves.get(site.path.as_str()).copied().unwrap_or(&site.path);
        let name = site.function.as_deref();
        consume(&mut single, &(path, name, site.fingerprint)) || consume(&mut old, &(path, name))
    }
}

pub(super) fn additions(
    base: &Measurement,
    groups: &[Finding],
    moves: &BTreeMap<&str, &str>,
) -> Vec<Finding> {
    let members = base
        .evidence
        .get(&Copies)
        .into_iter()
        .flatten()
        .flat_map(|f| &f.sites);
    let mut survived = survivors(members, base.singletons.iter(), moves);
    let mut additions = Vec::new();
    for group in groups {
        let mut existing = Vec::new();
        let mut new = Vec::new();
        for site in &group.sites {
            if survived(site) {
                if existing.len() < 2 {
                    existing.push(site.clone());
                }
            } else {
                new.push(site);
            }
        }
        for site in new {
            let mut addition = Finding::new(vec![site.clone()], 1);
            addition.existing.clone_from(&existing);
            additions.push(addition);
        }
    }
    additions
}
