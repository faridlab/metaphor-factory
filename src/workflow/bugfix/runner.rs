//! A process exit is meaningful only with an unambiguous test result.
use crate::{
    gates::{GateFailure, GateRecord, Operation},
    handoff::GateOutcome,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Runner {
    CargoTest { test: String },
    ExpectedText { failed: String, passed: String },
}

impl Runner {
    pub(super) fn accepts(&self, operation: &Operation) -> bool {
        let Operation::Native { program, args } = operation else {
            return false;
        };
        let cargo = Path::new(program).file_name().is_some_and(|p| p == "cargo")
            && args.first().is_some_and(|a| a == "test");
        let valid = |s: &str| {
            !s.is_empty() && s.trim() == s && s.len() <= 256 && !s.chars().any(char::is_control)
        };
        match self {
            Self::CargoTest { test } => cargo && valid(test) && !test.contains(char::is_whitespace),
            Self::ExpectedText { failed, passed } => {
                !cargo
                    && valid(failed)
                    && valid(passed)
                    && failed != passed
                    && [failed, passed]
                        .iter()
                        .all(|s| !matches!(s.as_str(), "[stdout]" | "[stderr]" | "[redacted]"))
            }
        }
    }

    pub(super) fn recognize(&self, record: &GateRecord, files: &[PathBuf]) -> Option<String> {
        let data = record.diagnostics.as_ref()?;
        if data.output_truncated {
            return None;
        }
        let failed = match (record.outcome, record.exit_code, data.failure_reason) {
            (GateOutcome::Failed, Some(1..=123), Some(GateFailure::ExitNonzero)) => true,
            (GateOutcome::Passed, Some(0), None) => false,
            _ => return None,
        };
        let log = record.redacted_log();
        match self {
            Self::CargoTest { test } => {
                if failed && record.exit_code != Some(101) {
                    return None;
                }
                cargo_match(log, test, failed, files)
            }
            Self::ExpectedText {
                failed: bad,
                passed: good,
            } => {
                if inconclusive(log) {
                    return None;
                }
                let (expected, other) = if failed { (bad, good) } else { (good, bad) };
                let mut matches = log
                    .lines()
                    .filter(|line| *line == expected || *line == other);
                (matches.next()? == expected && matches.next().is_none()).then(|| expected.clone())
            }
        }
    }
}

/// A free-text gate has no structure that tells an assertion from a broken setup.
fn inconclusive(log: &str) -> bool {
    log.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        [
            "could not compile",
            "compilation failed",
            "not found",
            "running 0 tests",
            "no tests",
            "0 tests ran",
            "ran 0 tests",
            "0 passed; 0 failed",
            "no matching tests",
            "no test target",
            "no such file",
            "failed to compile",
            "compile error",
            "compilation error",
            "no test cases",
            "collected 0 items",
            "timed out",
            "timeout expired",
            "syntax error",
            "syntaxerror:",
        ]
        .iter()
        .any(|s| line.contains(s))
    })
}

fn cargo_match(log: &str, test: &str, failed: bool, files: &[PathBuf]) -> Option<String> {
    let (stdout, stderr) = log.strip_prefix("[stdout]\n")?.split_once("\n[stderr]\n")?;
    let mut runs = stderr
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("Running "));
    let (source, _) = runs.next()?.split_once(" (")?;
    if runs.next().is_some() || !files.iter().any(|path| path == Path::new(source)) {
        return None;
    }
    let (outcome, summary) = if failed {
        (
            "FAILED",
            "test result: FAILED. 0 passed; 1 failed; 0 ignored;",
        )
    } else {
        ("ok", "test result: ok. 1 passed; 0 failed; 0 ignored;")
    };
    let expected = format!("test {test} ... {outcome}");
    let mut lines = stdout
        .lines()
        .filter(|l| l.starts_with("running ") || l.starts_with("test "));
    (lines.next()? == "running 1 test"
        && lines.next()? == expected
        && lines.next()?.starts_with(summary)
        && lines.next().is_none())
    .then_some(expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_needs_one_matching_test_and_the_corresponding_summary() {
        let files = [PathBuf::from("tests/regression.rs")];
        for (failed, output) in [
            (
                true,
                "running 1 test\ntest regression ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored;",
            ),
            (
                false,
                "running 1 test\ntest regression ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;",
            ),
        ] {
            let log = format!(
                "[stdout]\n{output}\n[stderr]\n     Running tests/regression.rs (target/test)\n"
            );
            assert!(cargo_match(&log, "regression", failed, &files).is_some());
            assert!(
                cargo_match(
                    &log,
                    "regression",
                    failed,
                    &[PathBuf::from("tests/other.rs")]
                )
                .is_none()
            );
            assert!(cargo_match(&log, "other", failed, &files).is_none());
            assert!(cargo_match(&log, "regression", !failed, &files).is_none());
        }
        // The fault itself may be about something not found or timed out.
        let log = "[stdout]\nrunning 1 test\ntest regression ... FAILED\nrecord not found: timed out\ntest result: FAILED. 0 passed; 1 failed; 0 ignored;\n[stderr]\n     Running tests/regression.rs (target/test)\n";
        assert!(cargo_match(log, "regression", true, &files).is_some());
        assert!(inconclusive("sh: tool: command not found"));
        for output in [
            "running 0 tests",
            "error: could not compile",
            "test regression ... FAILED",
        ] {
            let log = format!(
                "[stdout]\n{output}\n[stderr]\n     Running tests/regression.rs (target/test)\n"
            );
            assert!(cargo_match(&log, "regression", true, &files).is_none());
        }
    }
}
