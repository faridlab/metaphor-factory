//! An explicitly scoped, local standard I/O server.
use crate::Config;
use anyhow::{Result, ensure};
use metaphor_factory::{
    history::{self, McpCall, McpCounts, Refused},
    spaces,
};
use std::{
    collections::VecDeque,
    io::Write,
    path::{Path, PathBuf},
    time::Instant,
};

pub(crate) mod draft;
mod protocol;
mod response;
mod tools;

type Project = (String, String);

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Answer MCP requests until the client closes standard input.
    Serve {
        #[arg(
            long,
            value_name = "WORKSPACE/PROJECT",
            required_unless_present = "all_projects",
            conflicts_with = "all_projects"
        )]
        project: Vec<String>,
        #[arg(long)]
        all_projects: bool,
    },
}

fn project(value: &str) -> Option<Project> {
    let (workspace, name) = value.split_once('/')?;
    (!workspace.is_empty() && !name.is_empty()).then(|| (workspace.to_owned(), name.to_owned()))
}

impl Config {
    pub(crate) fn includes_project(&self, pair: Option<&Project>) -> bool {
        self.read_projects
            .as_ref()
            .is_none_or(|scope| pair.is_some_and(|p| scope.contains(p)))
    }
}

fn known(config: &Config, pair: &Project) -> Result<bool> {
    if let Some(workspace) = config.workspaces.get(&pair.0)
        && workspace
            .environment_names()
            .any(|env| workspace.select(&pair.1, env).is_ok())
    {
        return Ok(true);
    }
    let store = spaces::read(&config.database_path())?;
    Ok(spaces::registrations(store.as_ref())?
        .iter()
        .any(|s| s.target.workspace == pair.0 && s.target.project == pair.1))
}

fn outside_worker() -> Result<()> {
    if std::env::var_os("CODEX_SANDBOX").is_some() {
        return Err(
            Refused::Policy("The MCP server cannot run inside an agent sandbox".into()).into(),
        );
    }
    Ok(())
}

// Resolve existing ancestors too, so creating the state directory later
// does not allow a symlink to redirect the session.
fn location(path: &Path) -> std::io::Result<PathBuf> {
    match path.canonicalize() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(error);
            };
            Ok(location(parent)?.join(name))
        }
        result => result,
    }
}

struct Server<'a> {
    path: &'a Path,
    state: PathBuf,
    database: PathBuf,
    scope: Option<Vec<Project>>,
    counts: McpCounts,
    recent: VecDeque<Instant>,
}

pub(crate) fn run(action: Action, path: &Path, stdout: impl Write) -> Result<()> {
    outside_worker()?;
    let config = Config::load(path)?;
    let Action::Serve {
        project: requested,
        all_projects,
    } = action;
    let mut scope = Vec::new();
    for name in requested {
        let pair = project(&name).ok_or_else(|| anyhow::anyhow!("Expected WORKSPACE/PROJECT"))?;
        ensure!(
            known(&config, &pair)?,
            "Unknown project {name:?}. Check the workspace or registered space."
        );
        scope.push(pair);
    }
    let state = location(config.state_dir())?;
    let mut server = Server {
        path,
        database: state.join(
            config
                .database_path()
                .file_name()
                .expect("database has a name"),
        ),
        state,
        scope: (!all_projects).then_some(scope),
        counts: McpCounts::default(),
        recent: VecDeque::new(),
    };
    std::panic::set_hook(Box::new(|_| {
        let _ = writeln!(
            std::io::stderr(),
            "Factory could not complete an MCP request."
        );
    }));
    protocol::serve(&mut server, stdout)?;
    if history::record_mcp(
        &server.database,
        &mut server.counts,
        &mut McpCall::default(),
        |_, _| Ok(()),
    )
    .is_err()
    {
        let _ = writeln!(std::io::stderr(), "Some MCP calls could not be counted.");
    }
    Ok(())
}
