//! Read the same request as dispatch, without starting a worker or a provider.
use crate::{
    Config, ExecutionSpec, RunCommand, execution::Prepared, queue_cli::Request, write_json,
};
use metaphor_factory::{
    estimate::{Target, rest::Remaining},
    limits::{Change, LIMIT_CHANGED, LimitState},
    run::RunId,
    store::Store,
    workflow::{LimitPlan, LimitStep, WorkflowError},
};
use std::io::{self, BufRead, Read, Write};

#[cfg(test)]
mod tests;

#[derive(PartialEq, Eq)]
enum Outcome {
    Known(LimitPlan),
    Unstarted,
    QueueChanged,
    Brief,
    Unknown(&'static str),
}

#[derive(PartialEq, Eq)]
struct Facts {
    state: LimitState,
    outcome: Outcome,
}

fn resolve(
    config: &Config,
    store: &Store,
    id: RunId,
    state: &LimitState,
    console: bool,
) -> anyhow::Result<(Outcome, Option<Target>)> {
    let unknown = |why| Ok((Outcome::Unknown(why), None));
    let (spec, expected) = if let Some(raw) = &state.queue {
        let Ok(request) = serde_json::from_str::<Request>(raw) else {
            return unknown("the queue request is unreadable");
        };
        (request.spec, Some(request.fingerprint))
    } else if let Some(raw) = &state.request {
        let Ok(spec) = serde_json::from_str::<ExecutionSpec>(raw) else {
            return unknown("the execution request is unreadable");
        };
        (spec, None)
    } else if state.unstarted() {
        return Ok((Outcome::Unstarted, None));
    } else {
        return unknown("the execution request is unavailable");
    };
    let Ok(prepared) = Prepared::read(&spec, config) else {
        return unknown("the policy, task or target could not be loaded");
    };
    let Ok(fingerprint) = prepared.fingerprint() else {
        return unknown("the execution inputs could not be read");
    };
    if expected.is_some_and(|old| old != fingerprint) {
        return Ok((Outcome::QueueChanged, None));
    }
    if console && spec.with_metaphor_brief {
        return Ok((Outcome::Brief, None));
    }
    match prepared.preview_limit(store, id, fingerprint) {
        Ok((plan, target)) => Ok((
            if state.unstarted() {
                Outcome::Unstarted
            } else {
                Outcome::Known(plan)
            },
            Some(target),
        )),
        Err(error)
            if matches!(
                error.downcast_ref::<WorkflowError>(),
                Some(WorkflowError::Store(_))
            ) || error.is::<metaphor_factory::store::StoreError>() =>
        {
            Err(error)
        }
        Err(_) if spec.with_metaphor_brief => {
            unknown("the brief or other run inputs could not be verified")
        }
        Err(_) => unknown("the run inputs could not be verified"),
    }
}

fn read(
    config: &Config,
    store: &Store,
    id: RunId,
    console: bool,
) -> anyhow::Result<(Facts, Option<Target>)> {
    let state = store.read_snapshot(|| Ok(store.limit_state(id)?))?;
    let (outcome, target) = resolve(config, store, id, &state, console)?;
    Ok((Facts { state, outcome }, target))
}

fn describe(plan: &LimitPlan) -> String {
    match plan {
        LimitPlan::Continue {
            revision,
            round,
            step,
            archive,
        } => {
            let next = match step {
                LimitStep::Review => "The implementation is kept. Checks that cannot be reused run again. Factory can reuse finished review passes if the commit, prompt, policy and provider are unchanged. A provider CLI update alone does not invalidate a pass. The final synthesis always runs again.".into(),
                LimitStep::Repair => format!("The next step is the repair of round {round}."),
                LimitStep::AfterProof | LimitStep::Implementation => "The next step is implementation.".into(),
            };
            let tree = if *archive {
                " The unfinished worktree is archived."
            } else {
                ""
            };
            format!(
                "The next start continues from commit {} (round {round}). {next}{tree}",
                &revision.as_str()[..12]
            )
        }
        LimitPlan::StartAgain(reason) => format!(
            "The next start begins again from the approved base. Reason: {reason}. Unfinished work is archived."
        ),
        LimitPlan::Refused(reason) => format!(
            "The next start is refused until this is fixed: {reason}. The saved work is kept."
        ),
    }
}

fn message(history: &Remaining, id: RunId, facts: &Facts, target: Option<&Target>) -> String {
    let mut line = match &facts.outcome {
        Outcome::Known(plan) => describe(plan),
        Outcome::Unstarted => "The run has not started yet.".into(),
        Outcome::QueueChanged => "The queue will hold this run because its inputs changed.".into(),
        Outcome::Brief => {
            "The command checks the Metaphor brief and explains the next start before confirmation."
                .into()
        }
        Outcome::Unknown(reason) => format!(
            "Cannot determine whether work continues because {reason}. The next start decides."
        ),
    };
    if facts.state.queue.is_none() && facts.outcome != Outcome::Unstarted {
        line.push_str(" This assumes you repeat the same run execute command.");
    }
    let estimate = match (&facts.outcome, target) {
        (Outcome::Known(LimitPlan::Refused(_)) | Outcome::QueueChanged, _) => {
            "The remaining cost is unknown: work cannot start yet.".into()
        }
        (Outcome::Known(LimitPlan::Continue { step, round, .. }), Some(t)) => {
            history.after_limit(id.get(), t, Some((*step, *round)))
        }
        (_, Some(t)) => history.after_limit(id.get(), t, None),
        (_, None) => "The remaining cost is unknown: the next work cannot be determined.".into(),
    };
    format!("{line} {estimate} Earlier calls still count toward every limit.")
}

pub(crate) fn console(
    config: &Config,
    store: &Store,
    id: RunId,
    history: &Remaining,
) -> anyhow::Result<String> {
    let (facts, target) = read(config, store, id, true)?;
    Ok(message(history, id, &facts, target.as_ref()))
}

fn unchanged<T: PartialEq>(before: &T, after: &T) -> anyhow::Result<()> {
    anyhow::ensure!(before == after, LIMIT_CHANGED);
    Ok(())
}

fn confirm_limit(config: &Config, id: RunId, change: Change<'_>) -> anyhow::Result<Facts> {
    metaphor_factory::safety::require_operator()?;
    let store = config.read_limit_store()?;
    let (facts, target) = read(config, &store, id, false)?;
    let action = match change {
        Change::Raise {
            scope,
            metric,
            value,
            ..
        } => format!(
            "Raise provider limit for {} {metric} to {value}",
            facts.state.label(scope)
        ),
        Change::Release => facts.state.held_workspace().map_or_else(
            || "Release provider limit hold".to_owned(),
            |name| format!("Release provider limit hold for workspace {name}"),
        ),
    };
    anyhow::ensure!(
        !action.chars().any(char::is_control),
        "invalid provider limit"
    );
    let text = message(&Remaining::load(&store), id, &facts, target.as_ref());
    eprintln!(
        "{action} for run {}. {text} Type the run ID to confirm.",
        id.get()
    );
    let mut answer = String::new();
    io::BufReader::new(io::stdin().lock().take(64)).read_line(&mut answer)?;
    anyhow::ensure!(
        answer.trim_end() == id.get().to_string(),
        metaphor_factory::history::Refused::Confirmation("provider limit change was not confirmed")
    );
    Ok(facts)
}

pub(crate) fn apply(
    config: &Config,
    command: &RunCommand,
    stdout: impl Write,
) -> anyhow::Result<()> {
    let (id, change) = match command {
        RunCommand::RaiseLimit {
            id,
            scope,
            metric,
            value,
            operator,
            reason,
        } => (
            *id,
            Change::Raise {
                scope: *scope,
                metric,
                value,
                operator,
                reason,
            },
        ),
        RunCommand::ReleaseLimit { id } => (*id, Change::Release),
        _ => unreachable!("limit command"),
    };
    let before = confirm_limit(config, id, change)?;
    let current = Config::load(&config.source_path).map_err(|_| anyhow::anyhow!(LIMIT_CHANGED))?;
    unchanged(&config.database_path(), &current.database_path())?;
    let store = current.limited_store(Store::open_for_write(&current.database_path())?)?;
    store.change_limit(id, change, || {
        let (after, _) = read(&current, &store, id, false)?;
        unchanged(&before, &after)?;
        Ok(after.state)
    })?;
    match change {
        Change::Raise { .. } => write_json(stdout, &current.audit(&store, id)?.limit_raises),
        Change::Release => write_json(stdout, &store.run(id)?),
    }
}
