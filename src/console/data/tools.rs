//! What the records and the configuration state about access: recorded sign-ins,
//! the tools each role's provider has, trackers and tool servers. Sign-in folders
//! and account identifiers never enter this view.
use std::collections::BTreeMap;

use metaphor_factory::{
    model_policy::Provider,
    spaces::{self, Account, SignIns},
};

use super::{Clock, Config, List, Path, Serialize, Store, Value, name, status, team};

#[derive(Serialize)]
pub(super) struct View {
    /// Nothing records what needs a look here.
    looks: Option<List<()>>,
    sign_ins: List<SignIn>,
    /// No rule says which role may use which sign-in.
    role_access: List<()>,
    /// There are no access modes, held outputs or access requests to record.
    access_mode: Option<()>,
    role_tools: List<RoleTools>,
    connections: List<Connection>,
    tool_servers: List<ToolServer>,
    held: Option<()>,
    requests: Option<()>,
}

/// Only the source and a pause are recorded. The rest stays empty.
#[derive(Serialize)]
struct SignIn {
    id: String,
    service: &'static str,
    workspace: String,
    project: Option<String>,
    source: Source,
    paused: Option<Pause>,
    given_by: Option<()>,
    given_at: Option<()>,
    ends_at: Option<()>,
    uses: Option<()>,
    on_end: Option<()>,
    may: [(); 0],
    used_by: Option<()>,
    recent: List<()>,
    options: [(); 0],
}

#[derive(Serialize)]
struct Source {
    code: &'static str,
    sentence: String,
}

#[derive(Serialize)]
struct Pause {
    sentence: &'static str,
    until: Option<String>,
}

#[derive(Serialize)]
struct RoleTools {
    role: Role,
    note: Option<String>,
    groups: Vec<Group>,
}

#[derive(Serialize)]
struct Role {
    code: String,
    sentence: String,
}

#[derive(Serialize)]
struct Group {
    code: &'static str,
    label: &'static str,
    tools: Vec<Tool>,
}

#[derive(Serialize)]
struct Tool {
    code: &'static str,
    label: &'static str,
    sentence: String,
    state: &'static str,
    access: Option<&'static str>,
    asks: Option<bool>,
    warning: Option<()>,
}

/// The Factory records a tracker's name. It does not probe it.
#[derive(Serialize)]
struct Connection {
    code: String,
    name: String,
    sentence: String,
    connected: Option<bool>,
    open_items: Option<u64>,
}

#[derive(Serialize)]
struct ToolServer {
    code: String,
    name: String,
    state: Option<&'static str>,
    tools: usize,
    writes: usize,
    note: &'static str,
}

fn service(adapter: Provider) -> Option<&'static str> {
    match adapter {
        Provider::Codex => Some("Codex"),
        Provider::Claude => Some("Claude"),
        // An external command handles its own sign-in.
        Provider::Generic => None,
    }
}

fn split(key: &str) -> (&str, &str) {
    key.split_once('/').unwrap_or((key, ""))
}

fn shown(key: &str) -> String {
    let (workspace, space) = split(key);
    format!("{}/{}", name(workspace), name(space))
}

fn source(key: &str, sign_in: &spaces::SignIn) -> Source {
    // The program's own message can name a local folder, so none of it is repeated.
    let (code, sentence) = match sign_in.source {
        "shared" => (
            "shared",
            format!(
                "Uses the sign-in of {}.",
                shown(sign_in.space.as_deref().unwrap_or(key))
            ),
        ),
        "own" => ("own", "Uses a private sign-in folder.".into()),
        "machine" => ("machine", "Uses the machine sign-in.".into()),
        _ => (
            "refused",
            "The recorded sign-in cannot be used. Use space show to see why.".into(),
        ),
    };
    Source { code, sentence }
}

fn sign_ins(config: &Config, store: &Store, clock: &Clock) -> anyhow::Result<Vec<SignIn>> {
    let mut providers: BTreeMap<&str, &str> = BTreeMap::new();
    for entry in config.providers.entries() {
        if let Some(service) = service(entry.adapter) {
            providers.insert(entry.adapter.as_str(), service);
        }
    }
    let mut paused = Vec::new();
    for (account, state, until) in status::pauses(config, Some(store))? {
        let users = Account::users(store, &account)?;
        paused.push((account, users, state, until));
    }
    let mut rows = Vec::new();
    let registry = SignIns::load(store)?;
    for (index, (key, sign_in)) in registry.recorded().enumerate() {
        let (workspace, space) = split(key);
        for (&adapter, &service) in &providers {
            let pause = paused
                .iter()
                .find(|(account, users, ..)| {
                    account.split('@').next() == Some(adapter) && users.iter().any(|u| u == key)
                })
                .map(|(_, _, state, until)| Pause {
                    sentence: state.sentence,
                    until: clock.unix(*until),
                });
            rows.push(SignIn {
                // A position, because the account's own key identifies a folder.
                id: format!("{adapter}-{index}"),
                service,
                workspace: name(workspace),
                project: Some(name(space)),
                source: source(key, &sign_in),
                paused: pause,
                given_by: None,
                given_at: None,
                ends_at: None,
                uses: None,
                on_end: None,
                may: [],
                used_by: None,
                recent: List::empty(),
                options: [],
            });
        }
    }
    Ok(rows)
}

fn tool(
    code: &'static str,
    label: &'static str,
    sentence: String,
    on: bool,
    access: Option<&'static str>,
) -> Tool {
    Tool {
        code,
        label,
        sentence,
        state: if on { "on" } else { "off" },
        access,
        asks: None,
        warning: None,
    }
}

/// The tools stated by the provider profile that the team view reports for a role.
fn groups(profile: &str, paths: &str) -> Vec<Group> {
    let read = |sentence: &str| tool("read", "Read files", sentence.into(), true, Some("read"));
    let shell = match profile {
        "sandbox" => true,
        "edit" => false,
        "read" => {
            return vec![Group {
                code: "code",
                label: "Code",
                tools: vec![read("A filtered copy of the files.")],
            }];
        }
        // No tools, or an external command whose tools are not known.
        _ => return Vec::new(),
    };
    let edits = if paths.is_empty() {
        "The Factory checks the changed files.".into()
    } else {
        format!("Changes are accepted only in: {paths}.")
    };
    let commands = if shell {
        "Commands run in the provider's sandbox."
    } else {
        "The provider cannot run shell commands."
    };
    vec![
        Group {
            code: "code",
            label: "Code",
            tools: vec![
                read("The files of the project."),
                tool("edit", "Edit files", edits, true, Some("read_write")),
            ],
        },
        Group {
            code: "shell",
            label: "Shell",
            tools: vec![tool(
                "commands",
                "Run commands",
                commands.into(),
                shell,
                None,
            )],
        },
    ]
}

fn role_tools(team: &Value) -> List<RoleTools> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    team["roles"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let policy = text(&row["policy"]);
            let paths: Vec<_> = row["write_paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            RoleTools {
                role: Role {
                    code: format!("{}:{policy}", text(&row["role"]["code"])),
                    sentence: format!("{} · {policy}", text(&row["role"]["sentence"])),
                },
                note: row["tools"]["sentence"].as_str().map(str::to_owned),
                groups: groups(
                    row["tools"]["code"].as_str().unwrap_or_default(),
                    &paths.join(", "),
                ),
            }
        })
        .collect()
}

fn connections(store: Option<&Store>) -> anyhow::Result<Vec<Connection>> {
    let mut trackers: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for space in spaces::registrations(store)? {
        if let Some(tracker) = &space.tracker {
            trackers
                .entry((space.workspace.clone(), tracker.clone()))
                .or_default()
                .push(shown(&space.key()));
        }
    }
    Ok(trackers
        .into_iter()
        .enumerate()
        .map(|(index, ((_, tracker), users))| Connection {
            code: format!("tracker-{index}"),
            name: name(&tracker),
            sentence: format!("Ticket tracker recorded for {}.", users.join(", ")),
            connected: None,
            open_items: None,
        })
        .collect())
}

fn tool_servers(config: &Config) -> Vec<ToolServer> {
    config
        .providers
        .tool_servers()
        .map(|(server, tools)| ToolServer {
            code: name(server),
            name: name(server),
            state: None,
            tools,
            // The broker refuses a tool that is not marked as only reading.
            writes: 0,
            note: "Registered. A run gets it only when its agent asks and its policy allows it.",
        })
        .collect()
}

/// `None` when nothing at all is recorded for this page.
pub(super) fn read(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Option<View>> {
    let sign_ins = store
        .map(|db| sign_ins(config, db, clock))
        .transpose()?
        .unwrap_or_default();
    let view = View {
        looks: None,
        sign_ins: List::bounded(sign_ins),
        role_access: List::empty(),
        access_mode: None,
        role_tools: role_tools(&team::read(config, path, store, clock)?),
        connections: List::bounded(connections(store)?),
        tool_servers: List::bounded(tool_servers(config)),
        held: None,
        requests: None,
    };
    let recorded = view.sign_ins.total
        + view.role_tools.total
        + view.connections.total
        + view.tool_servers.total;
    Ok((recorded > 0).then_some(view))
}
