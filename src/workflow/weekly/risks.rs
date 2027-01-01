use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::{Job, git};
use crate::{secret_scan, worktree};

#[derive(Default)]
pub(super) struct Register {
    path: String,
    lines: Vec<String>,
    open: Vec<(usize, String)>,
    proof: usize,
}

pub(super) fn read(job: &Job<'_>, decisions: &mut Vec<String>) -> Register {
    let path = job
        .repo
        .risk_register
        .as_deref()
        .unwrap_or("docs/risk-register.md");
    match committed(job, path) {
        Ok(text) => parse(path, &text, decisions),
        Err(error) => {
            decisions.push(format!("Cannot read risk register: {error}"));
            Register::default()
        }
    }
}

fn committed(job: &Job<'_>, path: &str) -> Result<String> {
    let file = Path::new(path);
    worktree::approve_path(file, &[file.to_owned()])?;
    ensure!(
        !secret_scan::sensitive_path(file)
            && path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)),
        "unsafe risk path"
    );
    let tree = job.revision.as_str();
    let entry = git::text(&job.source, &["ls-tree", tree, "--", path])?;
    ensure!(
        entry.starts_with("100644 blob ") || entry.starts_with("100755 blob "),
        "expected a committed regular file"
    );
    let spec = format!("{tree}:{path}");
    let size = git::text(&job.source, &["cat-file", "-s", &spec])?;
    ensure!(
        size.trim().parse::<usize>()? <= 256 * 1024,
        "risk register exceeds 256 KiB"
    );
    let text = git::text(&job.source, &["cat-file", "blob", &spec])?;
    secret_scan::Scanner::default().check(path, &text)?;
    Ok(text)
}

fn cells(line: &str) -> Option<Vec<&str>> {
    if line.chars().any(char::is_control) || line.contains("\\|") {
        return None;
    }
    Some(
        line.strip_prefix('|')?
            .strip_suffix('|')?
            .split('|')
            .map(str::trim)
            .collect(),
    )
}

fn parse(path: &str, text: &str, decisions: &mut Vec<String>) -> Register {
    let mut register = Register {
        path: path.to_owned(),
        lines: text.lines().map(str::to_owned).collect(),
        ..Register::default()
    };
    let header = register
        .lines
        .first()
        .and_then(|s| cells(s))
        .unwrap_or_default();
    let keys: Vec<_> = header.iter().map(|s| s.to_ascii_lowercase()).collect();
    let column = |key: &str| keys.iter().position(|s| s == key);
    let valid = text.ends_with('\n')
        && !text.contains('\r')
        && keys.iter().collect::<BTreeSet<_>>().len() == keys.len()
        && !keys.iter().any(String::is_empty)
        && register
            .lines
            .get(1)
            .and_then(|s| cells(s))
            .is_some_and(|parts| {
                parts.len() == keys.len()
                    && parts
                        .iter()
                        .all(|s| s.len() >= 3 && s.bytes().all(|b| b == b'-'))
            });
    let (true, Some(date), Some(change), Some(proof)) =
        (valid, column("date"), column("change"), column("proof"))
    else {
        decisions.push(format!(
            "Unreadable risk register, lines 1 through {}. Check header, separator and LF endings.",
            register.lines.len().max(1)
        ));
        return Register::default();
    };
    register.proof = proof;
    for (index, line) in register.lines.iter().enumerate().skip(2) {
        let number = index + 1;
        let Some(parts) = cells(line).filter(|fields| {
            fields.len() == keys.len()
                && secret_scan::end_day(fields[date]).is_some()
                && !fields[change].is_empty()
        }) else {
            decisions.push(format!("Unreadable risk line {number}"));
            continue;
        };
        if matches!(parts[proof], "" | "-" | "open") {
            let name = column("gate").map_or("", |pos| parts[pos]);
            if name.is_empty() || name == "-" {
                decisions.push(format!("Risk line {number} needs a gate or manual proof"));
            } else {
                register.open.push((index, name.to_owned()));
            }
        }
    }
    register
}

impl Register {
    pub(super) fn priority(&self, name: &str) -> usize {
        self.open
            .iter()
            .position(|(_, gate)| gate == name)
            .unwrap_or(usize::MAX)
    }

    pub(super) fn propose(&self, row: &mut Value, decisions: &mut Vec<String>) {
        let mut cleared = Vec::new();
        let mut patch = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if let Some((_, gate)) = self.open.iter().find(|(pos, _)| *pos == index) {
                let receipt = row["gates"].as_array().and_then(|gates| {
                    gates.iter().find(|item| {
                        item["name"] == *gate
                            && item["revision"] == row["revision"]
                            && item["outcome"] == "passed"
                    })
                });
                if let Some(proof) = receipt
                    .and_then(|item| item["receipt"].as_str())
                    .filter(|s| !s.contains(['|', '\r', '\n']))
                {
                    let mut fields: Vec<_> = line.split('|').collect();
                    let replacement = format!(" {proof} ");
                    fields[self.proof + 1] = &replacement;
                    let _ = writeln!(patch, "-{line}\n+{}", fields.join("|"));
                    cleared.push(json!({"line":index+1,"gate":gate,"proof":proof}));
                    continue;
                }
                decisions.push(format!(
                    "Risk line {} needs passing proof for {gate}",
                    index + 1
                ));
            }
            let _ = writeln!(patch, " {line}");
        }
        let count = self.lines.len();
        let file = &self.path;
        row["patch"] = if cleared.is_empty() {
            json!("")
        } else {
            json!(format!(
                "--- a/{file}\n+++ b/{file}\n@@ -1,{count} +1,{count} @@\n{patch}"
            ))
        };
        row["cleared"] = json!(cleared);
    }
}
