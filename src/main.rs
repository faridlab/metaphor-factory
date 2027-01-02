#![forbid(unsafe_code)]

#[cfg(unix)]
mod agent_cli;
#[cfg(unix)]
mod change_set_cli;
mod config;
#[cfg(unix)]
mod console;
#[cfg(unix)]
mod execution;
#[cfg(unix)]
mod explain_cli;
#[cfg(unix)]
mod extension_cli;
#[cfg(unix)]
mod fault_cli;
#[cfg(unix)]
mod findings_cli;
#[cfg(unix)]
mod health_cli;
#[cfg(unix)]
mod history_cli;
#[cfg(unix)]
mod hotfix_cli;
#[cfg(unix)]
mod instruction_cli;
#[cfg(unix)]
mod intake;
#[cfg(unix)]
mod integration_cli;
#[cfg(unix)]
mod limit_cli;
#[cfg(unix)]
mod mcp_cli;
#[cfg(unix)]
mod notify_cli;
#[cfg(unix)]
mod policy_cli;
#[cfg(unix)]
mod presence_cli;
#[cfg(unix)]
mod preview_cli;
#[cfg(unix)]
mod prompt_cli;
#[cfg(unix)]
mod queue_cli;
#[cfg(unix)]
mod recovery_cli;
mod remaining_cli;
#[cfg(unix)]
mod report_cli;
#[cfg(unix)]
mod service_cli;
#[cfg(unix)]
mod spaces_cli;
#[cfg(unix)]
mod spend_cli;
#[cfg(unix)]
mod watch_cli;
#[cfg(unix)]
mod weekly_cli;
#[cfg(unix)]
mod workflow_cli;
mod workspace;

use std::fs::File;
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::json;

use config::Config;
use metaphor_factory::run::{Run, RunId, TaskRef};
use metaphor_factory::store::{Store, StoreError};
use metaphor_factory::{
    context,
    handoff::{Handoff, MAX_HANDOFF_BYTES},
    provider::Role,
};
#[cfg(unix)]
use weekly_cli::{deploy, release};
#[cfg(not(unix))]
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
    /// Serve selected Factory records over standard input and output.
    #[cfg(unix)]
    Mcp {
        #[command(subcommand)]
        action: mcp_cli::Action,
    },
    #[cfg(unix)]
    #[command(flatten)]
    Spaces(spaces_cli::Command),
    /// Test, approve and integrate related runs in dependency order.
    #[cfg(unix)]
    Changeset {
        #[command(subcommand)]
        action: change_set_cli::Action,
    },
    /// Verify or export protected history across all runs.
    #[cfg(unix)]
    Audit {
        #[command(subcommand)]
        action: history_cli::Action,
    },
    /// Stop all Factory work using this state directory, including direct runs.
    #[cfg(unix)]
    Stop {
        #[arg(long, required = true)]
        all: bool,
        #[arg(long)]
        reason: String,
    },
    /// Confirm a Factory restart from an interactive operator terminal.
    #[cfg(unix)]
    Start {
        #[arg(long, required = true)]
        all: bool,
        #[arg(long)]
        operator: String,
    },
    /// List or test installed gate and notification programs.
    #[cfg(unix)]
    Extension {
        #[command(subcommand)]
        action: extension_cli::Action,
    },
    /// List, inspect or validate operator agents.
    #[cfg(unix)]
    Agent {
        #[command(subcommand)]
        action: agent_cli::Action,
    },
    /// List, inspect or validate workflows.
    #[cfg(unix)]
    Workflow {
        #[command(subcommand)]
        action: workflow_cli::Action,
    },
    /// Manage operator presence for run approvals.
    #[cfg(unix)]
    Approval {
        #[command(subcommand)]
        action: presence_cli::Action,
    },
    /// Manage private app previews for reviewed runs.
    #[cfg(unix)]
    Preview {
        #[command(subcommand)]
        action: preview_cli::Action,
    },
    /// Preview the prompt for a role without calling a provider.
    #[cfg(unix)]
    Prompt {
        #[command(subcommand)]
        action: prompt_cli::Action,
    },
    /// Manage local solutions and explicitly approve sharing.
    #[cfg(unix)]
    Solution(metaphor_factory::solutions::Command),
    /// Validate the configuration file.
    CheckConfig,
    /// Report gate and provider access. Supply a tracker to test the Codex sandbox.
    #[cfg(unix)]
    AccessCheck {
        #[arg(long)]
        policy: Option<PathBuf>,
        #[arg(long)]
        tracker: Option<String>,
    },
    /// Test a configured CLI inside the offline worker and issue a receipt.
    #[cfg(unix)]
    CheckIsolation { provider: String },
    /// Record one disclosed example in the owner's scenario directory.
    #[cfg(unix)]
    MarkVisible {
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        version: u32,
    },
    /// Compare two programs using one pinned operator fixture.
    #[cfg(unix)]
    Compare(report_cli::Comparison),
    /// Propose or compare a policy from committed repository files.
    #[cfg(unix)]
    Policy {
        #[command(subcommand)]
        action: policy_cli::Action,
    },
    /// Validate a policy and preview its execution plan.
    #[cfg(unix)]
    Plan(workflow_cli::Preview),
    /// Show local spending and today's provider budgets.
    #[cfg(unix)]
    Spend(spend_cli::Period),
    /// Resolve an existing project and a named environment without starting it.
    Resolve(Target),
    /// Describe the context for a role without printing the prompt.
    #[command(subcommand_negates_reqs = true, args_conflicts_with_subcommands = true)]
    Context(ContextArgs),
    /// Run the synthetic provider checks in an isolated directory.
    #[cfg(unix)]
    CheckProviders {
        #[arg(long)]
        policy: PathBuf,
        #[arg(long)]
        space: Option<String>,
    },
    #[cfg(unix)]
    Providers {
        #[command(subcommand)]
        action: ProviderCommand,
    },
    /// Write a policy with the previous accepted provider choices to standard output.
    #[cfg(unix)]
    RollbackProviders {
        #[arg(long)]
        policy: PathBuf,
    },
    /// Validate a handoff and display its run and tested revision.
    CheckHandoff { file: PathBuf },
    /// Inspect and operate on Factory runs in the terminal.
    #[cfg(unix)]
    Console {
        #[command(subcommand)]
        view: Option<console::View>,
    },
    /// Manage the read-only local console service.
    #[cfg(unix)]
    Service {
        #[command(subcommand)]
        action: service_cli::Action,
    },
    /// Inspect committed code health and local trends.
    #[cfg(unix)]
    Health {
        #[command(subcommand)]
        view: health_cli::View,
    },
    /// Import approved fault data locally and preview backlog issues.
    #[cfg(unix)]
    Faults(fault_cli::Args),
    /// Inspect repeated review findings and propose prevention.
    #[cfg(unix)]
    Findings {
        #[command(subcommand)]
        view: findings_cli::View,
    },
    /// Deliver or inspect one-way owner notifications.
    #[cfg(unix)]
    Notify {
        #[command(subcommand)]
        action: notify_cli::Action,
    },
    /// Dispatch scoped runs and inspect pending decisions.
    #[cfg(unix)]
    Queue {
        #[command(subcommand)]
        view: queue_cli::View,
    },
    /// Plan, run or report on operator-configured weekly checks.
    #[cfg(unix)]
    Weekly {
        #[command(subcommand)]
        action: Option<metaphor_factory::workflow::weekly::Action>,
    },
    /// Prepare a local release, review it or verify published files.
    #[cfg(unix)]
    Release {
        #[command(subcommand)]
        action: metaphor_factory::workflow::weekly::release::Action,
    },
    /// Start and track a guarded bug fix for an incident.
    #[cfg(unix)]
    Hotfix {
        #[command(subcommand)]
        action: hotfix_cli::Action,
    },
    /// Manage limited service recovery.
    #[cfg(unix)]
    Recovery {
        #[command(subcommand)]
        action: metaphor_factory::recovery::Action,
    },
    /// Observe services and run configured recovery.
    #[cfg(unix)]
    Watch {
        #[command(subcommand)]
        action: watch_cli::Action,
    },
    /// Deploy approved releases and practise recovery.
    #[cfg(unix)]
    Deploy {
        #[command(subcommand)]
        action: metaphor_factory::workflow::weekly::deploy::Action,
    },
    /// Preview retention cleanup of finished Factory runs.
    #[cfg(unix)]
    Clean {
        /// Remove the paths selected by the retention policy.
        #[arg(long)]
        apply: bool,
    },
    /// Work with the local run history.
    Run {
        #[command(subcommand)]
        command: RunCommand,
    },
}

#[cfg(unix)]
#[derive(Subcommand)]
enum ContextCommand {
    /// Preview the implementation files, exclusions and byte counts for a task.
    Explain {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long, default_value = "HEAD")]
        base: String,
        #[arg(long, default_value = ".")]
        scope: PathBuf,
        #[arg(long)]
        task: PathBuf,
        #[arg(long)]
        policy: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct ContextArgs {
    #[cfg(unix)]
    #[command(subcommand)]
    action: Option<ContextCommand>,
    #[command(flatten)]
    target: Option<Target>,
    #[arg(long, required = true)]
    run: Option<RunId>,
    #[arg(long, value_enum, required = true)]
    role: Option<Role>,
    #[arg(long, default_value = ".")]
    scope: PathBuf,
    #[arg(long)]
    with_metaphor_brief: bool,
}

#[derive(clap::Args, Deserialize, Serialize)]
struct Target {
    #[arg(long)]
    workspace: String,
    #[arg(long)]
    project: String,
    #[arg(long)]
    environment: String,
}

impl Target {
    fn resolve(&self, config: &Config) -> anyhow::Result<workspace::Selection> {
        #[cfg(unix)]
        {
            spaces_cli::resolve(config, self)
        }
        #[cfg(not(unix))]
        {
            let workspace = config
                .workspaces
                .get(&self.workspace)
                .ok_or_else(|| WorkspaceError::UnknownWorkspace(self.workspace.clone()))?;
            Ok(workspace.select(&self.project, &self.environment)?)
        }
    }
}

#[derive(Subcommand)]
enum RunCommand {
    /// View a private report, decide, create follow-ups or re-check a fix.
    #[cfg(unix)]
    Report {
        #[command(subcommand)]
        action: report_cli::Action,
    },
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
    /// Read local team messages and owner replies.
    #[cfg(unix)]
    Messages {
        id: RunId,
        #[arg(long)]
        json: bool,
    },
    /// Show local questions, their digests, revisions and operator decisions.
    #[cfg(unix)]
    Questions { id: RunId },
    /// Acknowledge which instruction applies or ignore a request that exceeds policy.
    #[cfg(unix)]
    DecideInstruction(instruction_cli::Decision),
    /// Answer the exact batch shown by run questions.
    #[cfg(unix)]
    Answer(AnswerArgs),
    /// Record an owner decision about one review finding.
    #[cfg(unix)]
    Finding {
        #[command(subcommand)]
        decision: FindingCommand,
    },
    /// Implement and review one approved task in a dedicated worktree.
    #[cfg(unix)]
    Execute(ExecuteArgs),
    /// Continue a runner interrupted during execution, using its saved inputs.
    #[cfg(unix)]
    Resume {
        id: RunId,
        /// Confirm earlier processes stopped when the recorded identity is inconclusive.
        #[arg(long)]
        confirmed_stopped: bool,
    },
    /// Increase a configured provider limit for one run and record the reason.
    #[cfg(unix)]
    RaiseLimit {
        id: RunId,
        #[arg(long, value_enum)]
        scope: metaphor_factory::limits::Scope,
        #[arg(long,value_parser=["sessions","attempts","wall_seconds","tokens","cost_usd"])]
        metric: String,
        #[arg(long)]
        value: String,
        #[arg(long)]
        operator: String,
        #[arg(long)]
        reason: String,
    },
    /// Release a provider hold for a fresh dispatch under the current provider limits.
    #[cfg(unix)]
    ReleaseLimit { id: RunId },
    /// Ask the active worker to stop this run.
    #[cfg(unix)]
    Cancel {
        id: RunId,
        #[arg(long)]
        operator: Option<String>,
    },
    /// Clear a restart hold after checking that the earlier provider processes stopped.
    #[cfg(unix)]
    Recover {
        id: RunId,
        #[arg(long, required = true, action = clap::ArgAction::SetTrue)]
        confirmed_stopped: bool,
    },
    /// Publish the branch or pull request for an approved revision.
    #[cfg(unix)]
    Integrate(integration_cli::Args),
    /// Register the next slice once the integration branch contains this approval.
    #[cfg(unix)]
    NextSlice {
        id: RunId,
        #[arg(long)]
        base: String,
    },
    /// Stop after this integrated slice and report the remaining titles.
    #[cfg(unix)]
    StopSeries { id: RunId },
    /// Find the reason for a line or inspect a review before approval.
    #[cfg(unix)]
    Explain(explain_cli::Args),
    /// Approve the reviewed revision or decide a technical plan.
    #[cfg(unix)]
    Approve(ApproveArgs),
}

#[cfg(unix)]
#[derive(clap::Args)]
struct AnswerArgs {
    id: RunId,
    #[arg(long)]
    revision: String,
    #[arg(long)]
    question: String,
    #[arg(long)]
    operator: String,
    /// One-based choice. Repeat once per question in order.
    #[arg(long, required_unless_present = "file", conflicts_with = "file")]
    option: Vec<usize>,
    /// One text decision covering the entire batch. Use - for standard input.
    #[arg(long)]
    file: Option<PathBuf>,
}

#[cfg(unix)]
#[derive(clap::Args)]
struct ApproveArgs {
    id: RunId,
    #[arg(long)]
    revision: String,
    #[arg(long)]
    operator: String,
    #[arg(long)]
    complete_issue: bool,
    /// Record one choice for the review's reading questions.
    #[arg(long, value_enum, conflicts_with = "plan")]
    reading: Option<metaphor_factory::explanation::Choice>,
    /// Decide this technical plan digest at the given base revision.
    #[arg(long, conflicts_with = "complete_issue")]
    plan: Option<String>,
    /// Reject the proposed plan and cancel this run.
    #[arg(long, requires = "plan")]
    reject: bool,
}

#[cfg(unix)]
#[derive(Subcommand)]
enum FindingCommand {
    /// Accept the finding and its risk.
    Accept(FindingArgs),
    /// Reject the finding as inapplicable or incorrect.
    Reject(FindingArgs),
}

#[cfg(unix)]
#[derive(clap::Args)]
struct FindingArgs {
    id: RunId,
    finding: String,
    #[arg(long)]
    revision: String,
    #[arg(long)]
    operator: String,
    #[arg(long)]
    reason: String,
    #[arg(long)]
    confirm_finding: Option<String>,
}

#[cfg(unix)]
#[derive(clap::Args)]
struct ExecuteArgs {
    id: RunId,
    #[command(flatten)]
    spec: ExecutionSpec,
}

#[cfg(unix)]
#[derive(clap::Args, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ExecutionSpec {
    #[command(flatten)]
    target: Target,
    #[arg(long)]
    base: String,
    #[arg(long, default_value = ".")]
    #[serde(default = "default_scope")]
    scope: PathBuf,
    #[arg(long)]
    policy: PathBuf,
    #[arg(long)]
    task: PathBuf,
    #[arg(long)]
    #[serde(default)]
    with_metaphor_brief: bool,
    /// Execute all gates without selection or reuse.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    full: bool,
}

#[cfg(unix)]
fn default_scope() -> PathBuf {
    PathBuf::from(".")
}

#[cfg(unix)]
fn stop_all(config: &Config, all: bool, reason: &str, stdout: impl Write) -> anyhow::Result<()> {
    anyhow::ensure!(all, "stop requires --all");
    let state = config.state_dir();
    metaphor_factory::safety::stop(state, reason)?;
    let cleanup = metaphor_factory::safety::stop_workers(state, config.unattended_worker.as_ref());
    metaphor_factory::history::stopped(state, true);
    write_json(
        stdout,
        &json!({"stopped":true,"stop_reason":metaphor_factory::safety::reason(state)}),
    )?;
    cleanup
}

#[cfg(unix)]
fn start_all(
    config: &Config,
    all: bool,
    operator: String,
    stdout: impl Write,
) -> anyhow::Result<()> {
    anyhow::ensure!(all, "start requires --all");
    let operator = queue_cli::operator_name(Some(operator))?;
    metaphor_factory::safety::start(config.state_dir(), &operator)?;
    write_json(stdout, &json!({"stopped":false,"operator":operator}))
}

fn check_handoff(file: &std::path::Path, stdout: impl Write) -> anyhow::Result<()> {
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

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    metaphor_factory::commands::set_config(&cli.config);
    #[cfg(unix)]
    {
        history_cli::guard(cli)
    }
    #[cfg(not(unix))]
    {
        let path = cli.config.clone();
        dispatch(cli, || Config::load(&path))
    }
}

fn check_config(config: &Config, path: &std::path::Path, stdout: impl Write) -> anyhow::Result<()> {
    #[cfg(unix)]
    hotfix_cli::validate(config, path)?;
    #[cfg(not(unix))]
    let _ = path;
    #[cfg(unix)]
    for target in config.deployments.values() {
        target.validate_restart()?;
    }
    write_json(stdout, &json!({ "version": config.version }))
}

fn dispatch(
    cli: Cli,
    config: impl Fn() -> Result<Config, config::ConfigError>,
) -> anyhow::Result<()> {
    let stdout = io::stdout().lock();
    match cli.command {
        #[cfg(unix)]
        Command::Mcp { action } => mcp_cli::run(action, &cli.config, stdout),
        #[cfg(unix)]
        Command::Spaces(command) => spaces_cli::run(command, &config()?, stdout),
        #[cfg(unix)]
        Command::Changeset { action } => change_set_cli::run(&action, &config()?, stdout),
        #[cfg(unix)]
        Command::Audit { action } => history_cli::audit(&action, &config()?, stdout),
        #[cfg(unix)]
        Command::Stop { all, reason } => stop_all(&config()?, all, &reason, stdout),
        #[cfg(unix)]
        Command::Start { all, operator } => start_all(&config()?, all, operator, stdout),
        #[cfg(unix)]
        Command::CheckIsolation { provider } => check_isolation(&config()?, &provider, stdout),
        #[cfg(unix)]
        Command::AccessCheck { policy, tracker } => {
            access_check(&config()?, policy.as_deref(), tracker.as_deref(), stdout)
        }
        #[cfg(unix)]
        Command::Extension { action } => extension_cli::run(&action, &config()?, stdout),
        #[cfg(unix)]
        Command::Agent { action } => agent_cli::run(action, &cli.config, stdout),
        #[cfg(unix)]
        Command::Workflow { action } => workflow_cli::run(action, &cli.config, stdout),
        #[cfg(unix)]
        Command::Solution(args) => solution(&args, &config()?, stdout),
        Command::CheckConfig => check_config(&config()?, &cli.config, stdout),
        #[cfg(unix)]
        Command::MarkVisible { file, id, version } => mark_visible(&file, &id, version, stdout),
        #[cfg(unix)]
        Command::Compare(args) => args.run(stdout),
        #[cfg(unix)]
        Command::Policy { action } => policy_cli::run(action, &cli.config, stdout),
        #[cfg(unix)]
        Command::Spend(args) => spend_cli::run(&args, &config()?, stdout),
        #[cfg(unix)]
        Command::Plan(args) => workflow_cli::plan(&args, &cli.config, stdout),
        #[cfg(unix)]
        Command::Approval { action } => presence_cli::run(&action, &config()?, stdout),
        #[cfg(unix)]
        Command::Preview { action } => preview_cli::run(action, &config()?, &cli.config, stdout),
        #[cfg(unix)]
        Command::Prompt { action } => prompt_cli::run(&action, &cli.config, stdout),
        #[cfg(unix)]
        Command::CheckProviders { policy, space } => {
            check_providers(space.as_deref(), &policy, &cli.config, stdout, false)
        }
        #[cfg(unix)]
        Command::Providers {
            action: ProviderCommand::Check { policy, space },
        } => check_providers(space.as_deref(), &policy, &cli.config, stdout, true),
        #[cfg(unix)]
        Command::RollbackProviders { policy } => rollback_providers(&policy, stdout),
        Command::CheckHandoff { file } => check_handoff(config().map(|_| &file)?, stdout),
        Command::Resolve(target) => write_json(stdout, &target.resolve(&config()?)?),
        #[cfg(unix)]
        Command::Console { view } => console::run(view, config(), stdout),
        #[cfg(unix)]
        Command::Service { action } => service_cli::run(&action, &config()?, &cli.config, stdout),
        #[cfg(unix)]
        Command::Faults(args) => args.run(&config()?, stdout),
        #[cfg(unix)]
        Command::Health { view } => health_cli::run(view, config, stdout),
        #[cfg(unix)]
        Command::Findings { view } => findings(view, config(), stdout),
        Command::Context(args) => args.run(&cli.config, config, stdout),
        #[cfg(unix)]
        Command::Notify { action } => notify_cli::run(action, &config()?, stdout),
        #[cfg(unix)]
        Command::Queue { view } => queue(view, &cli.config, &config()?, stdout),
        #[cfg(unix)]
        Command::Weekly { action } => weekly_cli::run(action, &config()?, &cli.config, stdout),
        #[cfg(unix)]
        Command::Release { action } => release(&action, &config()?, &cli.config, stdout),
        #[cfg(unix)]
        Command::Hotfix { action } => hotfix_cli::run(&action, &config()?, &cli.config, stdout),
        #[cfg(unix)]
        Command::Recovery { action } => recovery_cli::run(&action, &config()?, stdout),
        #[cfg(unix)]
        Command::Watch { action } => watch_cli::run(&action, &cli.config, stdout),
        #[cfg(unix)]
        Command::Deploy { action } => deploy(&action, config(), &cli.config, stdout),
        #[cfg(unix)]
        Command::Clean { apply } => clean(&config()?, apply, stdout),
        Command::Run { command } => run_command(command, &config()?, stdout),
    }
}

#[cfg(unix)]
fn findings(
    view: findings_cli::View,
    config: Result<Config, config::ConfigError>,
    stdout: impl Write,
) -> anyhow::Result<()> {
    console::safely(config, stdout, |config, out| {
        findings_cli::run(view, config, out)
    })
}

#[cfg(unix)]
fn solution(
    args: &metaphor_factory::solutions::Command,
    config: &Config,
    stdout: impl Write,
) -> anyhow::Result<()> {
    let store = metaphor_factory::store::Store::open_for_write(&config.database_path())?;
    write_json(
        console::Terminal(stdout),
        &args.run(&store, config.approval.as_ref())?,
    )
}

#[cfg(unix)]
fn rollback_providers(path: &std::path::Path, stdout: impl Write) -> anyhow::Result<()> {
    let policy = metaphor_factory::workflow::Policy::rollback_providers(&read_input(path)?)?;
    write_json(stdout, &policy)
}

#[cfg(unix)]
#[derive(clap::Subcommand)]
enum ProviderCommand {
    Check {
        #[arg(long)]
        policy: PathBuf,
        #[arg(long)]
        space: Option<String>,
    },
}

#[cfg(unix)]
fn check_providers(
    space: Option<&str>,
    policy: &std::path::Path,
    config: &std::path::Path,
    stdout: impl Write,
    show_account: bool,
) -> anyhow::Result<()> {
    execution::check_providers(&read_input(policy)?, config, space)?;
    let mut output = json!({"provider_check": "passed"});
    if show_account || space.is_some() {
        output["account"] = json!(space.unwrap_or("machine"));
    }
    write_json(stdout, &output)
}

#[cfg(unix)]
fn queue(
    view: queue_cli::View,
    path: &std::path::Path,
    config: &Config,
    stdout: impl Write,
) -> anyhow::Result<()> {
    let _notifier =
        if matches!(view, queue_cli::View::Work { .. }) && config.notifications.is_some() {
            notify_cli::watch(path).ok()
        } else {
            None
        };
    queue_cli::run(view, config, stdout)
}

#[cfg(unix)]
fn clean(config: &Config, apply: bool, stdout: impl Write) -> anyhow::Result<()> {
    write_json(
        stdout,
        &metaphor_factory::clean::with_history(
            config.state_dir(),
            config.retention_days,
            apply,
            config.history.as_ref(),
        )?,
    )
}

#[cfg(unix)]
impl ContextCommand {
    fn run(&self, config: &std::path::Path, stdout: impl Write) -> anyhow::Result<()> {
        let Self::Explain {
            root,
            base,
            scope,
            task,
            policy,
        } = self;
        let task = String::from_utf8(read_input(task)?)?;
        let snapshot = explain_context(policy.as_deref(), root, scope, base, &task, config)?;
        write_json(stdout, &snapshot)
    }
}

#[cfg(unix)]
fn explain_context(
    policy: Option<&std::path::Path>,
    root: &std::path::Path,
    scope: &std::path::Path,
    base: &str,
    task: &str,
    config: &std::path::Path,
) -> anyhow::Result<context::Snapshot> {
    let mut monitor = None;
    let mut prepared = if let Some(path) = policy {
        let bytes = read_input(path)?;
        let mut config_data = None;
        let mut policy = match metaphor_factory::workflow::Policy::decode(&bytes) {
            Err(metaphor_factory::workflow::WorkflowError::Catalogue(_))
                if config.try_exists()? =>
            {
                let loaded = Config::load(config)?;
                let policy = metaphor_factory::workflow::Policy::decode_with_workflows(
                    &bytes,
                    &loaded.workflows,
                )?;
                config_data = Some(loaded);
                policy
            }
            result => result?,
        };
        if !policy.decision_sources().is_empty() || (policy.uses_agents() && config.try_exists()?) {
            let config = match config_data {
                Some(cfg) => cfg,
                None => Config::load(config)?,
            };
            monitor = Some(config.monitor());
            policy.bind_decision_sources(&config.decision_sources)?;
            if policy.uses_agents() {
                policy.resolve_with_agents(&config.providers, &config.agents)?;
            }
        } else if policy.uses_agents() {
            policy.resolve_providers(&metaphor_factory::registry::Registry::default())?;
        }
        let mut preview = policy.implementation_context(root, scope, base, task, None)?;
        if (policy.checks_instructions() || policy.solutions_enabled()) && config.try_exists()? {
            let loaded = Config::load(config)?;
            policy.preview_solutions(&mut preview, root, task, Some(loaded.state_dir()))?;
            let database = loaded.database_path();
            if policy.checks_instructions() && database.try_exists()? {
                Store::open_for_read(&database)?
                    .apply_instruction_decisions(root, &mut preview.snapshot)?;
            }
        }
        preview
    } else {
        context::implementation(root, scope, base, task, None, context::DEFAULT_BUDGET)?
    };
    prepared.explain_code_map(root);
    drop(monitor);
    Ok(prepared.snapshot)
}

impl ContextArgs {
    fn run(
        &self,
        path: &std::path::Path,
        config: impl Fn() -> Result<Config, config::ConfigError>,
        stdout: impl Write,
    ) -> anyhow::Result<()> {
        #[cfg(unix)]
        if let Some(action) = &self.action {
            return action.run(path, stdout);
        }
        #[cfg(not(unix))]
        let _ = path;
        let (Some(target), Some(run), Some(role)) = (&self.target, self.run, self.role) else {
            anyhow::bail!("context requires a target, run and role")
        };
        describe_context(
            &config()?,
            target,
            (run, role),
            &self.scope,
            self.with_metaphor_brief,
            stdout,
        )
    }
}

fn describe_context(
    config: &Config,
    target: &Target,
    (run, role): (RunId, Role),
    scope: &std::path::Path,
    with_metaphor_brief: bool,
    stdout: impl Write,
) -> anyhow::Result<()> {
    let selected = target.resolve(config)?;
    let store = Store::open_for_read(&config.database_path())?;
    let record = store.run(run)?;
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
        scope,
        role,
        &description,
        brief.as_deref(),
    )?;
    let snapshot = prepared.snapshot;
    #[cfg(unix)]
    let snapshot = context::Snapshot {
        instruction_conflicts: store.instruction_conflicts(run)?,
        ..snapshot
    };
    write_json(stdout, &snapshot)
}

#[cfg(unix)]
fn mark_visible(
    file: &std::path::Path,
    id: &str,
    version: u32,
    stdout: impl Write,
) -> anyhow::Result<()> {
    metaphor_factory::workflow::mark_visible(file, id, version)?;
    write_json(stdout, &json!({"marked_visible":true}))
}

#[cfg(unix)]
fn check_isolation(config: &Config, provider: &str, stdout: impl Write) -> anyhow::Result<()> {
    let worker = config
        .unattended_worker
        .as_ref()
        .ok_or(metaphor_factory::isolation::IsolationError::Required)?;
    let cancel = execution::cancellation(false)?;
    let receipt = config.providers.test_isolation(provider, worker, &cancel)?;
    write_json(stdout, &json!({"receipt":receipt}))
}

#[cfg(unix)]
fn access_check(
    config: &Config,
    policy: Option<&std::path::Path>,
    tracker: Option<&str>,
    stdout: impl Write,
) -> anyhow::Result<()> {
    metaphor_factory::safety::check()?;
    let worker = config.unattended_worker.as_ref().ok_or_else(|| anyhow::anyhow!(
                "unattended work is held: host home, credential files, sockets, and Factory state require isolation"
            ))?;
    let (context, implementation) = if let Some(path) = policy {
        let mut policy = metaphor_factory::workflow::Policy::decode_scoped(
            &read_input(path)?,
            &config.workflows,
            &config.providers,
            std::path::Path::new("."),
            "HEAD",
            None,
        )?;
        policy.verify_worker()?;
        let [entry, review] = policy.resolve_with_agents(&config.providers, &config.agents)?;
        anyhow::ensure!(
            [entry, review]
                .iter()
                .all(|e| e.adapter != metaphor_factory::model_policy::Provider::Generic),
            "use check-isolation for generic providers"
        );
        (policy.review_with_files(), entry)
    } else {
        let [entry, _] = config.providers.default_pair()?;
        (false, entry)
    };
    let cancel = execution::cancellation(false)?;
    worker.open_with_cancel(&cancel)?;
    if let Some(name) = tracker {
        use metaphor_factory::provider::Adapter;
        implementation
            .install(&metaphor_factory::spaces::Account::default())
            .verify_worker_host(
                config.state_dir(),
                &metaphor_factory::dit::Tracker::Registered(name),
                &cancel,
                config.approval.as_ref(),
            )?;
    }
    let needed = ["dedicated worktree", "scratch home"];
    let blocked = [
        "host HOME",
        "cloud credential files",
        "database credentials",
        "Git credentials",
        "signed-in host tools",
        "host sockets",
        "network hosts",
        "Factory state",
        "DIT tracker",
        "approval records",
        "key enrollment",
        "Codex sign-in",
        "Claude sign-in",
    ];
    write_json(
        stdout,
        &json!({
            "status": "isolated",
            "needed": needed,
            "blocked": blocked,
            "gates": {"location": "offline container", "needed": needed, "blocked": blocked},
            "codex": {
                "location": "host",
                "cli": ["Codex sign-in", "provider network"],
                "commands": ["minimal system tools", "Codex executable", "dedicated worktree"],
                "blocked": ["Factory state", "DIT tracker", "Claude sign-in", "/tmp", "command network"],
                "sandbox_probe": if tracker.is_some() { "passed" } else { "required before dispatch" },
            },
            "claude": {
                "location": "host",
                "cli": ["Claude sign-in", "provider network"],
                "reviewer": ["supplied review context"],
                "tools": if context { vec!["Read","Grep","Glob"] } else { vec![] },
                "blocked": [if context { "writes" } else { "file tools" }, "shell", "MCP", "browser"],
            },
        }),
    )
}

#[cfg(unix)]
fn confirm_limit(id: RunId, action: &str) -> anyhow::Result<()> {
    use std::io::BufRead;
    metaphor_factory::safety::require_operator()?;
    anyhow::ensure!(
        !action.chars().any(char::is_control),
        "invalid provider limit"
    );
    eprintln!(
        "{action} for run {}. Held work will restart from the base on the next dispatch. Type the run ID to confirm.",
        id.get()
    );
    let mut answer = String::new();
    io::BufReader::new(io::stdin().lock().take(64)).read_line(&mut answer)?;
    anyhow::ensure!(
        answer.trim_end() == id.get().to_string(),
        metaphor_factory::history::Refused::Confirmation("provider limit change was not confirmed")
    );
    Ok(())
}

fn registered(run: &Run, stdout: impl Write) -> anyhow::Result<()> {
    write_json(
        io::stderr().lock(),
        &json!({ "event": "run_registered", "run_id": run.id }),
    )?;
    write_json(stdout, run)
}

fn register(
    config: &Config,
    task: TaskRef,
    #[cfg(unix)] supersedes: Option<RunId>,
) -> Result<Run, StoreError> {
    let store = Store::open_for_write(&config.database_path())?;
    #[cfg(unix)]
    if let Some(previous) = supersedes {
        return store.register_replacement(&task, previous);
    }
    store.register(task)
}

fn show_run(config: &Config, id: RunId, stdout: impl Write) -> anyhow::Result<()> {
    let store = Store::open_for_read(&config.database_path())?;
    write_json(stdout, &remaining_cli::show(config, &store, id)?)
}

fn run_command(command: RunCommand, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    match command {
        #[cfg(unix)]
        RunCommand::Report { action } => report_cli::run(action, config, stdout),
        #[cfg(unix)]
        RunCommand::Execute(args) => execute_workflow(&args, config, stdout, false),
        #[cfg(unix)]
        RunCommand::Resume {
            id,
            confirmed_stopped,
        } => queue_cli::resume(config, id, confirmed_stopped, stdout),
        RunCommand::Register {
            tracker,
            issue,
            #[cfg(unix)]
            supersedes,
        } => {
            let run = register(
                config,
                TaskRef::new(tracker, issue)?,
                #[cfg(unix)]
                supersedes,
            )?;
            registered(&run, stdout)
        }
        RunCommand::Show { id } => show_run(config, id, stdout),
        RunCommand::Attempts { id } => {
            let store = Store::open_for_read(&config.database_path())?;
            write_json(stdout, &store.attempts(id)?)
        }
        RunCommand::Audit { id } => {
            let store = Store::open_for_read(&config.database_path())?;
            write_json(stdout, &config.audit(&store, id)?)
        }
        #[cfg(unix)]
        RunCommand::Messages { id, json } => instruction_cli::messages(id, json, config, stdout),
        #[cfg(unix)]
        RunCommand::Questions { id } => instruction_cli::questions(id, config, stdout),
        #[cfg(unix)]
        RunCommand::DecideInstruction(args) => instruction_cli::decide(&args, config, stdout),
        #[cfg(unix)]
        RunCommand::Explain(args) => explain_cli::run(&args, config, stdout),
        #[cfg(unix)]
        RunCommand::Answer(args) => answer(args, config, stdout),
        #[cfg(unix)]
        RunCommand::Finding { decision } => decide_finding(decision, config, stdout),
        #[cfg(unix)]
        RunCommand::RaiseLimit {
            id,
            scope,
            metric,
            value,
            operator,
            reason,
        } => {
            confirm_limit(
                id,
                &format!("Raise provider limit for {scope} {metric} to {value}"),
            )?;
            let store = Store::open_for_write(&config.database_path())?
                .with_limits(config.provider_limits.clone());
            store.raise_limit(id, scope, &metric, &value, &operator, &reason)?;
            write_json(stdout, &config.audit(&store, id)?.limit_raises)
        }
        #[cfg(unix)]
        RunCommand::ReleaseLimit { id } => {
            confirm_limit(id, "Release provider limit hold")?;
            let store = Store::open_for_write(&config.database_path())?;
            store.release_limit(id)?;
            write_json(stdout, &store.run(id)?)
        }
        #[cfg(unix)]
        RunCommand::Cancel { id, operator } => {
            let operator = queue_cli::operator_name(operator)?;
            let store = Store::open_for_write(&config.database_path())?;
            store.request_cancel(id, &operator)?;
            write_json(stdout, &json!({"run_id": id, "status": "cancelling"}))
        }
        #[cfg(unix)]
        RunCommand::Recover {
            id,
            confirmed_stopped,
        } => recover_run(config, id, confirmed_stopped, stdout),
        #[cfg(unix)]
        RunCommand::Integrate(args) => integration_cli::integrate(&args, config, stdout),
        #[cfg(unix)]
        RunCommand::NextSlice { id, base } => {
            let store = Store::open_for_write(&config.database_path())?;
            let next = store.next_slice(id, &base.try_into()?, config.approval.as_ref())?;
            registered(&next, stdout)
        }
        #[cfg(unix)]
        RunCommand::StopSeries { id } => {
            let store = Store::open_for_write(&config.database_path())?;
            write_json(stdout, &store.stop_series(id, config.approval.as_ref())?)
        }
        #[cfg(unix)]
        RunCommand::Approve(args) => approve(args, config, stdout),
    }
}

#[cfg(unix)]
fn recover_run(
    config: &Config,
    id: RunId,
    confirmed_stopped: bool,
    stdout: impl Write,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        confirmed_stopped,
        metaphor_factory::history::Refused::Confirmation(
            "verify that the earlier provider processes stopped before recovery"
        )
    );
    let store = Store::open_for_write(&config.database_path())?;
    let recovered = store.confirm_stopped_with_worker(id, config.unattended_worker.as_ref())?;
    write_json(
        stdout,
        &json!({"recovered": recovered, "pending_failure": store.pending_failure(id)?}),
    )
}

#[cfg(unix)]
fn decide_finding(
    command: FindingCommand,
    config: &Config,
    stdout: impl Write,
) -> anyhow::Result<()> {
    use metaphor_factory::finding_decisions::{DecisionInput, Disposition};

    let (args, disposition) = match command {
        FindingCommand::Accept(args) => (args, Disposition::Accept),
        FindingCommand::Reject(args) => (args, Disposition::Reject),
    };
    let store = Store::open_for_write(&config.database_path())?;
    let decision = store.decide_finding(
        args.id,
        &DecisionInput {
            finding: &args.finding,
            revision: &args.revision.try_into()?,
            operator: &args.operator,
            reason: &args.reason,
            disposition,
            confirmation: args.confirm_finding.as_deref(),
        },
    )?;
    write_json(
        stdout,
        &json!({
            "decision": decision,
            "follow_up": if matches!(disposition, Disposition::Accept) {
                Some("Create a follow-up DIT issue if the accepted risk should be addressed later.")
            } else { None },
        }),
    )
}

#[cfg(unix)]
fn execute_workflow(
    args: &ExecuteArgs,
    config: &Config,
    stdout: impl Write,
    terminal: bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        config.shared_dit.is_none(),
        "use queue enqueue and queue work with a shared DIT workspace"
    );
    metaphor_factory::safety::check()?;
    let prepared = execution::Prepared::read(&args.spec, config)?;
    let store =
        Store::open_for_write(&config.database_path())?.with_limits(config.provider_limits.clone());
    store.check_schedule()?;
    let cancel = execution::cancellation(terminal)?;
    let _monitor = prepared.monitor(&store, args.id, terminal);
    if store.held_result(args.id)? {
        anyhow::ensure!(
            store.queue_request(args.id)?.is_none(),
            "use queue work for queued publication"
        );
        let task = store.run(args.id)?.task;
        let tracker = metaphor_factory::dit::Tracker::Registered(task.tracker());
        if store.pending_failure(args.id)? {
            metaphor_factory::workflow::resume_failure(&store, &tracker, args.id, &cancel)?;
        } else {
            prepared.resume_review(&store, args.id, &tracker, &cancel)?;
        }
        return write_json(stdout, &store.run(args.id)?);
    }
    store.record_target(
        args.id,
        &args.spec.target.workspace,
        &args.spec.target.project,
    )?;
    match prepared.execute(&store, args.id, &cancel, None, None) {
        Ok(result)
            if store.run(args.id)?.status == metaphor_factory::run::RunStatus::ReportReady =>
        {
            write_json(
                stdout,
                &json!({"run_id":args.id,"status":"report_ready","revision":result.tested,
                "report":config.audit(&store, args.id)?.report}),
            )
        }
        Ok(result) => write_json(stdout, &result),
        Err(error)
            if matches!(
                error.downcast_ref::<metaphor_factory::workflow::WorkflowError>(),
                Some(
                    metaphor_factory::workflow::WorkflowError::PlanPending
                        | metaphor_factory::workflow::WorkflowError::NeedsInput { .. }
                )
            ) =>
        {
            write_json(stdout, &question_hold(config, &store, args.id)?)
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn question_hold(config: &Config, store: &Store, id: RunId) -> anyhow::Result<serde_json::Value> {
    let audit = config.audit(store, id)?;
    if let Some(report) = audit
        .instruction_conflicts
        .filter(context::rules::Report::pending)
    {
        return Ok(
            json!({"run_id":id,"status":audit.run.status,"hold_reason":"question","instruction_conflicts":report}),
        );
    }
    if let Some(wait) = audit.questions.last().filter(|q| q.answered_at.is_none()) {
        return Ok(
            json!({"run_id":id,"status":audit.run.status,"hold_reason":"question","question":wait}),
        );
    }
    Ok(
        json!({"run_id": id, "status": audit.run.status, "hold_reason": "question",
        "technical_plan": audit.technical_plan}),
    )
}

#[cfg(unix)]
fn read_input(path: &std::path::Path) -> anyhow::Result<Vec<u8>> {
    input_bytes(File::open(path)?)
}

#[cfg(unix)]
fn input_bytes(file: File) -> anyhow::Result<Vec<u8>> {
    let max = u64::try_from(metaphor_factory::workflow::MAX_INPUT_BYTES)?;
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        u64::try_from(bytes.len())? <= max,
        "workflow input exceeds the size limit"
    );
    Ok(bytes)
}

fn write_json(mut writer: impl Write, value: &impl Serialize) -> anyhow::Result<()> {
    serde_json::to_writer(&mut writer, value)?;
    writeln!(writer)?;
    Ok(())
}

#[cfg(unix)]
fn answer(args: AnswerArgs, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    let store = Store::open_for_write(&config.database_path())?;
    let mut text = String::new();
    if let Some(path) = &args.file {
        if path.as_os_str() == "-" {
            io::stdin().lock().take(4099).read_to_string(&mut text)?;
        } else {
            File::open(path)?.take(4099).read_to_string(&mut text)?;
        }
        if text.ends_with('\n') {
            text.pop();
            if text.ends_with('\r') {
                text.pop();
            }
        }
    }
    store.answer(
        args.id,
        &args.revision.try_into()?,
        &args.question,
        &args.operator,
        &args.option,
        args.file.as_ref().map(|_| text.as_str()),
    )?;
    write_json(stdout, &store.run(args.id)?)
}

#[cfg(unix)]
fn approve(args: ApproveArgs, config: &Config, stdout: impl Write) -> anyhow::Result<()> {
    let settings = config.approval.as_ref();
    if let Some(approval) = settings
        && args.plan.is_none()
    {
        approval.require_operator()?;
    }
    let ApproveArgs {
        id,
        revision,
        operator,
        complete_issue,
        reading,
        plan,
        reject,
    } = args;
    let operator = operator.as_str();
    let store = Store::open_for_write(&config.database_path())?;
    let revision = revision.try_into()?;
    if let Some(digest) = plan {
        return write_json(
            stdout,
            &store.decide_plan(id, &revision, &digest, operator, !reject)?,
        );
    }
    let _lease = store.lock_workflow(id)?;
    console::outcomes::before_approval(&store, id)?;
    let integration_required =
        store.integration_required(id, &integration_artifacts(config, id))?;
    anyhow::ensure!(
        !(integration_required && complete_issue),
        "this run completes DIT through run integrate"
    );
    let more = store.more_slices(id)?;
    anyhow::ensure!(
        !(more && complete_issue),
        "only the final slice can complete the issue"
    );
    let shared_slice = more && queue_cli::is_shared(&store, id)?;
    let approval = if complete_issue || integration_required || shared_slice {
        use metaphor_factory::dit::Tracker;

        let target = queue_cli::approval_target(&store, id)?;
        let task = store.run(id)?.task;
        let shared = if let Some(queue_cli::ApprovalTarget::Shared(shared)) = &target {
            Some(shared)
        } else {
            None
        };
        let (approval, publication) = store
            .approve_for_tracker_with_reading(id, revision, operator, shared, reading, settings)?;
        if !publication.published {
            let tracker = match &target {
                Some(queue_cli::ApprovalTarget::Local(path)) => Tracker::Checkout(path),
                Some(queue_cli::ApprovalTarget::Shared(shared)) => Tracker::Shared(shared),
                None => Tracker::Registered(task.tracker()),
            };
            metaphor_factory::safety::check()?;
            tracker.publish_run_approval(
                task.issue(),
                &publication.issue,
                &publication.key,
                &approval,
                complete_issue,
                metaphor_factory::presence::Check {
                    store: &store,
                    run: id,
                    settings,
                },
            )?;
            if complete_issue {
                store.record_fault_fix(id)?;
            }
            store.record_publication(id, &publication.key)?;
        }
        approval
    } else {
        anyhow::ensure!(
            !queue_cli::is_shared(&store, id)?,
            "shared queue approval requires --complete-issue"
        );
        store.approve_with_reading(id, revision, operator, reading, settings)?
    };
    write_json(stdout, &approval)
}

#[cfg(unix)]
fn integration_artifacts(config: &Config, id: RunId) -> PathBuf {
    config
        .state_dir()
        .join("artifacts")
        .join(format!("run-{}", id.get()))
}

#[cfg(unix)]
fn publish_integration(
    store: &Store,
    id: RunId,
    config: &Config,
    document: &metaphor_factory::workflow::Policy,
    policy: &metaphor_factory::integration::IntegrationPolicy,
    operator: Option<&str>,
    change_set: Option<&metaphor_factory::change_set::Delivery<'_>>,
) -> anyhow::Result<metaphor_factory::integration::IntegrationReceipt> {
    use metaphor_factory::{dit::Tracker, integration::PullRequestState};

    let target = if policy.target_moved.is_some()
        || policy.mode == metaphor_factory::integration::Mode::PullRequest
        || queue_cli::is_shared(store, id)?
    {
        queue_cli::approval_target(store, id)?
    } else {
        None
    };
    let tracker = target.as_ref().map(|location| match location {
        queue_cli::ApprovalTarget::Local(path) => Tracker::Checkout(path),
        queue_cli::ApprovalTarget::Shared(shared) => Tracker::Shared(shared),
    });
    let options = metaphor_factory::integration::Options {
        tracker: tracker.as_ref(),
        worker: config.unattended_worker.as_ref(),
        operator,
        change_set,
    };
    let result = store.integrate_with_options(
        id,
        document,
        &integration_artifacts(config, id),
        options,
        config.approval.as_ref(),
    );
    if matches!(
        result,
        Err(metaphor_factory::integration::IntegrationError::Conflict)
    ) {
        store.integration_conflict(id, true)?;
    }
    let receipt = result?;
    store.integration_conflict(id, false)?;
    if let Some(pr) = &receipt.pull_request {
        let task = store.run(id)?.task;
        let tracker = tracker.unwrap_or_else(|| Tracker::Registered(task.tracker()));
        metaphor_factory::safety::check()?;
        let complete = policy.complete_on_merge
            && matches!(pr.state, PullRequestState::Merged)
            && !store.more_slices(id)?;
        tracker.publish_integration(
            task.issue(),
            &receipt,
            complete,
            metaphor_factory::presence::Check {
                store,
                run: id,
                settings: config.approval.as_ref(),
            },
        )?;
        if complete {
            store.record_fault_fix(id)?;
        }
    }
    Ok(receipt)
}
