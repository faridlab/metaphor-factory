use std::fmt::Write;

use anyhow::{Result, ensure};
use rusqlite::params;

use super::Group;
use crate::dit::{Search, Tracker, proposal_handle, short_reference};
use crate::secret_scan::Scanner;
use crate::store::Store;

impl Group {
    fn marker(&self) -> String {
        format!("factoryfault{}", self.fingerprint)
    }

    pub(super) fn body(&self) -> Result<String> {
        let mut body = format!(
            "{}\n\nService  {}\nError  {}\nShape  {}\nFirst bad version  {}\nLatest version  {}\nFirst seen (Unix seconds)  {}\nLast seen  {}\nOccurrences  {}\n",
            self.marker(),
            self.service,
            self.error_type,
            self.shape,
            self.first_bad,
            self.latest,
            self.first,
            self.last,
            self.count
        );
        if let Some(good) = &self.last_good {
            writeln!(body, "Last good version  {good}")?;
        }
        for frame in &self.frames {
            writeln!(body, "Location  {}:{}", frame.file, frame.line)?;
        }
        if let Some(changes) = self.changes.as_array() {
            for change in changes {
                writeln!(
                    body,
                    "likely  {}  {}",
                    change["commit"].as_str().unwrap_or_default(),
                    change["reason"].as_str().unwrap_or_default()
                )?;
            }
        } else {
            writeln!(body, "Suspected change  unknown")?;
        }
        body.push_str("\n## Acceptance criteria\n\n- [ ] Identify the cause and reproduce the failure with a regression test.\n- [ ] Show the test failing before the fix and passing afterward.");
        Scanner::default().check("fault issue", &body)?;
        Ok(body)
    }

    fn find_or_create(&self, store: &Store, tracker: &Tracker<'_>, body: &str) -> Result<String> {
        let hits = tracker.search_issues(&self.marker())?;
        ensure!(hits.len() <= 1, "ambiguous fault marker");
        if let Some((handle, _)) = hits.into_iter().next() {
            return Ok(handle);
        }
        store.check_schedule()?;
        let title = format!("Investigate {} in {}", self.error_type, self.service);
        Scanner::default().check("fault title", &title)?;
        let output = tracker.invoke(
            None,
            "issue",
            &[
                "new", "--type", "bug", "--status", "backlog", "--body", body, &title,
            ],
        )?;
        store.created_issue(crate::limits::clock(&store.connection)?)?;
        Ok(proposal_handle(std::str::from_utf8(&output)?)?)
    }

    pub(super) fn publish(
        &self,
        store: &Store,
        name: &str,
        saved: Option<&str>,
        body: &str,
    ) -> Result<String> {
        let tracker = Tracker::Registered(name);
        let _lock = tracker.lock_mutation()?;
        let handle = match saved {
            Some(id) => id.to_owned(),
            None => self.find_or_create(store, &tracker, body)?,
        };
        let issue = tracker.issue_context(&handle)?;
        ensure!(
            short_reference(&issue.id).is_some() && saved.is_none_or(|id| id == issue.id),
            "fault issue identity changed"
        );
        let output = tracker.invoke(None, "issue", &["show", &issue.id])?;
        let text = std::str::from_utf8(&output)?;
        let marker = self.marker();
        ensure!(
            text.lines().any(|line| line.trim() == marker),
            "missing fault marker"
        );
        if issue.status == "done" {
            let fixed: Option<i64> = store.connection.query_row(
                "SELECT max(finished_at) FROM fault_fixes WHERE fingerprint=?1 AND tracker=?2",
                params![self.fingerprint, name],
                |row| row.get(0),
            )?;
            if fixed.is_none_or(|time| time < self.last) {
                let comment = format!(
                    "Fault returned in {} at {}. Total occurrences {}.",
                    self.latest, self.last, self.count
                );
                if !text.lines().any(|line| line.trim() == comment) {
                    tracker.invoke(None, "issue", &["comment", &issue.id, &comment])?;
                }
                tracker.invoke(None, "issue", &["set", &issue.id, "status=backlog"])?;
            }
        }
        Ok(issue.id)
    }
}
