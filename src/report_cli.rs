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
    /// Show the current evidence table for a rewrite list.
    Progress { id: RunId },
    /// Authorize one registered removal run at an integrated base.
    ApproveRemoval {
        id: RunId,
        #[arg(long)]
        run: RunId,
        #[arg(long)]
        hash: String,
        #[arg(long)]
        base: String,
        #[arg(long)]
        operator: String,
    },
    /// Approve the exact product plan or rewrite list shown by the local report.
    Approve {
        id: RunId,
        #[arg(long)]
        hash: String,
        #[arg(long)]
        operator: String,
        #[arg(long)]
        change: Vec<String>,
        #[arg(long)]
        drop: Vec<String>,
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
    if let Action::Progress { id } = action {
        return progress(&Store::open_for_read(&path)?, id, stdout);
    }
    let store = config.limited_store(Store::open_for_write(&path)?)?;
    let id = match action {
        Action::Show { .. } | Action::Progress { .. } => unreachable!(),
        Action::ApproveRemoval {
            id,
            run,
            hash,
            base,
            operator,
        } => {
            metaphor_factory::safety::require_operator()?;
            store.approve_removal(
                id,
                run,
                &hash,
                &base.try_into()?,
                &operator,
                config.approval.as_ref(),
            )?;
            return write_json(
                stdout,
                &serde_json::json!({"report":id,"removal_run":run,"hash":hash}),
            );
        }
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
        Action::Approve {
            id,
            hash,
            operator,
            change,
            drop,
        } => {
            metaphor_factory::safety::require_operator()?;
            if store.local_report(id)?["kind"] == "rewrite" {
                store.approve_rewrite(id, &hash, &operator, &change, &drop)?;
            } else {
                ensure!(
                    change.is_empty() && drop.is_empty(),
                    "change and drop require a rewrite report"
                );
                store.approve_product(id, &hash, &operator)?;
            }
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
        Action::CreateIssues { id } => return create_issues(&store, id, stdout),
        Action::Recheck {
            id,
            finding,
            revision,
            policy,
        } => {
            let summary = recheck(&store, config, id, finding, revision, &policy)?;
            return write_json(stdout, &summary);
        }
    };
    write_json(stdout, &config.audit(&store, id)?.report)
}

fn create_issues(store: &Store, id: RunId, stdout: impl Write) -> Result<()> {
    let task = store.run(id)?.task;
    let target = approval_target(store, id)?;
    let tracker = match &target {
        Some(ApprovalTarget::Shared(shared)) => Tracker::Shared(shared),
        Some(ApprovalTarget::Local(path)) => Tracker::Checkout(path),
        None => Tracker::Registered(task.tracker()),
    };
    write_json(stdout, &store.create_report_issues(id, &tracker)?)
}

fn advance(store: &Store, id: RunId, path: &std::path::Path, config: &Config) -> Result<()> {
    let mut policy = Policy::decode_with_workflows(&read_input(path)?, &config.workflows)?;
    policy.bind_workspace(store.report_rules(id)?)?;
    let [author, critic] = policy.resolve_with_agents(&config.providers, &config.agents)?;
    let task = store.run(id)?.task;
    let target = approval_target(store, id)?;
    let tracker = match &target {
        Some(ApprovalTarget::Shared(shared)) => Tracker::Shared(shared),
        Some(ApprovalTarget::Local(path)) => Tracker::Checkout(path),
        None => Tracker::Registered(task.tracker()),
    };
    let cancel = execution::cancellation(true)?;
    let checker = config.checker(&cancel);
    let account = metaphor_factory::spaces::Account::for_run(store, id)?;
    store.continue_product(
        id,
        &policy,
        &tracker,
        (
            &mut author.install_for_report(&account, &checker),
            &mut critic.install_for_report(&account, &checker),
        ),
        &cancel,
    )
}

#[derive(clap::Args)]
pub(crate) struct Comparison {
    #[arg(long)]
    old: String,
    #[arg(long)]
    new: String,
    #[arg(long)]
    fixture: PathBuf,
    #[arg(long)]
    sha256: String,
}

impl Comparison {
    pub(crate) fn run(&self, mut stdout: impl Write) -> Result<()> {
        metaphor_factory::workflow::compare_fixture(
            &std::env::current_dir()?,
            &self.old,
            &self.new,
            &self.fixture,
            &self.sha256,
        )?;
        writeln!(stdout, "Exit code, stdout and stderr match")?;
        Ok(())
    }
}

fn progress(store: &Store, id: RunId, mut out: impl Write) -> Result<()> {
    let table = store.rewrite_progress(id)?;
    writeln!(out, "ID\tSTATUS\tRUN\tREVISION\tCRITERION")?;
    for row in table["items"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}",
            row["id"].as_str().unwrap_or_default(),
            row["status"].as_str().unwrap_or_default(),
            row["run"]
                .as_i64()
                .map_or_else(|| "-".into(), |n| n.to_string()),
            row["revision"].as_str().unwrap_or("-"),
            row["criterion"].as_str().unwrap_or_default()
        )?;
    }
    writeln!(
        out,
        "{} proven, {} decided, {} open",
        table["proven"], table["decided"], table["open"]
    )?;
    for receipt in table["removals"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "Removal run {} approved by {} at {} for {}",
            receipt["run"], receipt["operator"], receipt["at"], receipt["base"]
        )?;
    }
    Ok(())
}

fn recheck(
    store: &Store,
    config: &Config,
    id: RunId,
    finding: u32,
    revision: String,
    policy: &std::path::Path,
) -> Result<serde_json::Value> {
    let mut policy = Policy::decode_with_workflows(&read_input(policy)?, &config.workflows)?;
    policy.bind_workspace(store.report_rules(id)?)?;
    let [_, review] = policy.resolve_with_agents(&config.providers, &config.agents)?;
    let cancel = execution::cancellation(true)?;
    let checker = config.checker(&cancel);
    let account = metaphor_factory::spaces::Account::for_run(store, id)?;
    let fixed = store.recheck_report(
        id,
        finding,
        &revision.try_into()?,
        &policy,
        &mut review.install_for_report(&account, &checker),
        &cancel,
    )?;
    let mut summary = config.audit(store, id)?.report.unwrap_or_default();
    summary["recheck"] = serde_json::json!({
        "finding": finding, "fixed": fixed, "status": if fixed { "fixed" } else { "open" }
    });
    Ok(summary)
}
