#![forbid(unsafe_code)]

mod config;
#[cfg(unix)]
mod console;
mod workspace;

use std::fs::File;
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde::Serialize;
use serde_json::json;

use config::Config;
use metaphor_factory::run::{RunId, TaskRef};
use metaphor_factory::store::Store;
use metaphor_factory::{
    context,
    handoff::{Handoff, MAX_HANDOFF_BYTES},
    provider::Role,
};
use workspace::WorkspaceError;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(long, global = true, default_value = "factory.json")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate the configuration file.
    CheckConfig,
    /// Validate a policy and preview its execution plan.
    #[cfg(unix)]
    Plan {
        #[arg(long)]
        policy: PathBuf,
    },
    /// Resolve an existing project and a named environment without starting it.
    Resolve(Target),
    /// Describe the context for a role without printing the prompt.
    Context {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        run: RunId,
        #[arg(long, value_enum)]
        role: Role,
        #[arg(long, default_value = ".")]
        scope: PathBuf,
        #[arg(long)]
        with_metaphor_brief: bool,
    },
    /// Validate a handoff and display its run and tested revision.
    CheckHandoff { file: PathBuf },
    /// Inspect and operate on Factory runs in the terminal.
    #[cfg(unix)]
    Console {
        #[command(subcommand)]
        view: Option<console::View>,
    },
    /// Work with the local run history.
    Run {
        #[command(subcommand)]
        command: RunCommand,
    },
}

#[derive(clap::Args)]
struct Target {
    #[arg(long)]
    workspace: String,
    #[arg(long)]
    project: String,
    #[arg(long)]
    environment: String,
}

impl Target {
    fn resolve<'a>(
        &'a self,
        config: &'a Config,
    ) -> Result<workspace::Selection<'a>, WorkspaceError> {
        let workspace = config
            .workspaces
            .get(&self.workspace)
            .ok_or_else(|| WorkspaceError::UnknownWorkspace(self.workspace.clone()))?;
        workspace.select(&self.project, &self.environment)
    }
}

#[derive(Subcommand)]
enum RunCommand {
    /// Register a run for an existing DIT reference.
    Register {
        #[arg(long)]
        tracker: String,
        #[arg(long)]
        issue: NonZeroU32,
        #[cfg(unix)]
        #[arg(long)]
        supersedes: Option<RunId>,
    },
    /// Read a run from the local store.
    Show { id: RunId },
    /// Read the attempt history for a run.
    Attempts { id: RunId },
    /// Export redacted audit and resource metadata for a run.
    Audit { id: RunId },
    /// Implement and review one approved task in a dedicated worktree.
    #[cfg(unix)]
    Execute(ExecuteArgs),
    /// Clear a restart hold after checking that the earlier provider processes stopped.
    #[cfg(unix)]
    Recover {
        id: RunId,
        #[arg(long, required = true, action = clap::ArgAction::SetTrue)]
        confirmed_stopped: bool,
    },
    /// Record a human approval for the exact reviewed revision.
    #[cfg(unix)]
    Approve {
        id: RunId,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        operator: String,
        #[arg(long)]
        complete_issue: bool,
    },
}

#[cfg(unix)]
#[derive(clap::Args)]
struct ExecuteArgs {
    id: RunId,
    #[command(flatten)]
    target: Target,
    #[arg(long)]
    base: String,
    #[arg(long, default_value = ".")]
    scope: PathBuf,
    #[arg(long)]
    policy: PathBuf,
    #[arg(long)]
    task: PathBuf,
    #[arg(long)]
    with_metaphor_brief: bool,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config = || Config::load(&cli.config);
    let stdout = io::stdout().lock();
    match cli.command {
        Command::CheckConfig => write_json(stdout, &json!({ "version": config()?.version })),
        #[cfg(unix)]
        Command::Plan { policy } => {
            let policy = metaphor_factory::workflow::Policy::decode(&read_input(&policy)?)?;
            write_json(stdout, &policy.plan())
        }
        Command::CheckHandoff { file } => {
            config()?;
            let mut contents = Vec::new();
            File::open(file)?
                .take(u64::try_from(MAX_HANDOFF_BYTES)? + 1)
                .read_to_end(&mut contents)?;
            let handoff = Handoff::decode(&contents)?;
            write_json(
                stdout,
                &json!({ "version": handoff.details().version, "run_id": handoff.details().run_id, "tested": handoff.details().tested }),
            )
        }
        Command::Resolve(target) => write_json(stdout, &target.resolve(&config()?)?),
        #[cfg(unix)]
        Command::Console { view } => console::run(view, &config()?, stdout),
        Command::Context {
            target,
            run,
            role,
            scope,
            with_metaphor_brief,
        } => {
            let config = config()?;
            let selected = target.resolve(&config)?;
            let record = Store::open_for_read(&config.database_path())?.run(run)?;
            let description = format!(
                "DIT {} issue #{}",
                record.task.tracker(),
                record.task.issue()
            );
            let brief = if with_metaphor_brief {
                Some(context::metaphor_brief(
                    &selected.workspace_root,
                    &target.project,
                    record.task.tracker(),
                    record.task.issue(),
                )?)
            } else {
                None
            };
            let prepared = context::assemble(
                &selected.project_root,
                &scope,
                role,
                &description,
                brief.as_deref(),
            )?;
            write_json(stdout, &prepared.snapshot)
        }
        Command::Run { command } => run_command(command, &config()?, stdout),
    }
}

fn run_command(command: RunCommand, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    match command {
        #[cfg(unix)]
        RunCommand::Execute(args) => execute_workflow(&args, config, stdout, false),
        RunCommand::Register {
            tracker,
            issue,
            #[cfg(unix)]
            supersedes,
        } => {
            let task = TaskRef::new(tracker, issue)?;
            let store = Store::open_for_write(&config.database_path())?;
            #[cfg(unix)]
            let run = match supersedes {
                Some(previous) => store.register_replacement(&task, previous)?,
                None => store.register(task)?,
            };
            #[cfg(not(unix))]
            let run = store.register(task)?;
            write_json(
                io::stderr().lock(),
                &json!({ "event": "run_registered", "run_id": run.id }),
            )?;
            write_json(stdout, &run)
        }
        RunCommand::Show { id } => {
            let store = Store::open_for_read(&config.database_path())?;
            write_json(stdout, &store.audit(id)?.run)
        }
        RunCommand::Attempts { id } => {
            let store = Store::open_for_read(&config.database_path())?;
            write_json(stdout, &store.attempts(id)?)
        }
        RunCommand::Audit { id } => {
            let store = Store::open_for_read(&config.database_path())?;
            write_json(stdout, &store.audit(id)?)
        }
        #[cfg(unix)]
        RunCommand::Recover {
            id,
            confirmed_stopped,
        } => {
            anyhow::ensure!(
                confirmed_stopped,
                "verify that the earlier provider processes stopped before recovery"
            );
            let store = Store::open_for_write(&config.database_path())?;
            write_json(stdout, &json!({"recovered": store.confirm_stopped(id)?}))
        }
        #[cfg(unix)]
        RunCommand::Approve {
            id,
            revision,
            operator,
            complete_issue,
        } => {
            let store = Store::open_for_write(&config.database_path())?;
            let _lease = store.lock_workflow(id)?;
            let revision = revision.try_into()?;
            let approval = if complete_issue {
                let (approval, publication) =
                    store.approve_for_publication(id, revision, &operator)?;
                let task = store.run(id)?.task;
                if !publication.published {
                    metaphor_factory::dit::Tracker::Registered(task.tracker()).publish_approval(
                        task.issue(),
                        &publication.issue,
                        &publication.key,
                        &approval,
                    )?;
                    store.record_publication(id, &publication.key)?;
                }
                approval
            } else {
                store.approve(id, revision, &operator)?
            };
            write_json(stdout, &approval)
        }
    }
}

#[cfg(unix)]
fn execute_workflow(
    args: &ExecuteArgs,
    config: &Config,
    stdout: impl Write,
    terminal: bool,
) -> anyhow::Result<()> {
    use metaphor_factory::{
        claude::Claude,
        codex::Codex,
        dit::Tracker,
        workflow::{self, Inputs, Policy},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let selected = args.target.resolve(config)?;
    let policy = Policy::decode(&read_input(&args.policy)?)?;
    let task = String::from_utf8(read_input(&args.task)?)?;
    let store = Store::open_for_write(&config.database_path())?;
    let record = store.run(args.id)?;
    let tracker = Tracker::Registered(record.task.tracker());
    let brief = if args.with_metaphor_brief {
        Some(context::metaphor_brief(
            &selected.workspace_root,
            &args.target.project,
            record.task.tracker(),
            record.task.issue(),
        )?)
    } else {
        None
    };
    let cancellation = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&cancellation);
    ctrlc::set_handler(move || {
        if !signal.swap(true, Ordering::Relaxed) && terminal {
            eprintln!("Cancellation requested. Waiting for the runner to stop.");
        }
    })?;
    let result = workflow::execute(
        &store,
        &tracker,
        &Inputs {
            run: args.id,
            source: &selected.project_root,
            workspace_root: &selected.workspace_root,
            expected_base: &args.base.clone().try_into()?,
            scope: &args.scope,
            state_dir: config.state_dir(),
            environment: &args.target.environment,
            task: &task,
            brief: brief.as_deref(),
            policy: &policy,
            orcargo: selected.orcargo_target(),
        },
        &mut Codex::default(),
        &mut Claude,
        &cancellation,
    )?;
    write_json(stdout, &result)
}

#[cfg(unix)]
fn read_input(path: &std::path::Path) -> anyhow::Result<Vec<u8>> {
    const MAX: u64 = 256 * 1024;
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        u64::try_from(bytes.len())? <= MAX,
        "workflow input exceeds the size limit"
    );
    Ok(bytes)
}

fn write_json(mut writer: impl Write, value: &impl Serialize) -> anyhow::Result<()> {
    serde_json::to_writer(&mut writer, value)?;
    writeln!(writer)?;
    Ok(())
}
