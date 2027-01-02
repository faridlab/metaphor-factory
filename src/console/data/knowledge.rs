//! What the records state about what agents were given: the files in each saved
//! context, the operator's solution records and the hand-over notes of runs.
//! Each entry names its project, so one client's text is never shown as another's.
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fs;
use std::time::UNIX_EPOCH;

use metaphor_factory::{
    commands::console_text,
    run::RunId,
    spaces::{self, Registration},
    store::StoreError,
};

use super::{Agent, Clock, Config, List, Serialize, Store, Value, Words, locked, name, project};

/// Older runs are left out, so that one read stays bounded.
const RUNS: u8 = 200;
const SNAPSHOT_BYTES: u64 = 1024 * 1024;
/// Newer runs are read first. Parsing this much stays under a second in a debug build.
const READ_BYTES: u64 = 32 * 1024 * 1024;
const WEEK: i64 = 7 * 24 * 60 * 60;

/// A workspace and project as recorded, before screening.
type Place = (String, String);

#[derive(Serialize)]
pub(super) struct View {
    /// The one project every entry belongs to, or null.
    scope: Option<Scope>,
    /// Nothing records what waits on the owner from here.
    waiting: Option<()>,
    sources: List<Source>,
    /// Searches, checked reports, unanswered questions and a start page are not recorded.
    lookup: Option<()>,
    memories: Memories,
    handovers: List<Handover>,
    report: Option<()>,
    gaps: Option<()>,
    start: Option<()>,
}

#[derive(Serialize)]
struct Scope {
    workspace: String,
    project: String,
}

#[derive(Serialize)]
struct Source {
    code: String,
    name: String,
    project: Option<String>,
    holds: String,
    read_at: Option<String>,
    stale: Option<bool>,
    changes_since_read: Option<u64>,
    /// Nothing switches a source off.
    on: Option<bool>,
}

#[derive(Serialize)]
struct Memories {
    items: Vec<Memory>,
    total: usize,
    new_this_week: usize,
}

#[derive(Serialize)]
struct Memory {
    code: String,
    text: String,
    project: Option<String>,
    status: Words,
    learned_by: &'static str,
    agent: Option<()>,
    learned_at: Option<String>,
    /// No step records that a person accepted a record.
    accepted_by: Option<()>,
    times_used: usize,
    run_id: Option<i64>,
    tracker: Option<String>,
    issue: Option<u32>,
    used_by: Vec<UsedBy>,
    came_from: Vec<CameFrom>,
    check: Option<()>,
    note: Option<&'static str>,
    options: [(); 0],
}

#[derive(Serialize)]
struct UsedBy {
    who: String,
    times: usize,
}

#[derive(Serialize)]
struct CameFrom {
    relation: &'static str,
    label: String,
    detail: String,
}

#[derive(Serialize)]
struct Handover {
    run_id: i64,
    tracker: String,
    issue: u32,
    project: Option<String>,
    from: String,
    to: String,
    at: Option<String>,
    summary: String,
}

struct Run {
    id: RunId,
    place: Option<Place>,
}

/// Recorded text on one line, or the notice that it is not shown.
fn line(text: &str) -> String {
    console_text(&text.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|| "[withheld]".into())
}

fn label(place: &Place) -> String {
    if place.1 == "." {
        name(&place.0)
    } else {
        format!("{}/{}", name(&place.0), name(&place.1))
    }
}

/// A registered space is named as the workspaces page names it.
fn place(spaces: &[Registration], target: Place) -> Place {
    spaces
        .iter()
        .find(|s| s.target.workspace == target.0 && s.target.project == target.1)
        .map_or(target, |s| (s.workspace.clone(), s.name.clone()))
}

/// What a saved context lists, from the most to the least binding.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Instructions,
    Decision,
    File,
}

impl Kind {
    const ALL: [(Self, &'static str); 3] = [
        (Self::Instructions, "instructions"),
        (Self::Decision, "decisions"),
        (Self::File, "selected"),
    ];
    fn words(self) -> &'static str {
        match self {
            Self::Instructions => "Project instructions",
            Self::Decision => "Decision record",
            Self::File => "Project file",
        }
    }
}

struct Read {
    kind: Kind,
    roles: BTreeSet<&'static str>,
    runs: BTreeSet<i64>,
    at: u64,
}

type Files = BTreeMap<(Option<Place>, String), Read>;

/// The saved contexts of a run, in its folder and in each repair round.
/// A link is not followed, and an unreadable record is left out.
fn snapshots(config: &Config, id: RunId, left: &mut u64) -> Vec<(Value, u64)> {
    let base = config
        .state_dir()
        .join(format!("artifacts/run-{}", id.get()));
    let real = |path: &std::path::Path| fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    if !real(&config.state_dir().join("artifacts")) || !real(&base) {
        return Vec::new();
    }
    let entries = |path: &std::path::Path| {
        fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
    };
    let rounds = entries(&base)
        .filter(|e| e.file_name().to_string_lossy().starts_with("round-"))
        .map(|e| e.path())
        .filter(|p| real(p));
    let mut found = Vec::new();
    for folder in std::iter::once(base.clone()).chain(rounds) {
        for entry in entries(&folder) {
            if !entry
                .file_name()
                .to_string_lossy()
                .ends_with("-context.json")
            {
                continue;
            }
            // The entry's own metadata describes a link, not its target.
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || meta.len() > SNAPSHOT_BYTES {
                continue;
            }
            let Some(rest) = left.checked_sub(meta.len()) else {
                *left = 0;
                return found;
            };
            *left = rest;
            let Some(value) = fs::read(entry.path())
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            else {
                continue;
            };
            let at = meta
                .modified()
                .ok()
                .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |at| at.as_secs());
            found.push((value, at));
        }
    }
    found
}

fn files(config: &Config, runs: &[Run]) -> Files {
    let mut files = Files::new();
    let mut left = READ_BYTES;
    for run in runs {
        for (snapshot, at) in snapshots(config, run.id, &mut left) {
            let role = Agent::label(snapshot["role"].as_str());
            for (kind, key) in Kind::ALL {
                let paths = snapshot[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|row| row["path"].as_str());
                for path in paths {
                    let read = files
                        .entry((run.place.clone(), path.to_owned()))
                        .or_insert_with(|| Read {
                            kind,
                            roles: BTreeSet::new(),
                            runs: BTreeSet::new(),
                            at,
                        });
                    read.kind = read.kind.min(kind);
                    read.roles.extend(role);
                    read.runs.insert(run.id.get());
                    read.at = read.at.max(at);
                }
            }
        }
    }
    files
}

fn sources(files: Files, clock: &Clock) -> Vec<Source> {
    let mut rows: Vec<_> = files.into_iter().collect();
    rows.sort_by(|a, b| (a.1.kind, b.1.at, &a.0).cmp(&(b.1.kind, a.1.at, &b.0)));
    rows.into_iter()
        .enumerate()
        .map(|(index, ((place, path), read))| {
            let roles: Vec<_> = read.roles.into_iter().collect();
            let given = match roles.split_last() {
                None => "given to an agent".into(),
                Some((only, [])) => format!("given to the {only}"),
                Some((last, rest)) => format!("given to the {} and {last}", rest.join(", ")),
            };
            let runs = read.runs.len();
            let noun = if runs == 1 { "run" } else { "runs" };
            Source {
                code: format!("file-{index}"),
                name: line(&path),
                project: place.as_ref().map(label),
                holds: format!("{} · {given} in {runs} {noun}", read.kind.words()),
                read_at: i64::try_from(read.at).ok().and_then(|at| clock.unix(at)),
                stale: None,
                changes_since_read: None,
                on: None,
            }
        })
        .collect()
}

fn who(role: Option<&str>) -> String {
    match Agent::label(role) {
        Some("implementer") => "Implementer",
        Some("reviewer") => "Reviewer",
        Some("planner") => "Planner",
        _ => "Another role",
    }
    .into()
}

fn memories(
    store: &Store,
    spaces: &[Registration],
    targets: &BTreeMap<i64, Place>,
    clock: &Clock,
) -> anyhow::Result<Vec<(Option<Place>, Memory, bool)>> {
    let mut rows = Vec::new();
    for record in store.recorded_solutions()? {
        let run = match record.run {
            Some(id) => source_run(store, id)?,
            None => None,
        };
        let lost = record.run.is_some() && run.is_none();
        let run_id = run.as_ref().map(|run| run.id.get());
        let place = spaces
            .iter()
            .find(|s| s.identity == record.project)
            .map(|s| (s.workspace.clone(), s.name.clone()))
            .or_else(|| {
                record
                    .run
                    .and_then(|id| targets.get(&id))
                    .map(|target| place(spaces, target.clone()))
            });
        let tracker = run.as_ref().map(|run| name(run.task.tracker()));
        let issue = run.as_ref().map(|run| run.task.issue().get());
        let mut came_from = vec![CameFrom {
            relation: "recorded at",
            label: format!("Commit {}", record.revision.get(..8).unwrap_or_default()),
            detail: record
                .text
                .as_ref()
                .map_or_else(String::new, |(problem, _)| line(problem)),
        }];
        if let (Some(run), Some(tracker), Some(issue)) = (&run, &tracker, issue) {
            came_from.push(CameFrom {
                relation: "learned from",
                label: format!("Run {}", run.id.get()),
                detail: format!("{tracker} #{issue}"),
            });
        }
        let mut used = BTreeMap::<String, usize>::new();
        for role in &record.uses {
            *used.entry(who(role.as_deref())).or_default() += 1;
        }
        // A damaged record keeps its own row, so that the others stay listed.
        let (status, note) = if record.text.is_none() {
            (
                Words::new("unreadable", "Cannot be read"),
                Some("The saved text of this record is damaged."),
            )
        } else if lost {
            (
                Words::new("in_doubt", "In doubt"),
                Some("The run it came from cannot be read."),
            )
        } else if record.faulted {
            (
                Words::new("in_doubt", "In doubt"),
                Some("A production error points to the run it came from."),
            )
        } else {
            (Words::new("confirmed", "Written by the operator"), None)
        };
        let recent = clock
            .elapsed(&record.created, None)
            .is_some_and(|age| age < WEEK);
        let memory = Memory {
            code: format!("solution-{}", record.id),
            text: record.text.as_ref().map_or_else(
                || "This record cannot be read.".into(),
                |(_, solution)| line(solution),
            ),
            project: place.as_ref().map(label),
            status,
            learned_by: "person",
            agent: None,
            learned_at: clock.time(&record.created),
            accepted_by: None,
            times_used: record.uses.len(),
            run_id,
            tracker,
            issue,
            used_by: used
                .into_iter()
                .map(|(who, times)| UsedBy { who, times })
                .collect(),
            came_from,
            check: None,
            note,
            options: [],
        };
        rows.push((place, memory, recent));
    }
    Ok(rows)
}

fn handovers(
    store: &Store,
    runs: &[Run],
    clock: &Clock,
) -> anyhow::Result<Vec<(Option<Place>, Handover)>> {
    let Some(oldest) = runs.last() else {
        return Ok(Vec::new());
    };
    let mut rows = Vec::new();
    let mut found = BTreeMap::new();
    for note in store.handover_notes(oldest.id)? {
        let Some(entry) = runs.iter().find(|run| run.id.get() == note.run) else {
            continue;
        };
        let run = match found.entry(note.run) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => new.insert(source_run(store, note.run)?),
        };
        // A note of a run that cannot be read names no tracker issue, so it is left out.
        let Some(run) = run else { continue };
        rows.push((
            entry.place.clone(),
            Handover {
                run_id: note.run,
                tracker: name(run.task.tracker()),
                issue: run.task.issue().get(),
                project: entry.place.as_ref().map(label),
                from: line(&note.sender),
                to: line(&note.receiver),
                at: clock.time(&note.created_at),
                summary: line(&note.reason),
            },
        ));
    }
    rows.sort_by(|a, b| b.1.at.cmp(&a.1.at));
    Ok(rows)
}

/// The run a record names, or `None` when it is missing or damaged.
fn source_run(store: &Store, id: i64) -> anyhow::Result<Option<metaphor_factory::run::Run>> {
    let Ok(id) = id.to_string().parse::<RunId>() else {
        return Ok(None);
    };
    match store.run(id) {
        Ok(run) => Ok(Some(run)),
        Err(StoreError::Database(error)) if locked(&error) => Err(error.into()),
        Err(_) => Ok(None),
    }
}

fn scope<'a>(places: impl Iterator<Item = &'a Option<Place>>) -> Option<Scope> {
    let all: BTreeSet<_> = places.collect();
    match all.into_iter().collect::<Vec<_>>()[..] {
        [Some(one)] => Some(Scope {
            workspace: name(&one.0),
            project: project(one),
        }),
        _ => None,
    }
}

/// `None` when nothing at all is recorded for this page.
pub(super) fn read(
    config: &Config,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Option<View>> {
    let Some(store) = store else {
        return Ok(None);
    };
    let spaces = spaces::registrations(Some(store))?;
    let targets: BTreeMap<i64, Place> = store
        .run_page(None, None)?
        .into_iter()
        .filter_map(|run| Some((run.id.get(), run.project?)))
        .collect();
    let runs: Vec<_> = store
        .run_page(None, Some(RUNS))?
        .into_iter()
        .map(|run| Run {
            id: run.id,
            place: run.project.map(|target| place(&spaces, target)),
        })
        .collect();
    let files = files(config, &runs);
    let memories = memories(store, &spaces, &targets, clock)?;
    let handovers = handovers(store, &runs, clock)?;
    let scope = scope(
        files
            .keys()
            .map(|(place, _)| place)
            .chain(memories.iter().map(|row| &row.0))
            .chain(handovers.iter().map(|row| &row.0)),
    );
    let new_this_week = memories.iter().filter(|row| row.2).count();
    let memories = List::bounded(memories.into_iter().map(|row| row.1).collect());
    let view = View {
        scope,
        waiting: None,
        sources: List::bounded(sources(files, clock)),
        lookup: None,
        memories: Memories {
            items: memories.items,
            total: memories.total,
            new_this_week,
        },
        handovers: List::bounded(handovers.into_iter().map(|row| row.1).collect()),
        report: None,
        gaps: None,
        start: None,
    };
    let recorded = view.sources.total + view.memories.total + view.handovers.total;
    Ok((recorded > 0).then_some(view))
}
