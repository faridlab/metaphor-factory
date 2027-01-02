//! Every registered workspace and space. Only names, counts and the operator's own
//! registry entries appear here; nothing a run wrote crosses into this view.
use std::collections::BTreeMap;

use metaphor_factory::{
    commands::console_text,
    spaces::{self, SpendToday},
};

use super::{
    Clock, Config, Cost, List, Path, Serialize, Store, command,
    options::Choice,
    status,
    text::{name, shown_path},
};

const WITHHELD: &str = "[withheld]";

#[derive(Serialize)]
pub(super) struct View {
    workspaces: List<Workspace>,
    unassigned: Counts,
    separation: spaces::Separation,
    paused: List<Pause>,
    /// Which changes reach another space is not recorded.
    reaches: Option<List<()>>,
    add: Vec<Choice>,
    change: Vec<Change>,
}

#[derive(Serialize)]
struct Counts {
    runs_moving: u64,
    decisions_waiting: u64,
    spend_today: Cost,
}

#[derive(Clone, Copy, Default)]
struct Tally {
    moving: u64,
    waiting: u64,
}

impl Tally {
    fn add(&mut self, other: Self) {
        self.moving += other.moving;
        self.waiting += other.waiting;
    }

    fn counts(self, spend_today: Cost) -> Counts {
        Counts {
            runs_moving: self.moving,
            decisions_waiting: self.waiting,
            spend_today,
        }
    }
}

#[derive(Serialize)]
struct Workspace {
    name: String,
    client: Option<String>,
    #[serde(flatten)]
    counts: Counts,
    spaces: List<Space>,
    connections: List<Connection>,
}

#[derive(Serialize)]
struct Space {
    name: String,
    folder: String,
    folder_state: FolderState,
    tracker: Option<String>,
    #[serde(flatten)]
    counts: Counts,
    sign_in: SignIn,
}

#[derive(Serialize)]
struct FolderState {
    code: &'static str,
    sentence: String,
}

// The sign-in folder itself stays out of the answer.
#[derive(Serialize)]
struct SignIn {
    source: &'static str,
    space: Option<String>,
    message: String,
    also_used_by: Vec<String>,
}

#[derive(Serialize)]
struct Connection {
    from: String,
    to: String,
    reason: String,
    shares_memory: bool,
    shares_sign_in: bool,
    disconnect: Disconnect,
}

#[derive(Serialize)]
struct Disconnect {
    command: String,
}

#[derive(Serialize)]
struct Pause {
    name: String,
    sentence: &'static str,
    retry_at: Option<String>,
}

#[derive(Serialize)]
struct Change {
    code: &'static str,
    label: &'static str,
    sentence: &'static str,
    command: String,
}

fn cost(spend: &SpendToday) -> Cost {
    Cost {
        usd: spend.cost_usd,
        priced: spend.calls - spend.calls_without_cost,
        unpriced: spend.calls_without_cost,
    }
}

fn space(row: &spaces::Space, tally: Tally) -> Space {
    let sentence = row
        .message
        .as_deref()
        .and_then(console_text)
        .unwrap_or_else(|| {
            if row.folder_state == "ready" {
                "Ready".into()
            } else {
                "Factory cannot check which repository this folder holds.".into()
            }
        });
    Space {
        name: name(&row.name),
        folder: shown_path(&row.folder).unwrap_or(WITHHELD).to_owned(),
        folder_state: FolderState {
            code: row.folder_state,
            sentence,
        },
        tracker: row.tracker.as_deref().map(name),
        counts: tally.counts(cost(&row.counts.spend_today)),
        sign_in: SignIn {
            source: row.sign_in.source,
            space: row.sign_in.space.as_deref().map(name),
            // A refusal can name a local folder.
            message: console_text(&row.sign_in.message).unwrap_or_else(|| {
                "This space has no usable sign-in. Use space show to see why.".into()
            }),
            also_used_by: row.sign_in.also_used_by.iter().map(|s| name(s)).collect(),
        },
    }
}

fn connection(path: &Path, workspace: &str, link: &spaces::Link) -> Connection {
    // A name that must not be shown cannot be put into a command either.
    let argument = |space: &str, variable: &str| {
        let key = format!("{workspace}/{space}");
        if name(&key) == key {
            key
        } else {
            format!("\"${variable}\"")
        }
    };
    let args = format!(
        "space disconnect {} {}",
        argument(&link.from, "SPACE"),
        argument(&link.to, "USES")
    );
    Connection {
        from: name(&link.from),
        to: name(&link.to),
        reason: name(&link.reason),
        shares_memory: link.shares_memory,
        shares_sign_in: link.shares_sign_in,
        disconnect: Disconnect {
            command: command(path, &args),
        },
    }
}

fn additions(path: &Path) -> Vec<Choice> {
    let add = |label, sentence, args, reason| {
        Choice::service(label, sentence, Some(command(path, args)), reason)
    };
    vec![
        add(
            "Look at a folder first",
            "Shows the name, workspace and tracker the Factory proposes for a folder. Adds nothing.",
            r#"space detect "$FOLDER""#,
            Some("You see what would be recorded before anything is."),
        ),
        add(
            "Add a space",
            "Registers the folder in a workspace. Creates no file, branch or run.",
            r#"space add "$FOLDER" --workspace "$WORKSPACE""#,
            None,
        ),
        add(
            "Add a client workspace",
            "Creates an empty workspace with a client label.",
            r#"workspace add "$WORKSPACE" --client "$CLIENT""#,
            None,
        ),
    ]
}

fn changes(path: &Path) -> Vec<Change> {
    let change = |code, label, sentence, args| Change {
        code,
        label,
        sentence,
        command: command(path, args),
    };
    vec![
        change(
            "connect",
            "Connect two spaces",
            "The first space uses the second. Both must be in one workspace. Memory stays unshared unless you add --share-memory.",
            r#"space connect "$SPACE" "$USES" --reason "$REASON""#,
        ),
        change(
            "move",
            "Record a moved folder",
            "Keeps the space's history. Not possible while a run is moving or queued.",
            r#"space move "$SPACE" "$FOLDER""#,
        ),
        change(
            "remove",
            "Remove a space",
            "Forgets the space and its connections. Files, tracker, runs and history stay. Not possible while a run is moving or queued.",
            r#"space remove "$SPACE""#,
        ),
    ]
}

pub(super) fn overview(
    config: &Config,
    path: &Path,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<View> {
    let registry = spaces::overview(
        store,
        spaces::Sources {
            settings: config.approval.as_ref(),
            limits: &config.provider_limits,
            providers: &config.providers,
        },
    )?;
    // Count the same runs as the live view and the decision inbox.
    let floor = crate::console::now::collect(config, store)?;
    let owners = store
        .map(spaces::run_owners)
        .transpose()?
        .unwrap_or_default();
    let moving = floor.moving.iter().map(|row| {
        let one = Tally {
            moving: 1,
            waiting: 0,
        };
        (row.audit.run.id.get(), one)
    });
    let waiting = floor.decisions.iter().map(|row| {
        let one = Tally {
            moving: 0,
            waiting: 1,
        };
        (row.item.run.id.get(), one)
    });
    let mut claimed = BTreeMap::<&str, Tally>::new();
    let mut outside = Tally::default();
    for (id, one) in moving.chain(waiting) {
        match owners.get(&id) {
            Some(key) => claimed.entry(key).or_default().add(one),
            None => outside.add(one),
        }
    }
    let workspaces = registry
        .workspaces
        .into_iter()
        .map(|group| {
            let mut total = Tally::default();
            let spaces: List<Space> = group
                .spaces
                .into_iter()
                .map(|row| {
                    let key = format!("{}/{}", row.workspace, row.name);
                    let mut tally = claimed.remove(key.as_str()).unwrap_or_default();
                    // Another repository in the folder does not inherit the space's work.
                    if row.folder_state == "other_repository" {
                        outside.add(tally);
                        tally = Tally::default();
                    }
                    total.add(tally);
                    space(&row, tally)
                })
                .collect();
            Workspace {
                name: name(&group.name),
                client: group.client.as_deref().map(name),
                counts: total.counts(cost(&group.counts.spend_today)),
                spaces,
                connections: group
                    .connections
                    .iter()
                    .map(|link| connection(path, &group.name, link))
                    .collect(),
            }
        })
        .collect();
    // A space registered between the two reads is not listed yet.
    for tally in claimed.into_values() {
        outside.add(tally);
    }
    let paused = status::providers(config, store, clock)?
        .into_iter()
        .filter(|row| row.state.code != "available")
        .map(|row| Pause {
            name: row.name,
            sentence: row.state.sentence,
            retry_at: row.retry_at,
        })
        .collect();
    Ok(View {
        workspaces,
        unassigned: outside.counts(cost(&registry.unassigned.spend_today)),
        separation: registry.separation,
        paused,
        reaches: None,
        add: additions(path),
        change: changes(path),
    })
}
