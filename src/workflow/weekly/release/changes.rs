use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Job, Settings, Store, git, operator_input};
use crate::{secret_scan, worktree};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Issue {
    title: String,
    kind: String,
    #[serde(default)]
    pull_request: String,
    #[serde(default)]
    breaking: bool,
}

pub(super) fn blob(job: &Job<'_>, path: &str) -> Result<Option<Vec<u8>>> {
    let file = Path::new(path);
    worktree::approve_path(file, &[file.to_owned()])?;
    ensure!(
        !secret_scan::sensitive_path(file) && !path.contains(':'),
        "unsafe release path"
    );
    let tree = job.revision.as_str();
    let entry = git::text(&job.source, &["ls-tree", tree, "--", path])?;
    if entry.is_empty() {
        return Ok(None);
    }
    ensure!(
        entry.starts_with("100644 blob ") || entry.starts_with("100755 blob "),
        "expected committed regular file"
    );
    let spec = format!("{tree}:{path}");
    let size = git::text(&job.source, &["cat-file", "-s", &spec])?;
    ensure!(
        size.trim().parse::<u64>()? <= 16 * 1024 * 1024,
        "release input too large"
    );
    Ok(Some(git::output(
        &job.source,
        &["cat-file", "blob", &spec],
    )?))
}

pub(crate) fn semver(raw: &str) -> Result<[u32; 3]> {
    let mut parts = raw.split('.');
    let mut version = [0; 3];
    for part in &mut version {
        let text = parts.next().context("expected major.minor.patch")?;
        *part = text.parse::<u32>()?;
        ensure!(part.to_string() == text, "expected canonical semver");
    }
    ensure!(parts.next().is_none(), "expected major.minor.patch");
    Ok(version)
}

fn next(mut version: [u32; 3], level: usize) -> Result<String> {
    version[level] = version[level].checked_add(1).context("version overflow")?;
    version[(level + 1)..].fill(0);
    let [major, minor, patch] = version;
    Ok(format!("{major}.{minor}.{patch}"))
}

impl Settings {
    pub(super) fn version(&self, job: &Job<'_>) -> Result<String> {
        ensure!(self.rule == "semver", "expected semver rule");
        let bytes = blob(job, &self.version_file)?.context("missing version file")?;
        let version = match (&self.json_pointer, &self.toml_key) {
            (Some(pointer), None) => serde_json::from_slice::<Value>(&bytes)?
                .pointer(pointer)
                .and_then(Value::as_str)
                .map(str::to_owned),
            (None, Some(key)) => {
                let doc: Value = toml::from_str(std::str::from_utf8(&bytes)?)
                    .map_err(|_| anyhow::anyhow!("invalid version TOML"))?;
                key.split('.')
                    .try_fold(&doc, |node, k| node.get(k))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }
            _ => anyhow::bail!("configure one JSON pointer or TOML key"),
        }
        .context("missing version string")?;
        semver(&version)?;
        Ok(version)
    }

    pub(super) fn tag(&self, job: &Job<'_>, version: &str) -> Result<String> {
        ensure!(
            self.tag_pattern.matches("{version}").count() == 1,
            "expected one version placeholder"
        );
        let tag = self.tag_pattern.replace("{version}", version);
        ensure!(
            !tag.starts_with('-')
                && tag
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)),
            "unsafe tag"
        );
        git::output(
            &job.source,
            &["check-ref-format", &format!("refs/tags/{tag}")],
        )?;
        Ok(tag)
    }

    fn history(&self, job: &Job<'_>, candidate: &str) -> Result<([u32; 3], Vec<String>)> {
        let (prefix, suffix) = self
            .tag_pattern
            .split_once("{version}")
            .context("missing tag pattern")?;
        let mut tags = BTreeMap::new();
        let refs = git::text(
            &job.source,
            &["for-each-ref", "--format=%(refname:strip=2)", "refs/tags"],
        )?;
        for tag in refs.lines().filter(|name| *name != candidate) {
            if let Some(text) = tag
                .strip_prefix(prefix)
                .and_then(|s| s.strip_suffix(suffix))
                && let Ok(version) = semver(text)
            {
                let target = git::text(
                    &job.source,
                    &[
                        "rev-parse",
                        "--verify",
                        &format!("refs/tags/{tag}^{{commit}}"),
                    ],
                )?;
                let highest = tags.entry(target.trim().to_owned()).or_insert(version);
                *highest = (*highest).max(version);
            }
        }
        let mut commits = Vec::new();
        let history = git::text(
            &job.source,
            &[
                "rev-list",
                "--first-parent",
                "--max-count=4097",
                job.revision.as_str(),
            ],
        )?;
        for id in history.lines() {
            if let Some(version) = tags.get(id) {
                return Ok((*version, commits));
            }
            commits.push(id.to_owned());
        }
        ensure!(
            commits.len() <= 4096
                && git::text(&job.source, &["rev-parse", "--is-shallow-repository"])?.trim()
                    == "false",
            "incomplete release history"
        );
        Ok(([0; 3], commits))
    }

    pub(super) fn changes(&self, job: &Job<'_>, store: &Store, tag: &str) -> Result<Value> {
        let issues: BTreeMap<String, Issue> =
            serde_json::from_slice(&operator_input(job, &self.issues)?)
                .map_err(|_| anyhow::anyhow!("invalid local issue export"))?;
        let (base, commits) = self.history(job, tag)?;
        ensure!(!commits.is_empty(), "no changes since last release");
        let related =
            crate::hotfix::containment::links(store, job.name, &job.source, job.revision.as_str())?;
        let mut level = 2;
        let mut groups: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let mut entries = Vec::new();
        let mut decisions = Vec::new();
        for id in commits.iter().rev() {
            let message = git::text(&job.source, &["log", "-1", "--format=%B", id])?;
            let mut links = linked(store, job, id)?;
            if let Some(issue) = related.get(id) {
                links.entry(*issue).or_default();
            }
            let mut malformed = false;
            for line in message.lines() {
                if let Some(number) = line.strip_prefix("Factory-Issue: #") {
                    if let Ok(issue) = number.trim().parse::<NonZeroU32>() {
                        links.entry(issue.get()).or_default();
                    } else {
                        malformed = true;
                    }
                }
            }
            if malformed || links.len() != 1 {
                decisions.push(json!({"commit":id,"reason":"needs a decision","issues":links.keys().collect::<Vec<_>>()}));
                continue;
            }
            let (number, explanation) = links.into_iter().next().context("missing issue")?;
            let Some(issue) = issues.get(&number.to_string()) else {
                decisions.push(
                    json!({"commit":id,"issue":number,"reason":"missing local issue details"}),
                );
                continue;
            };
            ensure!(
                !issue.title.trim().is_empty() && !issue.kind.trim().is_empty(),
                "missing issue title or type"
            );
            let breaking = issue.breaking || message.lines().any(|s| s == "Factory-Breaking: yes");
            let (rank, reason, group) = match (breaking, issue.kind.as_str()) {
                (true, _) => (0, "major (breaking change)", "Breaking changes"),
                (_, "feature" | "enhancement") => (1, "minor (new feature)", "New features"),
                (_, "bug" | "fix") => (2, "patch (bug fix)", "Fixes"),
                _ => (2, "patch (maintenance)", "Other changes"),
            };
            level = level.min(rank);
            self.scan(&issue.kind)?;
            let mut line = format!("- #{number} ");
            for text in [&issue.title, &explanation, &issue.pull_request] {
                self.scan(text)?;
                if !text.trim().is_empty() {
                    write!(line, "{} ", plain(text))?;
                }
            }
            groups
                .entry(group)
                .or_default()
                .push(line.trim_end().to_owned());
            entries.push(json!({"commit":id,"issue":number,"kind":issue.kind,"reason":reason}));
        }
        let mut notes = String::new();
        for (heading, lines) in groups {
            writeln!(notes, "## {heading}\n\n{}\n", lines.join("\n"))?;
        }
        self.scan(&notes)?;
        Ok(
            json!({"notes":notes,"entries":entries,"decisions":decisions,"base":base,"proposed":next(base,level)?}),
        )
    }
}

fn plain(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace('`', "\\`")
}

// An approved head can be fast-forwarded, merged as a second parent, or
// recorded as a squash merge by the integration workflow.
fn linked(store: &Store, job: &Job<'_>, id: &str) -> Result<BTreeMap<u32, String>> {
    let parents = git::text(&job.source, &["rev-list", "--parents", "-1", id])?;
    let mut links = BTreeMap::new();
    let mut query = store.connection.prepare(
        r#"SELECT r.issue,coalesce(json_extract(e.document,'$.explanation.what_changed'),'')
        FROM approvals a JOIN runs r ON r.id=a.run_id
        JOIN run_checkpoints c ON c.run_id=r.id
        LEFT JOIN run_explanations e ON e.attempt_id=a.attempt_id
        WHERE json_extract(c.inputs,'$."source worktree"')=?1
        AND (a.revision=?2 OR e.merge_revision=?3)
        ORDER BY a.attempt_id"#,
    )?;
    let source = job.source.to_str().context("invalid source path")?;
    for head in std::iter::once(id).chain(parents.split_whitespace().skip(2)) {
        let rows = query.query_map(params![source, head, id], |row| {
            Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (number, explanation) = row?;
            links.insert(number, explanation);
        }
    }
    Ok(links)
}
