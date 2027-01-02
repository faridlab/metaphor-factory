//! Gate diagnostics can include logs. Only copy names from policy, never from logs.
use super::{GATE, Reason};
use crate::workflow::Policy;

pub(crate) const BASELINE: &str = " (baseline must_pass)";
pub(crate) const WORKER: &str = " (baseline worker unavailable)";
pub(crate) const REPEATED: &str = " (repeated failure and unchanged diff)";
pub(crate) const EARLIER: &str = " (repair returned to an earlier diff)";
pub(crate) const UNPROVEN: &str = "fault not proven: ";
pub(crate) const REVERTED: &str = "repair reverted the entire task";
pub(crate) const CHAOS: &str = "required chaos gate missing or skipped: ";
pub(crate) const PROTECTED: &str = "protected test, check or policy changed: ";
pub(crate) const CHECK: &str = "protected check or policy changed: ";
pub(crate) const SENSITIVE: &str = "unexpected sensitive path: ";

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
