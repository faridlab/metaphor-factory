//! Local estimates of shared work. Only configured files can link two repositories.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    context::selection::task_references, gate_diagnostics::Redactor, secret_scan::Scanner,
};

mod inspect;
mod records;
#[cfg(test)]
mod tests;

pub use inspect::{Inspector, Work};

type Project = (String, String);
const MAX_FILES: usize = 256;
const MAX_SYMBOLS: usize = 512;

#[derive(Default, Deserialize, PartialEq, Eq, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    Warn,
    Hold,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub mode: Mode,
    contracts: Vec<Contract>,
    pull_requests: Vec<Remote>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remote {
    workspace: String,
    project: String,
    repository: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Contract {
    name: String,
    files: [Endpoint; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    workspace: String,
    project: String,
    file: PathBuf,
}

impl Endpoint {
    fn matches(&self, (project, area): (&Project, &Area)) -> bool {
        self.workspace == project.0
            && self.project == project.1
            && !self.file.as_os_str().is_empty()
            && self
                .file
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
            && area.covers(&self.file)
    }
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Independent,
    SameArea,
    SameContract,
}

#[derive(Serialize)]
struct Estimate {
    #[serde(rename = "estimate")]
    kind: Kind,
    files: Vec<String>,
    other_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contract: Option<String>,
    partial: bool,
}

impl Settings {
    fn compare(
        &self,
        left: (&Project, &Area),
        right: (&Project, &Area),
        same_repository: bool,
    ) -> Estimate {
        if same_repository {
            return left.1.compare(right.1);
        }
        let mut result = left.1.evidence(right.1);
        for contract in &self.contracts {
            let [a, b] = &contract.files;
            for (one, two) in [(a, b), (b, a)] {
                if one.matches(left) && two.matches(right) {
                    result.kind = Kind::SameContract;
                    result.contract = Some(label(&contract.name));
                    result.files = vec![file_label(&one.file)];
                    result.other_files = vec![file_label(&two.file)];
                    return result;
                }
            }
        }
        result
    }
}

thread_local! {
    static REDACTOR: Redactor = Redactor::for_process();
}

fn label(value: &str) -> String {
    if value.len() > 256
        || value.chars().any(char::is_control)
        || Scanner::default().check("estimate", value).is_err()
    {
        return "[redacted]".into();
    }
    REDACTOR.with(|redactor| redactor.text(value))
}

fn file_label(file: &Path) -> String {
    if crate::secret_scan::sensitive_path(file) {
        return "[redacted]".into();
    }
    label(&file.to_string_lossy())
}

#[derive(Clone, Default)]
struct Area {
    paths: BTreeSet<PathBuf>,
    symbols: BTreeSet<String>,
    definitions: BTreeSet<String>,
    calls: BTreeSet<String>,
    locations: BTreeMap<String, PathBuf>,
    partial: bool,
}

impl Area {
    /// Combine the policy scope with explicit task references.
    #[must_use]
    fn planned(paths: &[PathBuf], task: &str) -> Self {
        let mut area = Self::files(paths);
        let (references, symbols) = task_references(task);
        for path in references {
            if area.paths.len() >= MAX_FILES {
                area.partial = true;
                break;
            }
            if path.len() > 512 {
                area.partial = true;
                continue;
            }
            if path.contains(['/', '.']) && !Path::new(path).is_absolute() {
                area.paths.insert(path.into());
            }
        }
        area.partial |= symbols.len() > MAX_SYMBOLS;
        area.symbols
            .extend(symbols.into_iter().take(MAX_SYMBOLS).map(str::to_owned));
        // Plain names are useful against known public definitions, but
        // ordinary words shared by two tasks are not evidence of overlap.
        for name in task.split(non_identifier).filter(|word| word.len() >= 4) {
            if area.symbols.len() + area.calls.len() >= MAX_SYMBOLS {
                area.partial = true;
                break;
            }
            area.calls.insert(name.to_owned());
        }
        area
    }

    fn files(paths: &[PathBuf]) -> Self {
        let mut area = Self {
            partial: paths.len() > MAX_FILES,
            ..Self::default()
        };
        for path in paths.iter().take(MAX_FILES) {
            if path.as_os_str().len() > 512 {
                area.partial = true;
            } else {
                area.paths.insert(path.clone());
            }
        }
        area
    }

    fn reviewed(paths: &[PathBuf], patch: Option<&str>) -> Self {
        let mut area = Self::files(paths);
        let Some(patch) = patch else {
            area.partial = true;
            return area;
        };
        let mut hunk = false;
        let mut file = None;
        let mut removed = BTreeSet::new();
        for line in patch.lines() {
            if line.starts_with("diff --git ") {
                hunk = false;
                file = line
                    .rsplit_once(" b/")
                    .map(|(_, name)| Path::new(name))
                    .filter(|path| area.paths.contains(*path));
            } else if line.starts_with("@@ ") {
                hunk = true;
                if let Some((_, header)) = line.split_once(" @@ ") {
                    area.declaration(header, file);
                }
            } else if hunk && line.starts_with(['+', '-']) {
                let text = line[1..].trim();
                if text.starts_with("//") || text.starts_with("/*") {
                    continue;
                }
                let declared = area.declaration(text, file);
                for (offset, _) in text.match_indices('(') {
                    let name = text[..offset]
                        .trim_end()
                        .rsplit(non_identifier)
                        .next()
                        .unwrap_or_default();
                    if !name.is_empty()
                        && Some(name) != declared
                        && !matches!(name, "if" | "for" | "while" | "match")
                    {
                        if line.starts_with('+') {
                            area.calls.insert(name.to_owned());
                            if let Some(path) = file {
                                area.locations.insert(name.into(), path.to_owned());
                            }
                        } else {
                            removed.insert(name);
                        }
                    }
                    if area.symbols.len() + area.calls.len() + removed.len() >= MAX_SYMBOLS {
                        break;
                    }
                }
            }
            if area.symbols.len() + area.calls.len() + removed.len() >= MAX_SYMBOLS {
                area.partial = true;
                break;
            }
        }
        area.calls.retain(|name| !removed.contains(name.as_str()));
        area
    }

    fn declaration<'a>(&mut self, line: &'a str, file: Option<&Path>) -> Option<&'a str> {
        let mut words = line.split_whitespace();
        let mut public = false;
        for word in words.by_ref() {
            match word {
                "pub" | "public" | "export" => public = true,
                "async" | "unsafe" | "default" | "static" | "const" | "extern" | "pub(crate)" => (),
                "fn" | "function" | "struct" | "trait" | "enum" | "type" | "interface"
                | "class" => break,
                _ => return None,
            }
        }
        let name = crate::check_changes::declaration_name(words)?
            .split(non_identifier)
            .next()
            .filter(|s| !s.is_empty())?;
        self.symbols.insert(name.into());
        if let Some(path) = file {
            self.locations.insert(name.into(), path.to_owned());
        }
        if public {
            self.definitions.insert(name.into());
        }
        Some(name)
    }

    fn covers(&self, file: &Path) -> bool {
        file.ancestors().any(|part| self.paths.contains(part))
    }

    fn sample(&self) -> Vec<String> {
        self.paths.iter().take(3).map(|p| file_label(p)).collect()
    }

    fn evidence(&self, other: &Self) -> Estimate {
        Estimate {
            kind: Kind::Independent,
            files: self.sample(),
            other_files: other.sample(),
            symbol: None,
            contract: None,
            partial: self.partial || other.partial,
        }
    }

    fn compare(&self, other: &Self) -> Estimate {
        let mut result = self.evidence(other);
        for (api, user) in [(self, other), (other, self)] {
            if let Some(name) = api
                .definitions
                .iter()
                .find(|name| user.calls.contains(*name) || user.symbols.contains(*name))
            {
                result.kind = Kind::SameContract;
                result.symbol = Some(label(name));
                if let Some(file) = self.locations.get(name) {
                    result.files = vec![file_label(file)];
                }
                if let Some(file) = other.locations.get(name) {
                    result.other_files = vec![file_label(file)];
                }
                return result;
            }
        }
        if let Some(name) = self.symbols.intersection(&other.symbols).next() {
            result.kind = Kind::SameArea;
            result.symbol = Some(label(name));
        }
        if let Some(path) = self
            .paths
            .iter()
            .find(|path| other.covers(path))
            .or_else(|| other.paths.iter().find(|path| self.covers(path)))
        {
            result.kind = Kind::SameArea;
            result.files = vec![file_label(path)];
            result.other_files.clone_from(&result.files);
        }
        result
    }
}

fn non_identifier(ch: char) -> bool {
    !ch.is_alphanumeric() && ch != '_'
}
