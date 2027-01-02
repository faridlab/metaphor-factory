//! Gate diagnostics can include logs. Only copy names from policy, never from logs.
use super::{GATE, MAX_SENTENCE, Reason};
use crate::review::RecordedFinding;
use crate::workflow::Policy;
use std::path::Path;

pub(crate) const BASELINE: &str = " (baseline must_pass)";
pub(crate) const WORKER: &str = " (baseline worker unavailable)";
pub(crate) const REPEATED: &str = " (repeated failure and unchanged diff)";
pub(crate) const EARLIER: &str = " (repair returned to an earlier diff)";
pub(crate) const UNPROVEN: &str = "fault not proven: ";
pub(crate) const REVERTED: &str = "repair reverted the entire task";
pub(crate) const CHAOS: &str = "required chaos gate missing or skipped: ";
pub(crate) const PROTECTED: &str = "protected test, check or policy changed: ";
pub(crate) const CHECK: &str = "protected check or policy changed: ";
pub(crate) const WORKSPACE: &str = "workspace protected path: ";
pub(crate) const SENSITIVE: &str = "unexpected sensitive path: ";

const OWN: &str = "repair_own_file: ";
const BASE: &str = "repair_base_file: ";
const DEFINITION: &str = "protected_change: ";

#[derive(Clone, Copy)]
pub(crate) enum RepairFile {
    Added,
    Base,
    Definition,
}

fn finding<'a>(path: &Path, blockers: impl Iterator<Item = &'a RecordedFinding>) -> Option<String> {
    let mut count = 0_usize;
    let item = blockers
        .inspect(|_| count += 1)
        .min_by_key(|item| !item.anchored || item.details.file.as_deref() != Some(path))?;
    let id = &item.id[..item.id.floor_char_boundary(16)];
    let severity = item.details.severity.as_str();
    let location = match (&item.details.file, item.details.line) {
        (Some(file), Some(line)) if item.anchored => format!(", {}:{line}", file.display()),
        _ => String::new(),
    };
    let more = if count > 1 {
        format!(" and {} more", count - 1)
    } else {
        String::new()
    };
    Some(format!(
        " It was repairing finding {id} ({severity}{location}){more}."
    ))
}

// The only review details allowed here are runner IDs, severity and verified locations.
pub(crate) fn repair<'a>(
    file: RepairFile,
    path: &Path,
    gate: Option<&str>,
    locked: bool,
    blockers: impl Iterator<Item = &'a RecordedFinding>,
) -> String {
    let (prefix, start, verb, end) = match file {
        RepairFile::Definition => (
            DEFINITION,
            "A protected file or sensitive path changed in the repair after ",
            ": ",
            ".",
        ),
        RepairFile::Added | RepairFile::Base => {
            let (prefix, description) = match (file, locked) {
                (RepairFile::Added, true) => (OWN, ", a file this run added."),
                (RepairFile::Added, false) => (
                    OWN,
                    ", a file this run added, in a way the test rules refuse.",
                ),
                _ => (
                    BASE,
                    ", a file in the approved base that a repair may not change.",
                ),
            };
            let verb = if locked {
                " changed a protected test path "
            } else {
                " changed "
            };
            (prefix, "The repair after ", verb, description)
        }
    };
    let lock = if locked && !matches!(file, RepairFile::Definition) {
        " This kind of run keeps its tests locked."
    } else {
        ""
    };
    let name = path.to_string_lossy();
    let space = MAX_SENTENCE - start.len() - verb.len() - end.len() - lock.len();
    let after = gate.map_or_else(
        || "the review".to_owned(),
        |gate_name| {
            // Leave room for the path even if the gate name alone would fill the stop.
            let available = space - name.len().min(48) - "the gate \"\"".len();
            if gate_name.len() > available {
                let end = gate_name.floor_char_boundary(available - 3);
                format!("the gate \"{}...\"", &gate_name[..end])
            } else {
                format!("the gate \"{gate_name}\"")
            }
        },
    );
    let budget = space - after.len();
    let display = if name.len() > budget {
        let offset = name.ceil_char_boundary(name.len() - budget.saturating_sub(3));
        format!("...{}", &name[offset..])
    } else {
        name.into_owned()
    };
    let mut sentence = format!("{start}{after}{verb}{display}{end}{lock}");
    if gate.is_none()
        && let Some(note) = finding(path, blockers)
        && sentence.len() + note.len() <= MAX_SENTENCE
    {
        sentence.push_str(&note);
    }
    format!("{prefix}{sentence}")
}

fn named(name: &str, suffix: &str) -> Reason {
    let (code, detail) = match suffix {
        BASELINE => ("gate", "failed on the base, where it must pass"),
        WORKER => (
            "gate",
            "could not run because the baseline worker was unavailable",
        ),
        REPEATED => ("gate", "failed again with an unchanged diff"),
        EARLIER => ("gate", "failed and its repair returned to an earlier diff"),
        " (unreliable results on repeat)" => {
            ("gate_decision", "gave inconsistent results on repeat")
        }
        " (base check unavailable)" => ("gate_decision", "could not run on the base"),
        " (existing failure on base (matching failed tests))"
        | " (existing failure on base (pass/fail only))" => {
            ("gate_decision", "also failed on the base")
        }
        _ => ("gate", "did not pass"),
    };
    Reason::fixed(code, &format!("The gate \"{name}\" {detail}."))
}

pub(super) fn summary(message: &str, policy: Option<&Policy>) -> Reason {
    if let Some(path) = message.strip_prefix(WORKSPACE) {
        return Reason::fixed(
            "workspace_protected",
            &format!("The workspace protects this path: {path}."),
        );
    }
    if message.starts_with("Hotfix refused at ")
        || message.starts_with("The version was not raised to ")
    {
        return Reason::fixed("protected_change", message);
    }
    let known = policy
        .into_iter()
        .flat_map(Policy::gate_names)
        .filter_map(|name| {
            let suffix = message.strip_prefix(name)?;
            (suffix.is_empty() || suffix.starts_with(" (") || suffix.starts_with(": "))
                .then_some((name, suffix))
        })
        .max_by_key(|(name, _)| name.len());
    if let Some((name, suffix)) = known {
        return named(name, suffix);
    }
    for (prefix, code) in [
        (OWN, "repair_own_file"),
        (BASE, "repair_base_file"),
        (DEFINITION, "protected_change"),
    ] {
        if let Some(sentence) = message.strip_prefix(prefix) {
            return Reason::fixed(code, sentence);
        }
    }
    if let Some(path) = [CHECK, PROTECTED, SENSITIVE]
        .iter()
        .find_map(|prefix| message.strip_prefix(*prefix))
    {
        return Reason::fixed(
            "protected_change",
            &format!("A protected file or sensitive path changed: {path}."),
        );
    }
    let (code, text) = match message {
        REVERTED => ("gate", "The repair reverted the entire task."),
        _ if message.starts_with(UNPROVEN) => {
            ("gate", "The fault was not proven by the regression test.")
        }
        _ if message.starts_with(CHAOS) => {
            ("gate", "A required chaos gate was missing or skipped.")
        }
        _ if message.starts_with("unexpected sensitive path.") => (
            "protected_change",
            "The changes include an unexpected sensitive path.",
        ),
        _ if message.starts_with("dependency decision required at ") => (
            "gate_decision",
            "A dependency change needs an owner decision.",
        ),
        _ if message.ends_with(" must pass on the base") => {
            ("gate", "A required refactoring check failed on the base.")
        }
        _ if message.ends_with(" ran no active tests on the base") => (
            "gate",
            "A refactoring check ran no active tests on the base.",
        ),
        _ => GATE,
    };
    Reason::fixed(code, text)
}
