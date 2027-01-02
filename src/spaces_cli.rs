use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use metaphor_factory::{
    isolation::IsolationError,
    spaces::{self, Registration},
    store::Store,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    Config, Target,
    console::Terminal,
    queue_cli::operator_name,
    workspace::{self, ProjectSource, Selection, WorkspaceConfig},
    write_json,
};

#[derive(Subcommand)]
pub(super) enum Command {
    /// Manage clients and personal work.
    Workspace {
        #[command(subcommand)]
        action: Workspace,
    },
    /// Detect, register and connect Git checkouts.
    Space {
        #[command(subcommand)]
        action: Space,
    },
}

#[derive(Subcommand)]
pub(super) enum Workspace {
    Add {
        name: String,
        #[arg(long, required_unless_present = "own", conflicts_with = "own")]
        client: Option<String>,
        #[arg(long)]
        own: bool,
        #[arg(long)]
        operator: Option<String>,
    },
    List,
    Show {
        name: String,
    },
    Remove {
        name: String,
        #[arg(long)]
        operator: Option<String>,
    },
}

#[derive(Args)]
pub(super) struct Add {
    path: PathBuf,
    #[arg(long)]
    workspace: String,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    project: Option<String>,
    #[arg(long, conflicts_with = "no_tracker")]
    tracker: Option<String>,
    #[arg(long)]
    no_tracker: bool,
    #[arg(long, default_value = "local")]
    environment: String,
    #[arg(long)]
    operator: Option<String>,
}

#[derive(Args)]
pub(super) struct SignIn {
    key: String,
    #[arg(required_unless_present_any=["clear","machine"],conflicts_with_all=["clear","machine"])]
    folder: Option<String>,
    #[arg(long, conflicts_with = "clear")]
    machine: bool,
    #[arg(long)]
    clear: bool,
    #[arg(long)]
    operator: Option<String>,
}

impl SignIn {
    fn apply(self, store: &Store, out: impl Write) -> Result<()> {
        ensure!(
            self.folder.as_deref() != Some("machine"),
            "Use --machine for the machine account"
        );
        let value = if self.machine {
            Some("machine")
        } else {
            self.folder.as_deref()
        };
        write_json(
            out,
            &spaces::set_sign_in(store, &self.key, value, &operator_name(self.operator)?)?,
        )
    }
}

#[derive(Args)]
pub(super) struct Connect {
    from: String,
    to: String,
    #[arg(long)]
    reason: String,
    /// File or directory in the used repository. Repeat to replace the whole list.
    #[arg(long, value_name = "PATH")]
    contract: Vec<String>,
    #[arg(long)]
    share_memory: bool,
    #[arg(long)]
    share_sign_in: bool,
    #[arg(long)]
    operator: Option<String>,
}

impl Connect {
    fn apply(self, config: &Config, store: &Store, out: impl Write) -> Result<()> {
        let terms = spaces::Terms {
            reason: Some(&self.reason),
            share_memory: self.share_memory,
            share_sign_in: self.share_sign_in,
            contracts: &self.contract,
        };
        let missing = spaces::connect(
            store,
            &self.from,
            &self.to,
            terms,
            &operator_name(self.operator)?,
        )?;
        let (workspace, name) = self
            .from
            .split_once('/')
            .context("expected WORKSPACE/SPACE")?;
        show_connection(
            config,
            workspace,
            self.share_sign_in.then_some(name),
            (!self.contract.is_empty()).then_some(missing.as_slice()),
            out,
        )
    }
}

#[derive(Subcommand)]
pub(super) enum Space {
    /// Show the workspace and repository rules for this space.
    Rules {
        key: String,
    },
    Detect {
        path: PathBuf,
    },
    Add(Add),
    List {
        #[arg(long)]
        workspace: Option<String>,
    },
    Show {
        key: String,
    },
    Move {
        key: String,
        path: PathBuf,
        #[arg(long)]
        same_project: bool,
        #[arg(long)]
        operator: Option<String>,
    },
    Remove {
        key: String,
        #[arg(long)]
        forget_moved_history: bool,
        #[arg(long)]
        operator: Option<String>,
    },
    SignIn(SignIn),
    Connect(Connect),
    /// List open contract warnings across workspaces.
    Warnings {
        /// Include acknowledged warnings.
        #[arg(long)]
        all: bool,
    },
    /// Mark one contract warning as seen.
    Acknowledge {
        id: i64,
        #[arg(long)]
        operator: Option<String>,
    },
    Disconnect {
        from: String,
        to: String,
        #[arg(long)]
        operator: Option<String>,
    },
}

fn overview(config: &Config) -> Result<spaces::Overview> {
    let store = spaces::read(&config.database_path())?.map(|s| {
        s.with_workspace_limits(config.workspace_limits.clone())
            .with_workspace_rules(&config.workspace_rules)
    });
    let mut view = spaces::overview(
        store.as_ref(),
        spaces::Sources {
            settings: config.approval.as_ref(),
            limits: &config.provider_limits,
            providers: &config.providers,
        },
    )?;
    if store.is_none() {
        view.unknown_limits = config.workspace_limits.keys().cloned().collect();
        view.unknown_rules = config.workspace_rules.keys().cloned().collect();
    }
    if !config.workspace_rules.is_empty() {
        view.separation.rules = "inherited_from_workspace";
    }
    Ok(view)
}

fn show_workspace(config: &Config, name: &str, out: impl Write) -> Result<()> {
    show_connection(config, name, None, None, out)
}

fn show_connection(
    config: &Config,
    name: &str,
    shared: Option<&str>,
    missing: Option<&[String]>,
    out: impl Write,
) -> Result<()> {
    let mut group = overview(config)?
        .workspaces
        .into_iter()
        .find(|w| w.name == name)
        .context("unknown workspace")?;
    group.rules = config.rules_summary(name);
    if shared.is_none() && missing.is_none() {
        return write_json(out, &group);
    }
    let mut result = serde_json::to_value(&group)?;
    if let Some(paths) = missing {
        result["contracts_not_found"] = json!(paths);
    }
    if let Some(space) = shared {
        let source = group
            .spaces
            .iter()
            .find(|s| s.name == space)
            .context("unknown space")?;
        result["sign_in_setup"] = source.sign_in.setup();
    }
    write_json(out, &result)
}

pub(super) fn run(command: Command, config: &Config, out: impl Write) -> Result<()> {
    let out = Terminal(out);
    let open = || Store::open_for_write(&config.database_path());
    let action = match command {
        Command::Workspace { action } => action,
        Command::Space { action } => return space_command(action, config, out),
    };
    match action {
        Workspace::List => {
            let mut view = overview(config)?;
            for group in &mut view.workspaces {
                group.rules = config.rules_summary(&group.name);
            }
            write_json(out, &view)
        }
        Workspace::Show { name } => show_workspace(config, &name, out),
        Workspace::Add {
            name,
            client,
            operator,
            ..
        } => {
            spaces::add_workspace(
                &open()?,
                &name,
                client.as_deref(),
                &operator_name(operator)?,
            )?;
            show_workspace(config, &name, out)
        }
        Workspace::Remove { name, operator } => {
            let store = open()?
                .with_workspace_limits(config.workspace_limits.clone())
                .with_workspace_rules(&config.workspace_rules);
            spaces::remove_workspace(&store, &name, &operator_name(operator)?)?;
            write_json(out, &json!({"action":"workspace-remove"}))
        }
    }
}

fn removal_notice(config: &Config, key: &str, retained: Option<String>) -> Value {
    let mut result = json!({"action":"space-remove"});
    if let Some((name, _)) = key.split_once('/')
        && config.workspace_limits.contains_key(name)
    {
        result["workspace_limits"] = format!("Earlier calls still count toward workspace {name}, but its limits no longer apply to new calls from this folder.").into();
    }
    if let Some(message) = retained {
        result["retained"] = message.into();
    }
    result
}

fn space_command(action: Space, config: &Config, out: impl Write) -> Result<()> {
    let registrations = || spaces::registrations(spaces::read(&config.database_path())?.as_ref());
    let open = || Store::open_for_write(&config.database_path());
    let list = || overview(config).map(|view| view.workspaces.into_iter().flat_map(|w| w.spaces));
    let key = match action {
        Space::List { workspace } => {
            let rows = list()?
                .filter(|s| workspace.as_ref().is_none_or(|name| name == &s.workspace))
                .collect::<Vec<_>>();
            return write_json(out, &rows);
        }
        Space::Rules { key } => return config.show_space_rules(&key, out),
        Space::Show { key } => key,
        Space::Detect { path } => {
            return write_json(out, &detect(config, &registrations()?, &path, None, None)?);
        }
        Space::Add(args) => {
            let entry = add(config, &registrations()?, &args)?;
            let key = entry.key();
            spaces::save(&open()?, entry, None, false, &operator_name(args.operator)?)?;
            key
        }
        Space::Move {
            key,
            path,
            same_project,
            operator,
        } => {
            let all = registrations()?;
            let old = all
                .iter()
                .find(|s| s.key() == key)
                .context("unknown space")?;
            let entry = relocate(config, old, &path)?;
            spaces::save(
                &open()?,
                entry,
                Some(old),
                same_project,
                &operator_name(operator)?,
            )?;
            key
        }
        Space::SignIn(args) => return args.apply(&open()?, out),
        Space::Remove {
            key,
            forget_moved_history,
            operator,
        } => {
            let retained = spaces::remove(
                &open()?,
                &key,
                forget_moved_history,
                &operator_name(operator)?,
            )?;
            let result = removal_notice(config, &key, retained);
            return write_json(out, &result);
        }
        Space::Connect(args) => return args.apply(config, &open()?, out),
        Space::Warnings { all } => {
            let store = spaces::read(&config.database_path())?;
            return write_json(out, &spaces::warnings(store.as_ref(), all)?);
        }
        Space::Acknowledge { id, operator } => {
            let warning = spaces::acknowledge(&open()?, id, &operator_name(operator)?)?;
            return write_json(out, &warning);
        }
        Space::Disconnect { from, to, operator } => {
            spaces::connect(
                &open()?,
                &from,
                &to,
                spaces::Terms::default(),
                &operator_name(operator)?,
            )?;
            return write_json(out, &json!({"action":"space-disconnect"}));
        }
    };
    let row = list()?
        .find(|s| format!("{}/{}", s.workspace, s.name) == key)
        .context("unknown space")?;
    write_json(out, &row)
}

pub(super) fn resolve(config: &Config, target: &Target) -> Result<Selection> {
    let configured = config
        .workspaces
        .get(&target.workspace)
        .map(|w| w.select(&target.project, &target.environment));
    let store = spaces::read(&config.database_path())?;
    let all = spaces::registrations(store.as_ref())?;
    let selected = match configured {
        Some(Ok(selection)) => selection,
        result => {
            let named = spaces::guard_target(&all, &target.workspace, &target.project, None)
                .map_err(|error| IsolationError::Space(error.to_string()))?;
            if let Some(Err(error)) = result {
                if let Some(space) = named
                    && !matches!(error, workspace::WorkspaceError::UnknownEnvironment(_))
                {
                    return Err(IsolationError::Space(format!(
                        "Check the configured target or use space move {} NEWPATH: {error}",
                        space.key()
                    ))
                    .into());
                }
                return Err(error.into());
            }
            let space = named.ok_or_else(|| {
                workspace::WorkspaceError::UnknownWorkspace(target.workspace.clone())
            })?;
            select(space, target)?
        }
    };
    spaces::guard_target(
        &all,
        &target.workspace,
        &target.project,
        Some(&selected.project_root),
    )
    .map_err(|error| IsolationError::Space(error.to_string()))?;
    Ok(selected)
}

fn select(space: &Registration, target: &Target) -> Result<Selection> {
    let Some(mut value) = space.definition.clone() else {
        anyhow::bail!(
            "Restore the configured target or use space move {} NEWPATH.",
            space.key()
        )
    };
    let project = value
        .as_object_mut()
        .context("invalid space definition")?
        .remove("project")
        .context("missing project")?;
    let workspace: WorkspaceConfig = serde_json::from_value(value)?;
    workspace
        .select_project(
            project.as_str().context("missing project")?,
            &target.environment,
            false,
        )
        .with_context(|| {
            format!(
                "Check the definition or use space move {} NEWPATH",
                space.key()
            )
        })
}

#[derive(Serialize)]
struct Detection {
    folder: PathBuf,
    name: String,
    root: PathBuf,
    source: ProjectSource,
    project: String,
    configured: bool,
    target: Option<spaces::Target>,
    tracker: Option<String>,
    trackers: Vec<String>,
    workspace: Option<String>,
    missing: Vec<&'static str>,
    problems: Vec<&'static str>,
    projects: Vec<PathBuf>,
    #[serde(skip)]
    locations: BTreeMap<String, PathBuf>,
}

fn trackers() -> Result<BTreeMap<String, PathBuf>> {
    let output = std::process::Command::new("dit")
        .args(["workspace", "list"])
        .output()?;
    ensure!(output.status.success(), "cannot list trackers");
    let mut result = BTreeMap::new();
    for line in std::str::from_utf8(&output.stdout)?.lines() {
        let line = line.trim_start_matches('*').trim_start();
        if line.is_empty() {
            continue;
        }
        let (name, path) = line
            .split_once(char::is_whitespace)
            .context("invalid tracker listing")?;
        let folder = Path::new(path.trim_start());
        if folder.is_absolute()
            && let Ok(path) = folder.canonicalize()
        {
            result.insert(name.to_owned(), path);
        }
    }
    Ok(result)
}

fn configured(config: &Config, folder: &Path) -> Result<Vec<spaces::Target>> {
    let mut matches = Vec::new();
    for (name, workspace) in &config.workspaces {
        let Ok(root) = workspace.root.canonicalize() else {
            continue;
        };
        let Ok(relative) = folder.strip_prefix(&root) else {
            continue;
        };
        let project = match workspace.source {
            ProjectSource::Git if relative.as_os_str().is_empty() => ".".into(),
            ProjectSource::Git => relative
                .to_str()
                .context("invalid project path")?
                .to_owned(),
            ProjectSource::Metaphor => {
                let Some(project) = workspace::projects(&root)?
                    .into_iter()
                    .find(|p| root.join(&p.path).canonicalize().is_ok_and(|p| p == folder))
                else {
                    continue;
                };
                project.name
            }
        };
        if workspace.environment_names().any(|env| {
            workspace
                .select(&project, env)
                .is_ok_and(|s| s.project_root == folder)
        }) {
            matches.push(spaces::Target {
                workspace: name.clone(),
                project,
            });
        }
    }
    Ok(matches)
}

fn manifest(info: &mut Detection, requested: Option<&str>) -> Result<Option<PathBuf>> {
    for root in info
        .folder
        .ancestors()
        .filter(|p| p.join("metaphor.yaml").is_file())
    {
        let projects = workspace::projects(root)?;
        let mut here = projects.iter().filter(|p| {
            root.join(&p.path)
                .canonicalize()
                .is_ok_and(|p| p == info.folder)
        });
        if let Some(project) = here.next() {
            ensure!(here.next().is_none(), "ambiguous project folder");
            ensure!(
                requested.is_none_or(|s| s == project.name),
                "--project must name {}",
                project.name
            );
            info.source = ProjectSource::Metaphor;
            info.root = root.to_owned();
            info.project = project.name.clone();
            return Ok(Some(root.to_owned()));
        }
        if root == info.folder && !projects.is_empty() {
            info.projects = projects.into_iter().map(|p| p.path).collect();
            if requested != Some(".") {
                info.missing.push("--project");
                info.problems.push("This manifest lists projects. Add a project folder or use --project . for the folder itself.");
            }
            return Ok(Some(root.to_owned()));
        }
    }
    ensure!(
        requested.is_none_or(|s| s == "."),
        "--project must be . for this checkout"
    );
    Ok(None)
}

fn inspect(path: &Path, project: Option<&str>) -> Result<(Detection, Option<PathBuf>)> {
    let folder = path.canonicalize()?;
    workspace::check_git_root(&folder)?;
    let name = folder
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned();
    let mut info = Detection {
        root: folder.clone(),
        folder,
        name,
        source: ProjectSource::Git,
        project: ".".into(),
        configured: false,
        target: None,
        tracker: None,
        trackers: vec![],
        workspace: None,
        missing: vec![],
        problems: vec![],
        projects: vec![],
        locations: BTreeMap::new(),
    };
    let parent = manifest(&mut info, project)?;
    Ok((info, parent))
}

fn detect(
    config: &Config,
    all: &[Registration],
    path: &Path,
    group: Option<&str>,
    project: Option<&str>,
) -> Result<Detection> {
    let (mut info, parent) = inspect(path, project)?;
    let neighbors = all
        .iter()
        .filter(|s| {
            s.root.parent() == info.folder.parent()
                || parent.as_ref().is_some_and(|p| s.root.starts_with(p))
        })
        .map(|s| s.workspace.clone())
        .collect::<BTreeSet<_>>();
    info.workspace = group.map(str::to_owned);
    if info.workspace.is_none() && neighbors.len() == 1 {
        info.workspace = neighbors.into_iter().next();
    }
    if info.workspace.is_none() {
        info.missing.push("--workspace");
    }
    if !spaces::valid_name(&info.name) {
        info.missing.push("--name");
    }
    let matches = configured(config, &info.folder)?;
    info.configured = !matches.is_empty();
    if let [target] = matches.as_slice()
        && !all.iter().any(|s| {
            s.target.workspace == target.workspace
                && info
                    .workspace
                    .as_ref()
                    .is_some_and(|group| group != &s.workspace)
        })
    {
        info.source = config.workspaces[&target.workspace].source;
        info.root = config.workspaces[&target.workspace].root.canonicalize()?;
        info.project.clone_from(&target.project);
        info.target = Some(target.clone());
    }
    if let Ok(found) = trackers() {
        for (name, path) in &found {
            if *path == info.folder {
                info.trackers.push(name.clone());
            }
        }
        if info.trackers.is_empty()
            && let Some(parent) = parent
        {
            info.trackers = found
                .iter()
                .filter(|(_, path)| path.starts_with(&parent))
                .map(|(name, _)| name.clone())
                .collect();
        }
        info.locations = found;
    } else {
        info.problems
            .push("DIT is unavailable or could not list trackers.");
    }
    if let [name] = info.trackers.as_slice() {
        info.tracker = Some(name.clone());
    } else {
        info.missing.push("--tracker");
    }
    if all.iter().any(|s| s.root == info.folder) {
        info.problems.push("This folder is already registered.");
    }
    Ok(info)
}

fn definition(info: &Detection, environments: &Value) -> Value {
    json!({"source":info.source,"root":info.root,"project":info.project,"environments":environments})
}

fn add(config: &Config, all: &[Registration], args: &Add) -> Result<Registration> {
    let info = detect(
        config,
        all,
        &args.path,
        Some(&args.workspace),
        args.project.as_deref(),
    )?;
    let name = args.name.as_ref().unwrap_or(&info.name);
    let tracker = if args.no_tracker {
        None
    } else {
        args.tracker.clone().or_else(|| info.tracker.clone())
    };
    let mut missing = Vec::new();
    if !spaces::valid_name(name) {
        missing.push("--name (a valid space name)".to_owned());
    }
    if info.missing.contains(&"--project") {
        let choices = info
            .projects
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        missing.push(format!(
            "--project . or add a project folder from {choices}"
        ));
    }
    if !args.no_tracker
        && tracker
            .as_ref()
            .is_none_or(|t| !info.locations.contains_key(t))
    {
        let choices = if info.trackers.is_empty() {
            info.locations.keys().cloned().collect()
        } else {
            info.trackers.clone()
        };
        missing.push(if choices.is_empty() {
            "--tracker NAME (register a DIT tracker first) or --no-tracker".to_owned()
        } else {
            format!("--tracker ({}) or --no-tracker", choices.join(", "))
        });
    }
    ensure!(
        missing.is_empty(),
        "missing options: {}. {}",
        missing.join(", "),
        info.problems.join(" ")
    );
    let mut definition_value = None;
    let target = if let Some(target) = &info.target {
        target.clone()
    } else {
        ensure!(
            !config.workspaces.contains_key(&args.workspace),
            "The configured workspace {} does not cover this target. Choose another workspace name or add the folder under that configured workspace.",
            args.workspace
        );
        ensure!(!args.environment.trim().is_empty(), "provide --environment");
        definition_value = Some(definition(&info, &json!({(args.environment.clone()):{}})));
        spaces::Target {
            workspace: args.workspace.clone(),
            project: name.clone(),
        }
    };
    let space = Registration {
        workspace: args.workspace.clone(),
        name: name.clone(),
        target,
        root: info.folder,
        identity: String::new(),
        repository: None,
        definition: definition_value,
        tracker_path: tracker
            .as_ref()
            .and_then(|t| info.locations.get(t).cloned()),
        tracker,
        added_at: 0,
    };
    spaces::validate_location(all, &space, None)?;
    Ok(space)
}

fn relocate(config: &Config, old: &Registration, path: &Path) -> Result<Registration> {
    let mut entry = old.clone();
    entry.root = path.canonicalize()?;
    workspace::check_git_root(&entry.root)?;
    if let Some(value) = &old.definition {
        ensure!(
            !config.workspaces.contains_key(&old.target.workspace),
            "configured workspace now uses this target"
        );
        let info = inspect(&entry.root, None)?.0;
        entry.definition = Some(definition(&info, &value["environments"]));
    } else {
        ensure!(
            configured(config, &entry.root)?.contains(&old.target),
            "update the configured target to resolve to the new folder first"
        );
    }
    if let (Some(name), Some(folder)) = (&old.tracker, &old.tracker_path)
        && (folder.starts_with(&old.root) || !folder.try_exists()?)
    {
        entry.tracker_path = Some(
            trackers()?
                .remove(name)
                .context("register the moved tracker with DIT first")?,
        );
    }
    Ok(entry)
}

// An unverified generic CLI can fail provider resolution before Prepared exists.
// Keep that failure on the same recoverable isolation hold as the dispatch guard.
pub(super) fn check_generic(
    config: &Config,
    folder: &Path,
    policy: &metaphor_factory::workflow::Policy,
) -> Result<()> {
    if config
        .providers
        .entries()
        .iter()
        .any(metaphor_factory::registry::Entry::unknown_isolation)
        && let Some(store) = spaces::read(&config.database_path())?
        && spaces::registrations(Some(&store))?
            .iter()
            .any(|s| s.root == folder)
        && spaces::SignIns::load(&store)?.requires_confinement()
    {
        policy
            .verify_space(&config.providers, &config.agents)
            .map_err(|error| IsolationError::Space(error.to_string()))?;
    }
    Ok(())
}

pub(super) fn guard(
    store: &Store,
    config: &Config,
    spec: &crate::ExecutionSpec,
    folder: &Path,
    policy: &metaphor_factory::workflow::Policy,
    tracker: &str,
) -> Result<()> {
    use metaphor_factory::dit::Tracker;
    let all = spaces::registrations(Some(store))?;
    let Some(space) = spaces::guard_target(
        &all,
        &spec.target.workspace,
        &spec.target.project,
        Some(folder),
    )?
    else {
        return Ok(());
    };
    let sign_ins = spaces::SignIns::load(store)?;
    let confined = sign_ins.requires_confinement();
    if confined {
        ensure!(
            config.unattended_worker.is_some(),
            "Configure unattended_worker to protect other workspaces and separate sign-in folders."
        );
        ensure!(
            !spec.with_metaphor_brief,
            "--with-metaphor-brief requires host access"
        );
        spaces::validate_location(&all, space, Some(space))?;
        policy.verify_space(&config.providers, &config.agents)?;
    }
    if confined || sign_ins.folders().next().is_some() {
        for name in policy.decision_sources() {
            let path = config.decision_sources[name]
                .root
                .canonicalize()
                .with_context(|| format!("cannot check decision_sources.{name}"))?;
            ensure!(
                !all.iter().any(|other| other.workspace != space.workspace
                    && (other.root.starts_with(&path) || path.starts_with(&other.root))),
                "decision_sources.{name} overlaps another workspace"
            );
            ensure!(
                !sign_ins
                    .folders()
                    .any(|folder| path.starts_with(folder) || folder.starts_with(&path)),
                "decision_sources.{name} overlaps a sign-in folder"
            );
        }
    }
    if space.tracker.is_some() || all.iter().any(|other| other.workspace != space.workspace) {
        let (actual, path) = Tracker::Registered(tracker)
            .workspace_location()
            .context("cannot verify registered tracker")?;
        ensure!(actual == tracker, "tracker name changed");
        spaces::check_tracker(&all, space, tracker, &path.canonicalize()?)?;
    }
    Ok(())
}
