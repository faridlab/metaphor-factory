//! Bind the attempt-specific jobs response to a run for the approved event and head.
use serde::Deserialize;

use super::{Policy, Problem, Receipt, State, client::Client};

#[derive(Deserialize)]
struct Commit {
    sha: String,
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}

#[derive(Deserialize)]
struct Runs {
    total_count: usize,
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    #[serde(rename = "run_number")]
    number: u64,
    #[serde(rename = "run_attempt")]
    attempt: u32,
    event: String,
    repository: Repository,
    head_repository: Repository,
    head_sha: String,
    path: String,
    status: String,
}

#[derive(Deserialize)]
struct Jobs {
    total_count: usize,
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
    run_id: u64,
    run_attempt: u32,
    head_sha: String,
    name: String,
    html_url: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
}

fn pending(status: &str) -> Result<bool, Problem> {
    match status {
        "queued" | "in_progress" | "waiting" | "pending" | "requested" => Ok(true),
        "completed" => Ok(false),
        _ => Err(Problem::Invalid),
    }
}

impl Policy {
    pub(super) fn poll(
        &self,
        client: &mut Client<'_>,
        receipt: &mut Receipt,
    ) -> Result<State, Problem> {
        let sha = &receipt.commit;
        let commit: Commit = client
            .get(&format!("repos/{}/git/commits/{sha}", self.repository))
            .map_err(|error| match error {
                Problem::Missing => Problem::UnknownCommit,
                other => other,
            })?;
        if commit.sha != *sha {
            return Err(Problem::Mismatch);
        }
        loop {
            let state = self.check(client, receipt)?;
            if state != State::Waiting {
                return Ok(state);
            }
            receipt.waited = true;
            client.backoff()?;
        }
    }

    fn latest(&self, client: &mut Client<'_>, sha: &str) -> Result<Option<Run>, Problem> {
        let event = self.event.name();
        let mut runs: Runs = client.get(&format!(
            "repos/{}/actions/runs?head_sha={sha}&event={event}&per_page=100",
            self.repository
        ))?;
        // Never select from a partial list that could hide a newer attempt.
        if runs.total_count != runs.workflow_runs.len() {
            return Err(Problem::Invalid);
        }
        runs.workflow_runs.retain(|run| run.event == event);
        if runs.workflow_runs.is_empty() {
            return Ok(None);
        }
        let mut latest: Option<Run> = None;
        for run in runs
            .workflow_runs
            .into_iter()
            .filter(|r| r.path == self.workflow)
        {
            if run.repository.full_name != self.repository
                || run.head_repository.full_name != self.repository
                || run.head_sha != sha
            {
                return Err(Problem::Mismatch);
            }
            if run.id == 0 || run.attempt == 0 || run.number == 0 {
                return Err(Problem::Invalid);
            }
            if let Some(prior) = &latest {
                if (prior.id == run.id) != (prior.number == run.number)
                    || (prior.id == run.id && prior.attempt == run.attempt)
                {
                    return Err(Problem::Invalid);
                }
                if (prior.number, prior.attempt) > (run.number, run.attempt) {
                    continue;
                }
            }
            latest = Some(run);
        }
        if latest.is_none() {
            return Err(Problem::Mismatch);
        }
        Ok(latest)
    }

    fn check(&self, client: &mut Client<'_>, receipt: &mut Receipt) -> Result<State, Problem> {
        let Some(run) = self.latest(client, &receipt.commit)? else {
            return Ok(State::Waiting);
        };
        let waiting = pending(&run.status)?;
        if receipt.run_id == Some(run.id) && receipt.attempt > Some(run.attempt) {
            return Err(Problem::Mismatch);
        }
        receipt.select(run.id, run.attempt);
        let jobs: Jobs = client.get(&format!(
            "repos/{}/actions/runs/{}/attempts/{}/jobs?per_page=100",
            self.repository, run.id, run.attempt
        ))?;
        if jobs.total_count != jobs.jobs.len() {
            return Err(Problem::Invalid);
        }
        let mut matches = jobs.jobs.into_iter().filter(|j| j.name == self.job);
        let Some(job) = matches.next() else {
            return if waiting {
                Ok(State::Waiting)
            } else if jobs.total_count == 0 {
                Err(Problem::Missing)
            } else {
                Err(Problem::Mismatch)
            };
        };
        if matches.next().is_some() {
            return Err(Problem::Invalid);
        }
        if job.head_sha != receipt.commit || job.run_id != run.id || job.run_attempt != run.attempt
        {
            return Err(Problem::Mismatch);
        }
        let state = job.record(receipt, &self.required_conclusion)?;
        if state == State::Passed {
            // A rerun can start between reading the run and fetching its jobs.
            let Some(now) = self.latest(client, &receipt.commit)? else {
                return Ok(State::Waiting);
            };
            if (now.id, now.attempt) != (run.id, run.attempt) {
                if (now.number, now.attempt) <= (run.number, run.attempt) {
                    return Err(Problem::Mismatch);
                }
                receipt.select(now.id, now.attempt);
                return Ok(State::Waiting);
            }
            if pending(&now.status)? {
                return Ok(State::Waiting);
            }
        }
        Ok(state)
    }
}

impl Job {
    fn record(self, receipt: &mut Receipt, required: &str) -> Result<State, Problem> {
        receipt.job_id = Some(self.id);
        let expected = receipt.expected_url().ok_or(Problem::Invalid)?;
        if self.html_url != expected {
            return Err(Problem::Invalid);
        }
        receipt.url = Some(expected);
        if pending(&self.status)? {
            if self.conclusion.is_some() || self.completed_at.is_some() {
                return Err(Problem::Invalid);
            }
            return Ok(State::Waiting);
        }
        let state = match self.conclusion.as_deref() {
            Some(value) if value == required => State::Passed,
            Some(
                "failure" | "cancelled" | "skipped" | "neutral" | "stale" | "timed_out"
                | "action_required" | "startup_failure",
            ) => State::Failed,
            _ => return Err(Problem::Invalid),
        };
        if self.started_at.as_deref().is_some_and(|s| !timestamp(s))
            || self.completed_at.as_deref().is_some_and(|s| !timestamp(s))
            || (state == State::Passed
                && (self.started_at.is_none()
                    || self.completed_at.is_none()
                    || self.completed_at < self.started_at))
        {
            return Err(Problem::Invalid);
        }
        receipt.started_at = self.started_at;
        receipt.completed_at = self.completed_at;
        receipt.conclusion = self.conclusion;
        Ok(state)
    }
}

// GitHub Actions uses UTC timestamps with whole seconds.
fn timestamp(text: &str) -> bool {
    text.len() == 20
        && text.as_bytes()[10] == b'T'
        && text.ends_with('Z')
        && text.parse::<toml::value::Datetime>().is_ok()
}
