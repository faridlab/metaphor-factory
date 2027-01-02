//! Terminal choices use the command's recorded checks. Live checks still run at execution.
use super::{Config, Decision, Path, RunAudit, Serialize, Store, command, meaning};
use metaphor_factory::{
    commands::{console_text, quote},
    run::RunStatus,
    stop_reason::NextCommand,
};
use std::collections::BTreeMap;

mod owner;
mod review;
pub(super) use review::finding_id;

const OPERATOR: &str = r#"--operator "$OPERATOR""#;
const SIGNED: &str = r#"--operator "$OPERATOR" --reason "$REASON""#;
const BUSY: &str = "Another command is working on this run.";

#[derive(Clone, Serialize)]
pub(super) struct Choice {
    #[serde(skip)]
    read_only: bool,
    label: String,
    sentence: String,
    command: Option<String>,
    refused: bool,
    recommended: bool,
    reason: Option<String>,
}

impl Choice {
    fn explain(label: impl Into<String>, sentence: impl Into<String>) -> Self {
        Self {
            read_only: false,
            label: label.into(),
            sentence: sentence.into(),
            command: None,
            refused: false,
            recommended: false,
            reason: None,
        }
    }

    pub(super) fn service(
        label: &str,
        sentence: &str,
        command: Option<String>,
        reason: Option<&str>,
    ) -> Self {
        Self {
            command,
            recommended: reason.is_some(),
            reason: reason.map(str::to_owned),
            ..Self::explain(label, sentence)
        }
    }

    pub(super) fn refused(label: impl Into<String>, sentence: impl Into<String>) -> Self {
        Self {
            refused: true,
            ..Self::explain(label, sentence)
        }
    }

    fn action(label: impl Into<String>, sentence: impl Into<String>, cmd: String) -> Self {
        Self {
            command: Some(cmd),
            ..Self::explain(label, sentence)
        }
    }
}

#[derive(Serialize)]
struct Owner {
    role: &'static str,
    name: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Response {
    question: String,
    blocks: &'static str,
    who: Owner,
    options: Vec<Choice>,
    options_note: Option<String>,
    #[serde(skip)]
    pub rows: Vec<metaphor_factory::findings::FindingSummary>,
    #[serde(skip)]
    pub findings: BTreeMap<String, Vec<Choice>>,
}

impl Response {
    fn new(question: &str, blocks: &'static str) -> Self {
        Self {
            question: question.into(),
            blocks,
            who: Owner {
                role: "owner",
                name: None,
            },
            options: Vec::new(),
            options_note: None,
            rows: Vec::new(),
            findings: BTreeMap::new(),
        }
    }

    fn recommend_last(&mut self, reason: String) {
        if !self.options.iter().any(|c| c.recommended)
            && let Some(choice) = self.options.last_mut().filter(|c| c.command.is_some())
        {
            choice.recommended = true;
            choice.reason = Some(reason);
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        self.options_note = Some(text.into());
    }
}

pub(super) fn argument(value: &str) -> Option<String> {
    (!value.trim().is_empty()
        && !value.starts_with('-')
        && !value.contains("--confirmed-stopped")
        && console_text(value).as_deref() == Some(value))
    .then(|| quote(value))
}

pub(super) struct Context<'a> {
    pub config: &'a Config,
    pub history: Option<&'a metaphor_factory::estimate::rest::Remaining>,
    pub store: &'a Store,
    pub path: &'a Path,
    pub item: &'a Decision,
    pub audit: &'a RunAudit,
    pub action: &'a Result<Option<String>, String>,
    pub passed: Option<bool>,
}

impl Context<'_> {
    fn action(&self, label: impl Into<String>, sentence: impl Into<String>, args: &str) -> Choice {
        Choice::action(label, sentence, command(self.path, args))
    }

    fn read(&self, label: &str, args: &str) -> Choice {
        Choice {
            read_only: true,
            ..self.action(label, "Shows the recorded details. Changes nothing.", args)
        }
    }

    pub fn response(&self) -> anyhow::Result<Response> {
        let run = &self.audit.run;
        let id = run.id.get();
        let mut result = match meaning(self.item).code {
            "approval" | "changes_required" | "dependency_review" => self.review(),
            "technical_plan" => self.plan(),
            "limit" => self.limit()?,
            "question" => self.question()?,
            "exception" => self.manual(true),
            "architecture_decision" => self.architecture(),
            "product_plan" => self.product(),
            "integration_conflict" => {
                let mut result = Response::new(
                    "How should the merge conflict be resolved?",
                    "The change cannot be integrated.",
                );
                result.note(
                    "Resolve the conflict and repeat run integrate with the original policy file.",
                );
                result
            }
            "publication" => self.publication()?,
            "gate_failure" => {
                let mut result = Response::new(
                    "Should the issue be tried again after the check is fixed?",
                    "This check permanently stops the current run.",
                );
                result
                    .options
                    .push(self.read("Read the check first", &format!("console show {id}")));
                if self.passed == Some(false) {
                    result.recommend_last("A recorded check failed.".into());
                }
                self.register(&mut result, false);
                result
            }
            other => unreachable!("unknown decision reason {other}"),
        };
        if self
            .audit
            .stop
            .as_ref()
            .is_some_and(|stop| stop.code == "secret")
        {
            result.options.clear();
            result.findings.clear();
            result.note("A possible secret stopped this run. Remove it locally before continuing.");
        } else if self.store.active_run(run.id)? {
            result.options.retain(|c| c.read_only);
            result.findings.clear();
            match result.options_note.take() {
                Some(note) => result.note(format!("{BUSY} {note}")),
                None => result.note(BUSY),
            }
        }
        if result.options.is_empty() && result.options_note.is_none() {
            result.note("No action is available with the current records.");
        }
        Ok(result)
    }

    fn register(&self, result: &mut Response, replace: bool) {
        let run = &self.audit.run;
        if let Some(tracker) = argument(run.task.tracker()) {
            let base = format!(
                "run register --tracker {tracker} --issue {}",
                run.task.issue()
            );
            let (args, label, sentence) = if replace {
                (
                    format!("{base} --supersedes {}", run.id.get()),
                    "Register a replacement",
                    "Registers a new run for the same issue and replaces this one.",
                )
            } else {
                (
                    base,
                    "Register a new run",
                    "Registers another run for the same issue. Fix the failed check before starting it.",
                )
            };
            result.options.push(self.action(label, sentence, &args));
        }
    }

    fn publication(&self) -> anyhow::Result<Response> {
        let run = &self.audit.run;
        let id = run.id.get();
        let mut result = Response::new(
            "How should the result be published?",
            "The tracker has not received the result.",
        );
        if run.status == RunStatus::Approved {
            result.note("Repeat the original approval to finish publishing this result.");
        } else if self
            .store
            .queued_requests()?
            .iter()
            .any(|r| r.run.get() == id && r.resume_publication)
        {
            if crate::queue_cli::Status::recorded(self.config).stopped
                || self.store.queue_stopped()?
            {
                result.note("Publishing can resume after the queue and the Factory start again.");
            } else if self.store.queue_worker_active()? {
                result.note("The active worker can retry publication on its next pass.");
            } else {
                result.options.push(self.action(
                    "Run the queue",
                    "Retries publication. This pass can also start other queued work.",
                    "queue work",
                ));
            }
        } else if self.store.queue_request(run.id)?.is_some() {
            result.note("Check the queue entry and tracker access before retrying publication.");
        } else {
            result.note("Repeat the original run execute command with all its arguments to finish publishing.");
        }
        Ok(result)
    }

    fn manual(&self, exception: bool) -> Response {
        let run = self.audit.run.id;
        let mut result = Response::new(
            if exception {
                "Has the exception been resolved?"
            } else {
                "Has the queue question been resolved?"
            },
            "This entry cannot start until you resume it.",
        );
        if self.store.check_queue_resume(run).is_ok() {
            result.options.push(self.action(
                "Resume the run",
                "Removes the manual pause so a worker can start the run.",
                &format!("queue resume {}", run.get()),
            ));
        }
        result
    }

    fn limit(&self) -> anyhow::Result<Response> {
        let mut result = Response::new(
            "Should the usage limit change?",
            "The run cannot restart while this hold remains.",
        );
        let run = self.audit.run.id;
        let id = run.get();
        if let Some(NextCommand::ReleaseLimit(_)) = self.store.next_command(self.audit)? {
            let restart = format!(
                "Use an interactive terminal and confirm the run number. {}",
                crate::limit_cli::preview::console(
                    self.config,
                    self.store,
                    run,
                    self.history
                        .ok_or_else(|| anyhow::anyhow!("missing history for limit estimate"))?
                )?
            );
            if let Some((limit, value)) = self
                .audit
                .limit_hold
                .as_deref()
                .and_then(|text| self.store.higher_limit(run, text))
            {
                let scope = limit.scope;
                let label = limit.label();
                let metric = limit.metric;
                let currency = if metric == "cost_usd" { "$" } else { "" };
                let args = format!(
                    "run raise-limit {id} --scope {scope} --metric {metric} --value {value} {SIGNED}"
                );
                result.options.push(self.action(
                    format!("Raise the limit to {currency}{value}"),
                    format!("Raises the {label} {metric} limit for this run and releases the hold. {restart}"),
                    &args,
                ));
                if !matches!(
                    scope,
                    metaphor_factory::limits::Scope::Day
                        | metaphor_factory::limits::Scope::WorkspaceDay
                ) && metric != "sessions"
                {
                    result.recommend_last(format!(
                        "The recorded {label} total for {metric} was {} against a limit of {}. This total does not reset.",
                        limit.used, limit.limit
                    ));
                }
            }
            result.options.push(self.action(
                "Release the hold",
                format!("The same limit may stop work again. {restart}"),
                &format!("run release-limit {id}"),
            ));
        }
        result.options.push(Choice::explain(
            "Leave it held",
            "Keeps the current limits and leaves the run stopped.",
        ));
        Ok(result)
    }
}

fn screen(text: &str) -> String {
    console_text(text).unwrap_or_else(|| "[withheld]".into())
}

pub(super) fn stuck(path: &Path, id: i64, cancel: bool) -> Vec<Choice> {
    let mut choices = vec![Choice::action(
        "Read the run first",
        "Shows the recorded work and findings. Changes nothing.",
        command(path, &format!("console show {id} --findings")),
    )];
    if cancel {
        choices.push(Choice::action(
            "Cancel the run",
            "Asks the active worker to stop this run.",
            command(path, &format!("run cancel {id}")),
        ));
    }
    choices.push(Choice::explain(
        "Leave it",
        "Keeps the run in its current state.",
    ));
    choices
}
