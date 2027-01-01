use std::io::Write;
use std::path::PathBuf;

use anyhow::{Result, ensure};
use metaphor_factory::{dit::Tracker, run::RunId, store::Store, workflow::Policy};

use crate::{
    Config, execution,
    queue_cli::{ApprovalTarget, approval_target},
    read_input, write_json,
};

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Display private evidence and owner actions locally.
    Show { id: RunId },
    /// Accept one option or reject the proposal permanently.
    Decide {
        id: RunId,
        #[arg(long, required_unless_present = "reject", conflicts_with = "reject")]
        accept: Option<String>,
        #[arg(long)]
        reject: bool,
        #[arg(long)]
        operator: String,
        #[arg(long)]
        reason: String,
    },
    /// Answer the current product questions in order and request a fresh proposal.
    Answer {
        id: RunId,
        #[arg(long)]
        policy: PathBuf,
        #[arg(long)]
        hash: String,
        #[arg(long)]
        operator: String,
        #[arg(long, required = true)]
        answer: Vec<String>,
    },
    /// Retry a product call after answers were saved.
    Continue {
        id: RunId,
        #[arg(long)]
        policy: PathBuf,
    },
    /// Approve the exact product plan shown by the local report.
    Approve {
        id: RunId,
        #[arg(long)]
        hash: String,
        #[arg(long)]
        operator: String,
    },
    /// Write approved product task and policy files without replacing existing files.
    Export {
        id: RunId,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        allow_repository: bool,
    },
    /// Create missing backlog issues for accepted tasks or open findings.
    CreateIssues { id: RunId },
    /// Review a single open finding at a later clean HEAD.
    Recheck {
        id: RunId,
        #[arg(long)]
        finding: u32,
        #[arg(long)]
        revision: String,
        /// The original audit policy, including its original revision.
        #[arg(long)]
        policy: PathBuf,
    },
}

pub(crate) fn run(action: Action, config: &Config, stdout: impl Write) -> Result<()> {
    let path = config.database_path();
    if let Action::Show { id } = action {
        return write_json(stdout, &Store::open_for_read(&path)?.local_report(id)?);
    }
    let store = Store::open_for_write(&path)?.with_limits(config.provider_limits.clone());
    let id = match action {
        Action::Show { .. } => unreachable!(),
        Action::Decide {
            id,
            accept,
            reject,
            operator,
            reason,
        } => {
            ensure!(reject != accept.is_some(), "choose --accept or --reject");
            store.decide_report(id, accept.as_deref(), &operator, &reason)?;
            id
        }
        Action::Approve { id, hash, operator } => {
            metaphor_factory::safety::require_operator()?;
            store.approve_product(id, &hash, &operator)?;
            id
        }
        Action::Export {
            id,
            output,
            allow_repository,
        } => {
            return write_json(
                stdout,
                &store.export_product(id, &output, allow_repository)?,
            );
        }
        Action::Answer {
            id,
            policy,
            hash,
            operator,
            answer,
        } => {
            metaphor_factory::safety::require_operator()?;
            store.answer_product(id, &hash, &operator, &answer)?;
            advance(&store, id, &policy, config)?;
            id
        }
        Action::Continue { id, policy } => {
            advance(&store, id, &policy, config)?;
            id
        }
        Action::CreateIssues { id } => {
            let task = store.run(id)?.task;
            let target = approval_target(&store, id)?;
            let tracker = match &target {
                Some(ApprovalTarget::Shared(shared)) => Tracker::Shared(shared),
                Some(ApprovalTarget::Local(path)) => Tracker::Checkout(path),
                None => Tracker::Registered(task.tracker()),
            };
            return write_json(stdout, &store.create_report_issues(id, &tracker)?);
        }
        Action::Recheck {
            id,
            finding,
            revision,
            policy,
        } => {
            let mut policy =
                Policy::decode_with_workflows(&read_input(&policy)?, &config.workflows)?;
            let [_, review] = policy.resolve_with_agents(&config.providers, &config.agents)?;
            let cancel = execution::cancellation(true)?;
            let fixed = store.recheck_report(
                id,
                finding,
                &revision.try_into()?,
                &policy,
                &mut review.install(),
                &cancel,
            )?;
            let mut summary = store.audit(id)?.report.unwrap_or_default();
            summary["recheck"] = serde_json::json!({
                "finding": finding, "fixed": fixed, "status": if fixed { "fixed" } else { "open" }
            });
            return write_json(stdout, &summary);
        }
    };
    write_json(stdout, &store.audit(id)?.report)
}

fn advance(store: &Store, id: RunId, path: &std::path::Path, config: &Config) -> Result<()> {
    let mut policy = Policy::decode_with_workflows(&read_input(path)?, &config.workflows)?;
    let [author, critic] = policy.resolve_with_agents(&config.providers, &config.agents)?;
    let task = store.run(id)?.task;
    let target = approval_target(store, id)?;
    let tracker = match &target {
        Some(ApprovalTarget::Shared(shared)) => Tracker::Shared(shared),
        Some(ApprovalTarget::Local(path)) => Tracker::Checkout(path),
        None => Tracker::Registered(task.tracker()),
    };
    let cancel = execution::cancellation(true)?;
    store.continue_product(
        id,
        &policy,
        &tracker,
        (&mut author.install(), &mut critic.install()),
        &cancel,
    )
}
