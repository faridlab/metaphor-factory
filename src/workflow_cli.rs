use std::io::Write;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use metaphor_factory::store::Store;
use metaphor_factory::workflow::definition::{self, Catalogue, File};

use crate::{Config, read_input, write_json};

#[derive(Subcommand)]
pub(crate) enum Action {
    /// List available workflow identities.
    List,
    /// Show a definition and its SHA-256.
    Show {
        id: String,
        /// Write the original file to stdout, preserving whitespace and line endings.
        #[arg(long)]
        raw: bool,
    },
    /// Validate a draft and print its difference from the catalogue file.
    EditCheck {
        id: String,
        path: PathBuf,
        #[arg(long)]
        policy: Option<PathBuf>,
    },
    /// Check one candidate file or the entire catalogue.
    Check {
        path: Option<PathBuf>,
        #[arg(long)]
        policy: Option<PathBuf>,
    },
}

pub(crate) fn run(action: Action, config: &Path, mut stdout: impl Write) -> anyhow::Result<()> {
    let config = config
        .try_exists()?
        .then(|| Config::load(config))
        .transpose()?;
    let catalogue = Catalogue::load(config.as_ref().map_or(&[], |c| c.workflows.as_slice()))?;
    let defaults = metaphor_factory::registry::Registry::default();
    let registry = config.as_ref().map_or(&defaults, |c| &c.providers);
    let agents = config.as_ref().map_or(&[][..], |c| c.agents.as_slice());
    match action {
        Action::List => write_json(
            stdout,
            &catalogue.files().map(File::summary).collect::<Vec<_>>(),
        ),
        Action::Show { id, raw } => {
            let file = catalogue.get(&id)?;
            if raw {
                stdout.write_all(file.source().as_bytes())?;
                Ok(())
            } else {
                write_json(stdout, &file.show())
            }
        }
        Action::EditCheck { id, path, policy } => {
            let original = catalogue.get(&id)?;
            let draft = File::candidate(&path)?;
            let bytes = policy.as_deref().map(read_input).transpose()?;
            draft.check(bytes.as_deref(), registry, agents)?;
            difference(original.source(), draft.source(), stdout)
        }
        Action::Check { path, policy } => {
            let policy = policy.as_deref().map(read_input).transpose()?;
            let checked = if let Some(path) = path {
                vec![File::candidate(&path)?.check(policy.as_deref(), registry, agents)?]
            } else {
                catalogue.check(policy.as_deref(), registry, agents)?
            };
            write_json(stdout, &serde_json::json!({"checked":checked}))
        }
    }
}

#[derive(clap::Args)]
pub(crate) struct Preview {
    #[arg(long)]
    policy: PathBuf,
    /// Task file for matching solutions when the policy enables them.
    #[arg(long)]
    task: Option<PathBuf>,
    /// Repository used to count the routing scope.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    #[arg(long, default_value = "HEAD")]
    base: String,
    /// Preview a catalogue ID or candidate file without running it.
    #[arg(long)]
    workflow: Option<String>,
    /// Show variable names filtered from the current shell for each check.
    #[arg(long)]
    check_environment: bool,
}

pub(crate) fn plan(args: &Preview, config: &Path, stdout: impl Write) -> anyhow::Result<()> {
    let config = config
        .try_exists()?
        .then(|| Config::load(config))
        .transpose()?;
    let imports = config.as_ref().map_or(&[][..], |c| c.workflows.as_slice());
    let defaults = metaphor_factory::registry::Registry::default();
    let registry = config.as_ref().map_or(&defaults, |c| &c.providers);
    let agents = config.as_ref().map_or(&[][..], |c| c.agents.as_slice());
    let worker = config
        .as_ref()
        .and_then(|c| c.unattended_worker.as_ref())
        .map(metaphor_factory::isolation::WorkerConfig::limits);
    let catalogue;
    let file;
    let candidate = match args.workflow.as_deref() {
        Some(name) => {
            catalogue = Catalogue::load(imports)?;
            match catalogue.get(name) {
                Ok(selected) => Some(selected),
                Err(_) if Path::new(name).try_exists()? => {
                    file = match File::candidate(Path::new(name)) {
                        Err(metaphor_factory::workflow::WorkflowError::Definition(_, report)) => {
                            return write_json(stdout, &report);
                        }
                        result => result?,
                    };
                    Some(&file)
                }
                Err(error) => return Err(error.into()),
            }
        }
        None => None,
    };
    let (mut plan, target) = definition::preview_with_rules(
        &read_input(&args.policy)?,
        candidate,
        imports,
        registry,
        agents,
        (worker, args.check_environment),
        (
            &args.root,
            &args.base,
            Config::preview_rules(config.as_ref(), &args.root)?,
        ),
    )?;
    if let Some(warning) = plan["review_access"]["warnings"][0].as_str() {
        review_access_warning(warning, None);
    }
    if let Some(warnings) = plan["planning_warnings"].as_array() {
        for warning in warnings {
            let event = serde_json::json!({"event":"planning_warning","warning":warning});
            metaphor_factory::commands::diagnostic(event.to_string());
        }
    }
    let Some(target) = target else {
        return write_json(stdout, &plan);
    };
    let empty = metaphor_factory::limits::Limits::new();
    let limits = config.as_ref().map_or(&empty, |c| &c.provider_limits);
    let store = history(config.as_ref());
    let source = store.as_ref().map_err(|reason| *reason);
    plan["estimate"] = target.estimate(source, limits, registry);
    if plan["context"]["solutions"] == true
        && plan["implementation_attempts"] != 0
        && let Some(config) = config
        && config.database_path().try_exists()?
    {
        let store = Store::open_for_read(&config.database_path())?;
        let task = args
            .task
            .as_deref()
            .map(read_input)
            .transpose()?
            .unwrap_or_default();
        let paths: Vec<PathBuf> = serde_json::from_value(plan["write_paths"].clone())?;
        let suggestions = store.suggestions(&args.root, &String::from_utf8(task)?, &paths)?;
        if !suggestions.is_empty() {
            plan["solutions"] = serde_json::to_value(suggestions)?;
            return write_json(crate::console::Terminal(stdout), &plan);
        }
    }
    write_json(stdout, &plan)
}

pub(crate) fn review_access_warning(warning: &str, run: Option<metaphor_factory::run::RunId>) {
    let mut event = serde_json::json!({"event":"review_access_warning","warning":warning});
    if let Some(run) = run {
        event["run_id"] = serde_json::json!(run);
    }
    metaphor_factory::commands::diagnostic(event.to_string());
}

fn history(config: Option<&Config>) -> Result<Store, &'static str> {
    let path = config
        .ok_or("No operator configuration is available.")?
        .database_path();
    let error = "Could not read the run history.";
    if !path.try_exists().map_err(|_| error)? {
        return Err("No run history exists yet.");
    }
    Store::open_for_read(&path).map_err(|_| error)
}

// One unified hunk keeps memory linear even for a draft with thousands of blank lines.
fn difference(before: &str, after: &str, mut out: impl Write) -> anyhow::Result<()> {
    if before == after {
        return Ok(());
    }
    let old: Vec<_> = before.split_inclusive('\n').collect();
    let new: Vec<_> = after.split_inclusive('\n').collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let range = |lines: &[&str]| {
        let count = lines.len() - prefix - suffix;
        format!("{},{count}", prefix + usize::from(count != 0))
    };
    writeln!(
        out,
        "--- catalogue\n+++ draft\n@@ -{} +{} @@",
        range(&old),
        range(&new)
    )?;
    for (sign, lines) in [('-', old), ('+', new)] {
        for line in &lines[prefix..lines.len() - suffix] {
            write!(out, "{sign}{line}")?;
            if !line.ends_with('\n') {
                writeln!(out, "\n\\ No newline at end of file")?;
            }
        }
    }
    Ok(())
}
