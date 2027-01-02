use super::*;
use crate::{
    git,
    provider::{AuthStatus, Capabilities, Event, Invocation},
};
use anyhow::Result;
use serde_json::json;
use std::process::Command;

pub(crate) struct Script<'a> {
    pub scripts: &'a [&'a str],
    pub prompts: std::cell::RefCell<Vec<String>>,
}

impl Adapter for Script<'_> {
    fn probe(&self) -> Result<Capabilities, ProviderError> {
        Ok(Capabilities {
            features: crate::provider::Features::default(),
            version: "fixture".into(),
            roles: vec![Role::Implement, Role::Review],
            authentication: AuthStatus::Unknown,
        })
    }

    fn review_decoder(&self) -> Option<Box<dyn Adapter + Send>> {
        Some(Box::new(Script {
            scripts: &[],
            prompts: std::cell::RefCell::default(),
        }))
    }

    fn prepare(&self, request: &Request<'_>) -> Result<Invocation, ProviderError> {
        let mut prompts = self.prompts.borrow_mut();
        let script = self.scripts[prompts.len()];
        prompts.push(request.prompt.to_owned());
        let (action, report) = if let Some(action) = script.strip_prefix("run ") {
            action.split_once("\nreport ").map_or_else(
                || (action.to_owned(), json!({})),
                |(body, data)| (body.to_owned(), serde_json::from_str(data).unwrap()),
            )
        } else {
            match script {
                data if data.starts_with('{') => (String::new(), json!({})),
                "port" => (
                    "printf '#!/bin/sh\necho ready\n' > new".into(),
                    json!({"changed_files":["new"],"gates_run":[]}),
                ),
                "review" => (String::new(), json!({"summary":"checked","findings":[]})),
                "cannot" => (
                    "echo discarded >answer".into(),
                    json!({"status":"cannot_reproduce","evidence":"missing sample input"}),
                ),
                "outside" => (
                    "echo changed >answer".into(),
                    json!({"status":"ready","root_cause":"off by one","reproduction":["read answer"]}),
                ),
                "too long" => (
                    String::new(),
                    json!({"status":"cannot_reproduce","evidence":"x".repeat(513)}),
                ),
                "interrupt" | "reuse" => ("echo unfinished >answer; exit 1".into(), json!({})),
                fix if fix.starts_with("echo 42") => (
                    fix.to_owned(),
                    json!({"fix":"restore final increment","prevention":"keep boundary check"}),
                ),
                test => (
                    format!("mkdir -p tests; cat >tests/check.sh <<'END'\n{test}\nEND"),
                    json!({"status":"ready","root_cause":"off by one","reproduction":["read answer"]}),
                ),
            }
        };
        let mut command = Command::new("sh");
        let body = format!(
            "cat >/dev/null\n{action}\nprintf '%s\\n' '{{\"event\":\"started\",\"session\":\"fixture\"}}' \"$1\""
        );
        // Pass raw replies through so the workflow also sees malformed JSON.
        let output = if script.starts_with('{') {
            script.to_owned()
        } else if report.is_null() {
            "No JSON report".to_owned()
        } else {
            report.to_string()
        };
        let reply = json!({"event":"completed","output":output});
        command
            .current_dir(request.checkout)
            .args(["-c", &body, "fixture", &reply.to_string()]);
        Ok(Invocation {
            command,
            stdin: request.prompt.as_bytes().to_vec(),
        })
    }

    fn decode(&mut self, line: &str) -> Result<Option<Event>, ProviderError> {
        Ok(Some(serde_json::from_str(line)?))
    }
}

pub(crate) fn initialize(source: &Path) -> Result<Revision> {
    fs::create_dir(source)?;
    fs::write(source.join("answer"), "41\n")?;
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "test@example.invalid"],
        &["add", "answer"],
        &["commit", "-qm", "initial"],
    ] {
        git::output(source, args)?;
    }
    Ok(git::text(source, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned()
        .try_into()?)
}

fn interrupt(store: &Store, input: &Inputs<'_>) -> Result<resume::Restart> {
    // Model a stopped provider with a dirty checkout and no completion event.
    let run = input.run;
    store.connection.execute(
        "UPDATE run_checkpoints SET runner=NULL WHERE run_id=?1",
        [run.get()],
    )?;
    store.connection.execute(
        "UPDATE attempts SET status='interrupted' WHERE run_id=?1 AND status='failed'",
        [run.get()],
    )?;
    store.set_status(run, RunStatus::Interrupted)?;
    let restart = resume::check(store, input, store.run(run)?.status, true)?;
    assert!(restart.archive);
    store.clean_stopped(run, None)?;
    Ok(restart)
}

pub(super) fn exercise(
    store: &Store,
    input: &Inputs<'_>,
    provider: &mut Script<'_>,
    reviewer: &mut impl Adapter,
) -> Result<Result<ReviewReady, WorkflowError>> {
    exercise_with_restart(store, input, provider, reviewer, || Ok(()))
}

pub(crate) fn exercise_with_restart(
    store: &Store,
    input: &Inputs<'_>,
    provider: &mut Script<'_>,
    reviewer: &mut impl Adapter,
    before_restart: impl FnOnce() -> Result<()>,
) -> Result<Result<ReviewReady, WorkflowError>> {
    let run = input.run;
    let source = input.source;
    let scripts = provider.scripts;
    let claim = crate::dit::Claim {
        actor: "fixture".into(),
        issue_id: "fixture".into(),
    };
    store.bind_issue(run, &claim.issue_id)?;
    resume::start(store, input, &claim, false, None)?;
    let mut execute = |progress, archive| -> Result<_, WorkflowError> {
        stages(
            store,
            input,
            StageStart {
                writer: RepositoryWriter::acquire(source)?,
                progress,
                archive,
                substitute: false,
            },
            provider,
            reviewer,
            &AtomicBool::new(false),
            &|| Ok(()),
        )
    };
    let mut result = execute(None, false);
    if scripts.contains(&"interrupt") || scripts.contains(&"reuse") {
        assert!(result.is_err());
        before_restart()?;
        let restart = interrupt(store, input)?;
        result = execute(restart.progress, restart.archive);
    }
    assert_eq!(provider.prompts.borrow().len(), scripts.len());
    Ok(result)
}
