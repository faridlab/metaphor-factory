//! A matching change requires fresh evidence from the named policy gate.
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    gates::GateRecord,
    handoff::GateOutcome,
    workflow::{PolicyDocument, WorkflowError},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::workflow) struct Rule {
    paths: Vec<String>,
    gate: String,
}

impl Rule {
    pub(super) fn valid(&self) -> bool {
        !self.gate.trim().is_empty()
            && !self.gate.chars().any(char::is_control)
            && !self.paths.is_empty()
            && self.paths.iter().all(|pattern| {
                pattern.len() <= 512
                    && !pattern.contains(['?', '[', ']', '\\'])
                    && !pattern.chars().any(char::is_control)
                    && pattern.split('/').all(|part| {
                        !matches!(part, "" | "." | ".." | ".git")
                            && (part == "**" || part.matches('*').count() <= 1)
                    })
            })
    }

    fn applies(&self, files: &[PathBuf]) -> bool {
        files.iter().any(|file| {
            file.to_str()
                .is_none_or(|path| self.paths.iter().any(|p| matches_path(p, path)))
        })
    }
}

// '*' stays in its component. '**' consumes zero or more whole components.
fn matches_path(pattern: &str, path: &str) -> bool {
    let parts: Vec<_> = path.split('/').collect();
    let mut reachable = vec![false; parts.len() + 1];
    reachable[0] = true;
    for segment in pattern.split('/') {
        if segment == "**" {
            for i in 0..parts.len() {
                let previous = reachable[i];
                reachable[i + 1] |= previous;
            }
        } else {
            for (i, part) in parts.iter().enumerate().rev() {
                reachable[i + 1] = reachable[i]
                    && segment.split_once('*').map_or_else(
                        || *part == segment,
                        |(prefix, suffix)| {
                            part.strip_prefix(prefix)
                                .is_some_and(|s| s.ends_with(suffix))
                        },
                    );
            }
            reachable[0] = false;
        }
    }
    reachable[parts.len()]
}

impl PolicyDocument {
    pub(in crate::workflow) fn requires_chaos(&self, name: &str, files: &[PathBuf]) -> bool {
        self.chaos
            .iter()
            .any(|r| r.gate == name && r.applies(files))
    }

    pub(in crate::workflow) fn check_chaos(
        &self,
        files: &[PathBuf],
        records: Option<&[GateRecord]>,
    ) -> Result<(), WorkflowError> {
        for rule in &self.chaos {
            if rule.applies(files)
                && (!self.gates.iter().any(|g| g.name() == rule.gate)
                    || records.is_some_and(|rows| {
                        !rows.iter().any(|r| {
                            r.name == rule.gate
                                && r.outcome == GateOutcome::Passed
                                && r.skipped.is_none()
                                && r.reused_from.is_none()
                        })
                    }))
            {
                return Err(WorkflowError::GateHeld(format!(
                    "{}{}",
                    crate::stop_reason::gate::CHAOS,
                    rule.gate
                )));
            }
        }
        Ok(())
    }
}

#[test]
fn path_components_do_not_cross_directories() {
    assert!(matches_path("db/**/*.sql", "db/create.sql"));
    assert!(matches_path("db/**/*.sql", "db/items/create.sql"));
    assert!(!matches_path("db/*.sql", "db/items/create.sql"));
    assert!(!matches_path("db/**", "db2/create.sql"));
}
