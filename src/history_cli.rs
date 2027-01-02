use std::{cell::OnceCell, io::Write, path::PathBuf};

use anyhow::Result;
use metaphor_factory::{history, run::RunId, store::Store, workflow::weekly::release};

use crate::{
    Cli, Command, Config, FindingCommand, RunCommand, Target, queue_cli, report_cli, write_json,
};

#[derive(clap::Subcommand)]
pub(super) enum Action {
    /// Check every link, private document and outside reference.
    Verify {
        #[arg(long, value_name = "SEQ:HASH")]
        reference: Vec<String>,
    },
    /// Write public entries as JSON lines.
    Export,
}

pub(super) fn audit(action: &Action, config: &Config, mut out: impl Write) -> Result<()> {
    let path = config.database_path();
    match action {
        Action::Export => history::export(&path, out),
        Action::Verify { reference } => {
            let report = history::verify(&path, reference)?;
            write_json(&mut out, &report)?;
            if report["state"] != "intact" {
                out.flush()?;
                std::process::exit(3);
            }
            Ok(())
        }
    }
}

type Attempt = (&'static str, Option<RunId>);

fn approval(args: &crate::ApproveArgs) -> Attempt {
    (
        if args.plan.is_some() {
            "technical-plan"
        } else {
            "run-approval"
        },
        Some(args.id),
    )
}

fn run_attempt(command: &RunCommand) -> Option<Attempt> {
    use report_cli::Action as Report;
    Some(match command {
        RunCommand::Approve(args) => approval(args),
        RunCommand::Cancel { id, .. } => ("cancel", Some(*id)),
        RunCommand::Recover { id, .. } => ("recover", Some(*id)),
        RunCommand::Resume {
            id,
            confirmed_stopped: true,
        } => ("resume-confirmed", Some(*id)),
        RunCommand::RaiseLimit { id, .. } => ("limit-raise", Some(*id)),
        RunCommand::ReleaseLimit { id } => ("limit-release", Some(*id)),
        RunCommand::Integrate(args) => ("integrate", Some(args.id)),
        RunCommand::DecideInstruction(args) => ("instruction-decision", Some(args.id)),
        RunCommand::Answer(args) => ("owner-answer", Some(args.id)),
        RunCommand::Finding {
            decision: FindingCommand::Accept(args) | FindingCommand::Reject(args),
        } => ("finding", Some(args.id)),
        RunCommand::StopSeries { id } => ("series-stop", Some(*id)),
        RunCommand::Report { action } => match action {
            Report::Decide { id, .. } | Report::Approve { id, .. } => {
                ("report-decision", Some(*id))
            }
            Report::ApproveRemoval { run, .. } => ("removal-approval", Some(*run)),
            Report::Answer { id, .. } => ("report-answer", Some(*id)),
            _ => return None,
        },
        _ => return None,
    })
}

fn attempt(command: &Command) -> Option<Attempt> {
    use queue_cli::View;
    Some(match command {
        Command::Run { command } => return run_attempt(command),
        Command::Stop { .. } => ("stop-all", None),
        Command::Start { .. } => ("start-all", None),
        Command::Clean { apply: true } => ("clean", None),
        Command::Solution(args) => (args.history_action()?, None),
        Command::Approval {
            action: crate::presence_cli::Action::Enrol,
        } => ("approval-key", None),
        Command::Changeset {
            action: crate::change_set_cli::Action::Approve { .. },
        } => ("change-set-approval", None),
        Command::Changeset {
            action: crate::change_set_cli::Action::Integrate { .. },
        } => ("integrate", None),
        Command::Release {
            action: release::Action::Approve { .. },
        } => ("release-approval", None),
        Command::Recovery { action } => (action.history_action()?, None),
        Command::Deploy { action } => (history::deployment_name(action)?, None),
        Command::Queue { view } => match view {
            View::Work {
                allow_p0: Some(id), ..
            } => ("priority-override", Some(*id)),
            View::CheckLimit { .. } => ("limit-check", None),
            View::Stop { .. } => ("queue-stop", None),
            View::Start => ("queue-start", None),
            View::Pause { id } => ("queue-pause", Some(*id)),
            View::Resume { id } => ("queue-resume", Some(*id)),
            View::Wait { id, .. } => ("queue-wait", Some(*id)),
            View::OverrideOverlap { id, .. } => ("overlap-exception", Some(*id)),
            _ => return None,
        },
        _ => return None,
    })
}

pub(super) fn guard(cli: Cli) -> Result<()> {
    let event = attempt(&cli.command);
    let starting = matches!(
        &cli.command,
        Command::Run {
            command: RunCommand::Execute(_) | RunCommand::Resume { .. }
        } | Command::Queue {
            view: queue_cli::View::Work { .. }
        } | Command::Console {
            view: Some(crate::console::View::Execute(_))
        }
    );
    let file = OnceCell::<PathBuf>::new();
    let scope = OnceCell::new();
    let path = cli.config.clone();
    let config = || {
        Config::load_monitored(&path, &scope).inspect(|config| {
            file.get_or_init(|| config.database_path());
            if starting && metaphor_factory::safety::reason(config.state_dir()).is_some() {
                history::stopped(config.state_dir(), false);
            }
        })
    };
    crate::dispatch(cli, config).inspect_err(|error| {
        if let (Some((action, run)), Some(path)) = (event, file.get()) {
            history::failed_command(path, action, run, error);
        }
    })
}

pub(super) fn console_approval(
    config: &Config,
    args: crate::ApproveArgs,
    out: &mut impl Write,
) -> Result<()> {
    let (action, run) = approval(&args);
    crate::console::confirm(config, &args, out)
        .and_then(|()| crate::run_command(RunCommand::Approve(args), config, out))
        .inspect_err(|error| history::failed_command(&config.database_path(), action, run, error))
}

pub(super) fn observe(store: &Store, config: &Config, target: &Target, policy: &str) -> Result<()> {
    let key = format!("{}/{}", target.workspace, target.project);
    history::run_start(
        store,
        &key,
        policy,
        &config.history_input,
        config.approval.as_ref(),
    )
}
