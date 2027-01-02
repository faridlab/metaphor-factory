use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use super::{
    Copies, Coverage, Cycles, Evidence, FREQUENT, Finding, FrequentFiles, LONG_FILE, LONG_FUNCTION,
    LongFiles, LongFunctions, MEASURES, Measurement, Site, VERSION, copies, cycles,
};
use crate::check_changes::{Kind, imports, reuse, source_kind};
use crate::context::{
    CONTEXT_LIMIT, DOCUMENT_LIMIT,
    selection::{self, Blob, History},
};
use crate::{
    git,
    supervisor::{self, ExecutionError},
};

const MIB: usize = 1024 * 1024;

mod changed;

#[derive(Clone, Copy)]
pub(super) struct Budget {
    pub(super) files: usize,
    pub(super) source_bytes: usize,
    pub(super) tree_bytes: Option<u64>,
    pub(super) metadata_bytes: usize,
    pub(super) seconds: u64,
    pub(super) operator: bool,
}

impl Budget {
    pub(super) const OPERATOR: Self = Self {
        files: 20_000,
        source_bytes: 8 * MIB,
        tree_bytes: None,
        metadata_bytes: 32 * MIB,
        seconds: 120,
        operator: true,
    };
    pub(super) const RUN: Self = Self {
        files: 512,
        source_bytes: 2 * CONTEXT_LIMIT,
        tree_bytes: None,
        metadata_bytes: MIB,
        seconds: 2,
        operator: false,
    };
    pub(super) const CHANGED: Self = Self {
        files: 20_000,
        tree_bytes: Some(64 * MIB as u64),
        metadata_bytes: 8 * MIB,
        seconds: 20,
        ..Self::RUN
    };
}

pub(super) struct Tree {
    revision: String,
    files: Vec<Blob>,
}

impl Tree {
    fn names(&self) -> BTreeSet<&str> {
        self.files.iter().map(|file| file.path.as_str()).collect()
    }

    pub(super) fn moves<'a>(&'a self, after: &'a Self) -> BTreeMap<&'a str, &'a str> {
        let original = self.names();
        let current = after.names();
        let mut deleted = BTreeMap::<_, Vec<_>>::new();
        for file in &self.files {
            if !current.contains(file.path.as_str()) {
                deleted
                    .entry(&file.oid)
                    .or_default()
                    .push(file.path.as_str());
            }
        }
        let mut moves = BTreeMap::new();
        for file in &after.files {
            if !original.contains(file.path.as_str())
                && let Some(old) = deleted.get_mut(&file.oid).and_then(Vec::pop)
            {
                moves.insert(file.path.as_str(), old);
            }
        }
        moves
    }

    pub(super) fn small(&self) -> bool {
        self.files.iter().map(|file| file.size).sum::<usize>() <= CONTEXT_LIMIT
    }
}

pub(super) struct Scan<'a> {
    root: &'a Path,
    limits: Budget,
    started: Instant,
    timings: bool,
}

impl<'a> Scan<'a> {
    pub(super) fn new(root: &'a Path, budget: Budget) -> Self {
        Self {
            root,
            limits: budget,
            started: Instant::now(),
            timings: budget.operator && std::env::var_os("FACTORY_HEALTH_TIMINGS").is_some(),
        }
    }

    fn timing(&self, start: Instant, phase: &str) {
        if self.timings {
            eprintln!("health {phase} took {:?}", start.elapsed());
        }
    }

    fn timeout(&self) -> anyhow::Error {
        let limit = self.limits.seconds;
        anyhow::anyhow!(
            "health time limit {limit} s reached after {:.3} s. Retry on an idle host or measure a smaller repository",
            self.started.elapsed().as_secs_f64()
        )
    }

    pub(super) fn remaining(&self) -> Result<Duration> {
        Duration::from_secs(self.limits.seconds)
            .checked_sub(self.started.elapsed())
            .ok_or_else(|| self.timeout())
    }

    fn stream(
        &self,
        args: &[&str],
        input: Vec<u8>,
        mut consume: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut command = git::command(self.root);
        command.args(args);
        let result = supervisor::stream(
            command,
            input,
            self.remaining()?,
            &AtomicBool::new(false),
            |chunk| {
                consume(chunk).map_err(|error| ExecutionError::Io(std::io::Error::other(error)))
            },
        );
        let status = match result {
            Err(ExecutionError::TimedOut) => return Err(self.timeout()),
            Err(ExecutionError::Io(error)) => return Err(error.into()),
            other => other?,
        };
        ensure!(
            status.success(),
            "cannot read health data from local Git objects"
        );
        Ok(())
    }

    fn metadata(&self, args: &[&str], kind: &str) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        let limit = self.limits.metadata_bytes;
        self.stream(args, Vec::new(), |chunk| {
            let size = data.len() + chunk.len();
            ensure!(
                size <= limit,
                "health {kind} limit {limit} bytes, read at least {size}. Measure a smaller repository or reduce tracked generated files"
            );
            data.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(data)
    }

    pub(super) fn tree(&self, revision: &str) -> Result<Tree> {
        let start = Instant::now();
        let resolved = String::from_utf8(self.metadata(
            &[
                "--no-replace-objects",
                "rev-parse",
                "--is-shallow-repository",
                "--verify",
                "--end-of-options",
                &format!("{revision}^{{commit}}"),
            ],
            "revision",
        )?)?;
        let revision = resolved
            .strip_prefix("false\n")
            .context("health needs a complete local history")?
            .trim();
        let entries = self.metadata(
            &[
                "--no-replace-objects",
                "ls-tree",
                "--full-tree",
                "-rlz",
                revision,
                "--",
            ],
            "tree",
        )?;
        let files: Vec<_> = selection::parse_tree(&entries, &mut Vec::new())?
            .into_iter()
            .filter(|file| source_kind(&file.path).is_some())
            .collect();
        let file_limit = self.limits.files;
        let source_limit = self.limits.source_bytes;
        ensure!(
            files.len() <= file_limit,
            "health file limit {file_limit}, found {} eligible files. Measure a smaller repository or remove tracked generated files",
            files.len()
        );
        if let Some(file) = files.iter().find(|file| file.size > source_limit) {
            anyhow::bail!(
                "health source limit {source_limit} bytes, {} has {} bytes. Split the file or exclude generated sources",
                file.path,
                file.size
            );
        }
        if let Some(limit) = self.limits.tree_bytes {
            let bytes: u64 = files.iter().map(|file| file.size as u64).sum();
            ensure!(
                bytes <= limit,
                "health tree source limit {limit} bytes, found {bytes} bytes of eligible source"
            );
        }
        self.timing(start, "revision and tree");
        Ok(Tree {
            revision: revision.to_owned(),
            files,
        })
    }

    fn history(&self, tree: &Tree) -> Result<History> {
        let start = Instant::now();
        let mut args = History::arguments(&tree.revision).to_vec();
        args.splice(
            2..2,
            [
                "--no-ext-diff",
                "--no-textconv",
                "--no-show-signature",
                "--no-notes",
                "--no-color",
            ],
        );
        let names = tree.names();
        let history = History::parse_matching(&self.metadata(&args, "history")?, |path| {
            names.contains(path)
        });
        self.timing(start, "history");
        Ok(history)
    }

    pub(super) fn read(&self, tree: &Tree) -> Result<Measurement> {
        let history = self.history(tree)?;
        let start = Instant::now();
        let mut sources = Sources::default();
        self.blobs(
            tree.files.iter().map(|file| ((), file)),
            |(), path, text| sources.add(path, text, &history),
        )?;
        drop(history);
        self.timing(start, "blob stream and parsing");
        let mut evidence = sources.evidence;
        let start = Instant::now();
        let copies = self.copies(sources.functions)?;
        self.timing(start, "copy detection");
        let copy_count = copies.found.iter().map(|group| group.value).sum();
        if !copies.found.is_empty() {
            evidence.insert(Copies, copies.found);
        }
        let start = Instant::now();
        let cycles = cycles::groups(&sources.imports, || self.remaining().map(|_| ()))?;
        self.timing(start, "cycles");
        if !cycles.is_empty() {
            evidence.insert(Cycles, cycles);
        }
        self.remaining()?;
        Ok(Measurement {
            version: VERSION,
            revision: tree.revision.clone(),
            totals: MEASURES
                .into_iter()
                .map(|key| {
                    (
                        key,
                        if key == Copies {
                            copy_count
                        } else {
                            evidence.get(&key).map_or(0, Vec::len)
                        },
                    )
                })
                .collect(),
            changes: sources.changes,
            singletons: copies.singletons,
            incomplete_coverage: (copies.skipped > 0).then(|| Coverage {
                measure: Copies,
                skipped_candidate_visits: copies.skipped,
                window_limit: reuse::WINDOW_LIMIT,
                action: "Measure a smaller repository or exclude repetitive generated sources"
                    .into(),
            }),
            evidence,
        })
    }

    fn copies(&self, functions: Vec<reuse::Function>) -> Result<copies::Groups> {
        copies::groups(functions, || self.remaining().map(|_| ()))
    }

    // Keep each request's destination beside its blob. Even an unsafe frame
    // consumes its place in the batch without reaching the visitor.
    fn blobs<'b, T: Copy>(
        &self,
        files: impl Iterator<Item = (T, &'b Blob)> + Clone,
        mut visit: impl FnMut(T, &str, &str) -> Result<()>,
    ) -> Result<()> {
        let mut input = Vec::new();
        for (_, file) in files.clone() {
            input.extend_from_slice(file.oid.as_bytes());
            input.push(b'\n');
        }
        if input.is_empty() {
            return Ok(());
        }
        let mut pending = files;
        let mut next = pending.next();
        let mut data = Vec::new();
        self.stream(
            &["--no-replace-objects", "cat-file", "--batch"],
            input,
            |chunk| {
                data.extend_from_slice(chunk);
                let mut used = 0;
                while let Some((destination, file)) = next {
                    let header = format!("{} blob {}\n", file.oid, file.size);
                    let end = used + header.len() + file.size;
                    if end >= data.len() {
                        break;
                    }
                    ensure!(
                        data[used..].starts_with(header.as_bytes()) && data[end] == b'\n',
                        "invalid Git blob frame"
                    );
                    if let Ok(text) = selection::safe_text(&data[used + header.len()..end]) {
                        visit(destination, &file.path, text)?;
                    }
                    used = end + 1;
                    next = pending.next();
                }
                ensure!(
                    next.is_some() || used == data.len(),
                    "unexpected extra Git output"
                );
                data.drain(..used);
                Ok(())
            },
        )?;
        ensure!(
            next.is_none() && data.is_empty(),
            "incomplete Git blob stream"
        );
        Ok(())
    }
}

pub(super) fn location(function: &reuse::Function) -> Site {
    Site {
        path: function.path.clone(),
        line: Some(function.line),
        function: Some(function.name.clone()),
        fingerprint: None,
    }
}

#[derive(Default)]
struct Sources {
    changes: BTreeMap<String, usize>,
    evidence: Evidence,
    functions: Vec<reuse::Function>,
    imports: BTreeMap<String, Vec<String>>,
    memory: Memory,
}

#[derive(Default)]
struct Memory {
    retained: usize,
}

impl Memory {
    fn reserve(&mut self, bytes: usize) -> Result<()> {
        const LIMIT: usize = 192 * MIB;
        self.retained = self.retained.saturating_add(bytes);
        ensure!(
            self.retained <= LIMIT,
            "health analysis memory limit {LIMIT} estimated bytes, needed {}. Measure a smaller repository or remove generated sources",
            self.retained
        );
        Ok(())
    }
}

fn prefix(text: &str) -> &str {
    &text[..text.floor_char_boundary(DOCUMENT_LIMIT.min(text.len()))]
}

fn references<'a>(path: &str, text: &'a str) -> Option<Vec<&'a str>> {
    (source_kind(path) == Some(Kind::TypeScript)
        && ![".d.ts", ".d.cts", ".d.mts"]
            .iter()
            .any(|suffix| path.ends_with(suffix)))
    .then(|| imports(text))
}

impl Sources {
    fn record(&mut self, path: &str, history: &History, paths: Option<&[&str]>) -> Result<()> {
        self.memory.reserve(512 + 4 * path.len())?;
        let count = history.mask(path).count_ones() as usize;
        self.changes.insert(path.into(), count);
        if count >= FREQUENT {
            self.evidence
                .entry(FrequentFiles)
                .or_default()
                .push(Finding::new(vec![Site::file(path)], count));
        }
        if let Some(paths) = paths {
            self.memory
                .reserve(paths.iter().map(|s| 128 + path.len() + s.len()).sum())?;
            self.imports.insert(
                path.into(),
                paths.iter().copied().map(str::to_owned).collect(),
            );
        }
        Ok(())
    }

    fn add(&mut self, path: &str, text: &str, history: &History) -> Result<()> {
        let prefix = prefix(text);
        self.record(path, history, references(path, prefix).as_deref())?;
        let lines = text.lines().count();
        if lines > LONG_FILE {
            self.evidence
                .entry(LongFiles)
                .or_default()
                .push(Finding::new(vec![Site::file(path)], lines));
        }
        for f in reuse::functions(path, prefix) {
            let length = (f.end - f.line + 1) as usize;
            if length > LONG_FUNCTION {
                self.memory.reserve(192 + path.len() + f.name.len())?;
                self.evidence
                    .entry(LongFunctions)
                    .or_default()
                    .push(Finding::new(vec![location(&f)], length));
            }
            if f.body.len() >= reuse::MIN_TOKENS {
                // Allow for normalized tokens, sorted windows and their index entries.
                self.memory
                    .reserve(512 + 2 * (path.len() + f.name.len()) + 12 * f.body.len())?;
                self.functions.push(f);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn more_than_four_thousand_matches_form_one_group() -> Result<()> {
        let scan = Scan::new(Path::new("."), Budget::OPERATOR);
        let functions = (0..92)
            .map(|i| reuse::Function {
                kind: Kind::Rust,
                path: format!("{i}.rs"),
                name: "same".into(),
                line: 1,
                end: 1,
                body: vec![0; reuse::MIN_TOKENS],
            })
            .collect();
        let copies = scan.copies(functions)?;
        assert_eq!(copies.found.len(), 1);
        assert_eq!(copies.found[0].value, 92);
        assert_eq!(copies.skipped, 0);
        Ok(())
    }

    #[test]
    fn similarity_chains_form_one_group_in_either_order() -> Result<()> {
        let scan = Scan::new(Path::new("."), Budget::OPERATOR);
        // A and C share 80% of windows. Each shares 90% with B.
        let functions = |order: [usize; 3]| {
            order
                .into_iter()
                .map(|i| reuse::Function {
                    kind: Kind::Rust,
                    path: format!("{i}.rs"),
                    name: "apply".into(),
                    line: 1,
                    end: 1,
                    body: vec![0; 103 - i * 10]
                        .into_iter()
                        .chain(vec![1; i * 10])
                        .collect(),
                })
                .collect()
        };
        let a = scan.copies(functions([0, 1, 2]))?;
        let b = scan.copies(functions([2, 1, 0]))?;
        assert_eq!(a.found.len(), 1);
        assert_eq!(a.found[0].value, 3);
        assert_eq!(
            serde_json::to_value(a.found)?,
            serde_json::to_value(b.found)?
        );
        Ok(())
    }

    #[test]
    fn saturated_windows_count_each_unvisited_index_entry() -> Result<()> {
        // One distinct window per body. The four lookups see 0, 1, 2 and 3
        // candidates respectively. Only the first visit per lookup is allowed.
        let functions = (0..4)
            .map(|i| reuse::Function {
                kind: Kind::Rust,
                path: format!("{i}.rs"),
                name: "apply".into(),
                line: 1,
                end: 1,
                body: vec![0; reuse::MIN_TOKENS],
            })
            .collect();
        let mut matches = 0;
        let skipped = reuse::indexed_pairs(
            functions,
            1,
            || Ok(()),
            |_, _, _, _, _| {
                matches += 1;
                Ok(())
            },
        )?;
        assert_eq!(skipped, 3);
        assert_eq!(matches, 3);
        Ok(())
    }

    #[test]
    fn indexed_copies_match_exhaustive_dice_with_repeated_windows() -> Result<()> {
        let mut functions = Vec::new();
        for i in 0..60 {
            let mut body = b"abcde".repeat(12 + i % 6);
            for byte in body.iter_mut().skip(i).take(i % 13) {
                *byte = b'z';
            }
            functions.push(reuse::Function {
                kind: if i % 3 == 0 {
                    Kind::TypeScript
                } else {
                    Kind::Rust
                },
                path: format!("file{i}"),
                name: "apply".to_owned(),
                line: 1,
                end: 1,
                body,
            });
        }
        let mut expected = BTreeSet::new();
        for (i, a) in functions.iter().enumerate() {
            for b in &functions[i + 1..] {
                let score = reuse::similarity(&a.grams(), &b.grams());
                if a.kind == b.kind && score >= reuse::SIMILAR {
                    let mut paths = [a.path.clone(), b.path.clone()];
                    paths.sort();
                    expected.insert((paths, score));
                }
            }
        }
        let skipped = reuse::indexed_pairs(
            functions,
            reuse::WINDOW_LIMIT,
            || Ok(()),
            |_, _, left, right, score| {
                let mut paths = [left.path.clone(), right.path.clone()];
                paths.sort();
                assert!(expected.remove(&(paths, score)));
                Ok(())
            },
        )?;
        assert_eq!(skipped, 0);
        assert!(expected.is_empty());
        Ok(())
    }
}
