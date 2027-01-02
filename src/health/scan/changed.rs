//! Only a function in a changed file can be a new copy. One matching
//! neighbour establishes membership in a copy group.

use std::cell::OnceCell;
use std::collections::BTreeMap;

use anyhow::Result;

use super::{Blob, History, Scan, Sources, Tree, location, prefix, references};
use crate::check_changes::reuse::{self, Function};
use crate::health::{
    Copies, Cycles, Evidence, Finding, FrequentFiles, Site, additions, copies, cycles,
};

#[derive(Clone, Copy)]
enum Destination {
    Base,
    Result,
    Both,
}

struct Side {
    history: History,
    sources: Sources,
    queries: Vec<Query>,
}

// The parity of each group of windows. Every differing bit needs at least one
// unmatched window, so most unrelated pairs are ruled out without merging.
struct Windows {
    grams: Vec<u32>,
    parity: u128,
}

impl Windows {
    fn new(function: &Function) -> Self {
        let grams = function.grams();
        let parity = grams.iter().fold(0, |bits, gram| {
            bits ^ (1_u128 << (gram.wrapping_mul(0x9e37_79b9) >> 25))
        });
        Self { grams, parity }
    }

    fn similar(&self, other: &Self) -> bool {
        let total = self.grams.len() + other.grams.len();
        let different = (self.parity ^ other.parity).count_ones() as usize;
        100 * different <= (100 - reuse::SIMILAR) * total
            && reuse::similarity(&self.grams, &other.grams) >= reuse::SIMILAR
    }
}

struct Query {
    function: Function,
    windows: OnceCell<Windows>,
    site: Site,
    matched: bool,
    existing: Vec<Site>,
}

impl Query {
    fn new(function: Function) -> Self {
        Self {
            windows: OnceCell::new(),
            site: copies::identity(&function),
            function,
            matched: false,
            existing: Vec::new(),
        }
    }

    fn matches(&self, other: &Function, windows: &OnceCell<Windows>) -> bool {
        let a = self.function.body.len() - 3;
        let b = other.body.len() - 3;
        self.function.kind == other.kind
            && 200 * a.min(b) >= reuse::SIMILAR * (a + b)
            && (self.function.body == other.body
                || self
                    .windows
                    .get_or_init(|| Windows::new(&self.function))
                    .similar(windows.get_or_init(|| Windows::new(other))))
    }
}

impl Side {
    fn new(history: History) -> Self {
        Self {
            history,
            sources: Sources::default(),
            queries: Vec::new(),
        }
    }

    fn changed(&mut self, path: &str, text: &str) -> Result<()> {
        self.sources.add(path, text, &self.history)?;
        self.queries
            .extend(self.sources.functions.drain(..).map(Query::new));
        Ok(())
    }

    fn finish(&mut self, scan: &Scan<'_>) -> Result<()> {
        for i in 0..self.queries.len() {
            if self.queries[i].matched {
                continue;
            }
            for (j, other) in self.queries.iter().enumerate() {
                scan.remaining()?;
                if i != j && self.queries[i].matches(&other.function, &other.windows) {
                    self.queries[i].matched = true;
                    self.queries[j].matched = true;
                    break;
                }
            }
        }
        let groups = cycles::groups(&self.sources.imports, || scan.remaining().map(|_| ()))?;
        if !groups.is_empty() {
            self.sources.evidence.insert(Cycles, groups);
        }
        // Changed blobs were read first. Restore tree order for history findings.
        if let Some(items) = self.sources.evidence.get_mut(&FrequentFiles) {
            items.sort_unstable_by(|a, b| a.sites.cmp(&b.sites));
        }
        Ok(())
    }

    fn shared(&mut self, result: &mut Self, path: &str, text: &str, scan: &Scan<'_>) -> Result<()> {
        let text = prefix(text);
        let paths = references(path, text);
        self.sources.record(path, &self.history, paths.as_deref())?;
        result
            .sources
            .record(path, &result.history, paths.as_deref())?;
        if self.queries.is_empty() && result.queries.is_empty() {
            return Ok(());
        }
        for other in reuse::functions(path, text) {
            if other.body.len() < reuse::MIN_TOKENS {
                continue;
            }
            let windows = OnceCell::new();
            for query in &mut self.queries {
                scan.remaining()?;
                if !query.matched && query.matches(&other, &windows) {
                    query.matched = true;
                }
            }
            for query in &mut result.queries {
                scan.remaining()?;
                if query.existing.len() < 2 && query.matches(&other, &windows) {
                    result
                        .sources
                        .memory
                        .reserve(192 + path.len() + other.name.len())?;
                    query.matched = true;
                    query.existing.push(location(&other));
                }
            }
        }
        Ok(())
    }
}

fn new_copies(
    scan: &Scan<'_>,
    base: &[Query],
    result: &mut Side,
    moves: &BTreeMap<&str, &str>,
) -> Result<Vec<Finding>> {
    let members = base.iter().filter(|q| q.matched).map(|q| &q.site);
    let singletons = base.iter().filter(|q| !q.matched).map(|q| &q.site);
    let mut survived = copies::survivors(members, singletons, moves);
    let (existing, new): (Vec<_>, Vec<_>) = result
        .queries
        .iter()
        .filter(|q| q.matched)
        .partition(|&q| survived(&q.site));
    let mut found = Vec::new();
    for query in new {
        let mut addition = Finding::new(vec![query.site.clone()], 1);
        addition.existing.clone_from(&query.existing);
        // Only now do we know which other changed queries are context.
        for other in &existing {
            if addition.existing.len() == 2 {
                break;
            }
            scan.remaining()?;
            if query.matches(&other.function, &other.windows) {
                result
                    .sources
                    .memory
                    .reserve(192 + other.function.path.len() + other.function.name.len())?;
                addition.existing.push(other.site.clone());
            }
        }
        found.push(addition);
    }
    Ok(found)
}

fn requests<'a>(before: &'a Tree, after: &'a Tree) -> Vec<(Destination, &'a Blob)> {
    let mut original: BTreeMap<_, _> = before.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut shared = Vec::new();
    let mut edited = Vec::new();
    for file in &after.files {
        if original
            .get(file.path.as_str())
            .is_some_and(|old| old.oid == file.oid)
        {
            original.remove(file.path.as_str());
            shared.push((Destination::Both, file));
        } else {
            edited.push((Destination::Result, file));
        }
    }
    original
        .into_values()
        .map(|file| (Destination::Base, file))
        .chain(edited)
        .chain(shared)
        .collect()
}

impl Scan<'_> {
    pub(in crate::health) fn changed(&self, base: &str, revision: &str) -> Result<Evidence> {
        let before = self.tree(base)?;
        let after = self.tree(revision)?;
        let mut original = Side::new(self.history(&before)?);
        let mut result = Side::new(self.history(&after)?);
        self.blobs(
            requests(&before, &after).iter().copied(),
            |side, path, text| match side {
                Destination::Base => original.changed(path, text),
                Destination::Result => result.changed(path, text),
                Destination::Both => original.shared(&mut result, path, text, self),
            },
        )?;
        original.finish(self)?;
        result.finish(self)?;
        let moves = before.moves(&after);
        let mut added = additions(&original.sources.evidence, &result.sources.evidence, &moves);
        let copies = new_copies(self, &original.queries, &mut result, &moves)?;
        if !copies.is_empty() {
            added.insert(Copies, copies);
        }
        self.remaining()?;
        Ok(added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_changes::Kind;

    #[test]
    fn the_parity_shortcut_never_rejects_a_similar_pair() {
        let function = |body| Function {
            kind: Kind::Rust,
            path: "a.rs".into(),
            name: "apply".into(),
            line: 1,
            end: 1,
            body,
        };
        let mut similar = 0;
        for length in [48_u8, 120, 250] {
            let original: Vec<u8> = (0..length).map(|i| i % 11).collect();
            let left = Windows::new(&function(original.clone()));
            for edits in 0..usize::from(length / 4) {
                let mut body = original.clone();
                for i in 0..edits {
                    body[(i * 7) % usize::from(length)] = 100 + u8::try_from(i % 50).unwrap_or(0);
                }
                let right = Windows::new(&function(body));
                let exact = reuse::similarity(&left.grams, &right.grams) >= reuse::SIMILAR;
                assert_eq!(
                    left.similar(&right),
                    exact,
                    "{length} tokens, {edits} edits"
                );
                similar += usize::from(exact);
            }
        }
        assert!(similar > 3);
    }
}
