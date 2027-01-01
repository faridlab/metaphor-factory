use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use super::{Group, Source};
use crate::git;

fn resolve(repo: &Path, version: &str) -> Option<String> {
    let commit = git::text(
        repo,
        &[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{version}^{{commit}}"),
        ],
    )
    .ok()?;
    Some(commit.trim().to_owned())
}

impl Group {
    fn commits(&self, repo: &Path) -> Option<String> {
        let good = resolve(repo, self.last_good.as_deref()?)?;
        let bad = resolve(repo, &self.first_bad)?;
        git::output(
            repo,
            &[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                &good,
                &bad,
            ],
        )
        .ok()?;
        if self.frames.is_empty() {
            return None;
        }
        let range = format!("{good}..{bad}");
        let mut args = vec![
            "--no-replace-objects",
            "log",
            "--format=%H",
            "-3",
            &range,
            "--",
        ];
        args.extend(self.frames.iter().map(|frame| frame.file.as_str()));
        git::text(repo, &args).ok()
    }

    pub(super) fn suspects(&mut self, db: &Connection, source: &Source) -> Result<()> {
        self.originals.clear();
        self.changes = json!("unknown");
        let Some(commits) = self.commits(&source.repository) else {
            return Ok(());
        };
        let mut likely = Vec::new();
        for commit in commits.lines().take(3) {
            if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let run: Option<i64> = db
                .query_row(
                    "SELECT a.run_id FROM approvals a JOIN runs r ON r.id=a.run_id
                 LEFT JOIN run_explanations e ON e.attempt_id=a.attempt_id
                 WHERE r.tracker=?1 AND (a.revision=?2 OR e.merge_revision=?2
                   OR EXISTS (SELECT 1 FROM json_each(e.commits) WHERE value=?2))
                   AND unixepoch(a.recorded_at)<=?3
                 ORDER BY a.recorded_at DESC, a.run_id DESC LIMIT 1",
                    params![source.tracker, commit, self.first],
                    |row| row.get(0),
                )
                .optional()?;
            self.originals.extend(run);
            likely.push(json!({"confidence":"likely","commit":commit,"run":run,
                "reason":"Changed a stack frame file between the last good and first bad versions"}));
        }
        if !likely.is_empty() {
            self.changes = json!(likely);
        }
        Ok(())
    }
}
