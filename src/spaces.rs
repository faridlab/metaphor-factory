//! Operator-owned workspace and checkout registrations.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    history,
    store::{SPACES_VERSION, Store, schema_version},
};

mod checkout;
pub(crate) mod contracts;
mod overview;
mod remote;
mod sign_in;
pub(crate) use sign_in::probe_folders;
pub use sign_in::{Account, Registry as SignIns, SignIn, set_sign_in};
#[cfg(test)]
mod tests;
mod usage;
mod warnings;

pub use checkout::{check_root, check_tracker, guard_target, validate_location};
pub(crate) use checkout::{identity, private_files};
pub use overview::{Counts, Link, Overview, Separation, Space, Workspace, overview};
pub use usage::{Sources, SpendToday};
pub use warnings::{Warning, acknowledge, warnings};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Registration {
    pub workspace: String,
    pub name: String,
    pub target: Target,
    pub root: PathBuf,
    pub identity: String,
    pub repository: Option<String>,
    pub definition: Option<Value>,
    pub tracker: Option<String>,
    pub tracker_path: Option<PathBuf>,
    pub added_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Target {
    pub workspace: String,
    pub project: String,
}

impl Registration {
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}/{}", self.workspace, self.name)
    }
}

#[must_use]
pub fn valid_name(name: &str) -> bool {
    name.len() <= 48 && crate::model_policy::valid_id(name)
}

/// Open only a database that already contains the registry.
///
/// # Errors
/// Returns an error if existing state cannot be inspected.
pub fn read(path: &Path) -> Result<Option<Store>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let store = Store::open_for_read(path)?;
    Ok((schema_version(&store.connection)? >= SPACES_VERSION).then_some(store))
}

/// Read a fresh set of targets for each selection.
///
/// # Errors
/// Returns an error on invalid or unreadable state.
pub fn registrations(store: Option<&Store>) -> Result<Vec<Registration>> {
    let Some(store) = store else {
        return Ok(Vec::new());
    };
    let db = &store.connection;
    if schema_version(db)? < SPACES_VERSION {
        return Ok(Vec::new());
    }
    let mut query = db.prepare(
        "SELECT workspace,name,target_workspace,target_project,root,identity,
        repository,definition,tracker,tracker_path,added_at FROM spaces ORDER BY workspace,name",
    )?;
    let mut rows = query.query([])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        result.push(Registration {
            workspace: row.get(0)?,
            name: row.get(1)?,
            target: Target {
                workspace: row.get(2)?,
                project: row.get(3)?,
            },
            root: PathBuf::from(row.get::<_, String>(4)?),
            identity: row.get(5)?,
            repository: row.get(6)?,
            definition: row
                .get::<_, Option<String>>(7)?
                .map(|s| serde_json::from_str(&s))
                .transpose()?,
            tracker: row.get(8)?,
            tracker_path: row.get::<_, Option<String>>(9)?.map(PathBuf::from),
            added_at: row.get(10)?,
        });
    }
    Ok(result)
}

fn record(
    tx: rusqlite::Transaction<'_>,
    action: &'static str,
    operator: &str,
    mut details: Value,
) -> Result<()> {
    details["operator"] = operator.into();
    history::append(&tx, &history::Entry::registry(action, details))?;
    tx.commit()?;
    Ok(())
}

fn check_text(value: &str) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && !value.chars().any(char::is_control),
        "provide one nonempty line without control characters"
    );
    crate::secret_scan::Scanner::default().check("registry", value)?;
    Ok(())
}

/// Add a client or personal workspace.
///
/// # Errors
/// Rejects invalid or duplicate names and unsafe text.
pub fn add_workspace(
    store: &Store,
    name: &str,
    client: Option<&str>,
    operator: &str,
) -> Result<()> {
    ensure!(valid_name(name), "invalid workspace name");
    if let Some(label) = client {
        ensure!(label.len() <= 300, "Use at most 300 bytes for the client.");
        check_text(label)?;
    }
    let tx = history::immediate(&store.connection)?;
    ensure!(
        tx.execute(
            "INSERT INTO client_workspaces VALUES(?1,?2,unixepoch()) ON CONFLICT(name) DO NOTHING",
            params![name, client],
        )? == 1,
        "Workspace {name} already exists."
    );
    record(
        tx,
        "workspace-add",
        operator,
        json!({"name":name,"client":client}),
    )
}

/// Remove an empty workspace.
///
/// # Errors
/// Rejects unknown and occupied workspaces.
pub fn remove_workspace(store: &Store, name: &str, operator: &str) -> Result<()> {
    let tx = history::immediate(&store.connection)?;
    ensure!(
        !store.rule_names.iter().any(|key| key == name),
        "remove workspace_rules.{name} first"
    );
    ensure!(
        !store.workspace_limits.contains_key(name),
        "remove workspace_limits.{name} first"
    );
    let names = registrations(Some(store))?
        .into_iter()
        .filter(|s| s.workspace == name)
        .map(|s| s.name)
        .collect::<Vec<_>>();
    ensure!(
        names.is_empty(),
        "remove these spaces first: {}",
        names.join(", ")
    );
    let client: Option<String> = tx
        .query_row(
            "DELETE FROM client_workspaces WHERE name=?1 RETURNING client",
            [name],
            |r| r.get(0),
        )
        .optional()?
        .context("unknown workspace")?;
    // Timestamps alone cannot distinguish two workspaces created in the same second.
    tx.execute(
        "UPDATE contract_warnings SET workspace_removed=1 WHERE workspace=?1",
        [name],
    )?;
    record(
        tx,
        "workspace-remove",
        operator,
        json!({"name":name,"client":client}),
    )
}

#[derive(Clone, Copy, Default)]
pub struct Terms<'a> {
    pub reason: Option<&'a str>,
    pub share_memory: bool,
    pub share_sign_in: bool,
    pub contracts: &'a [String],
}

/// Replace a connection, or disconnect when no reason is supplied.
///
/// # Errors
/// Rejects unsafe reasons, unknown spaces and links between workspaces.
pub fn connect(
    store: &Store,
    from: &str,
    to: &str,
    terms: Terms<'_>,
    operator: &str,
) -> Result<Vec<String>> {
    let Terms {
        reason,
        share_memory: share,
        share_sign_in,
        contracts: paths,
    } = terms;
    let contracts = contracts::validate(paths)?;
    let mut missing = Vec::new();
    let (workspace, consumer) = from.split_once('/').context("expected WORKSPACE/SPACE")?;
    let (other, dependency) = to.split_once('/').context("expected WORKSPACE/SPACE")?;
    ensure!(
        workspace == other,
        "Spaces in different workspaces cannot be connected."
    );
    ensure!(consumer != dependency, "A space cannot use itself.");
    let tx = history::immediate(&store.connection)?;
    let previous = tx
        .query_row(
            "SELECT reason,share_memory,share_sign_in,contracts FROM space_connections
         WHERE workspace=?1 AND user_space=?2 AND used_space=?3",
            params![workspace, consumer, dependency],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    if share_sign_in || previous.as_ref().is_some_and(|p| p.2) {
        sign_in::check_connection(store, from, to, share_sign_in)?;
    }
    let action = if let Some(text) = reason {
        ensure!(
            text.len() <= 300,
            "connection reason may contain at most 300 bytes"
        );
        check_text(text)?;
        let mut exists = tx.prepare("SELECT 1 FROM spaces WHERE workspace=?1 AND name=?2")?;
        for name in [consumer, dependency] {
            ensure!(
                exists.exists([workspace, name])?,
                "Space {workspace}/{name} does not exist."
            );
        }
        if !contracts.is_empty() {
            missing = contracts::missing(store, to, &contracts)?;
        }
        tx.execute(
            "INSERT INTO space_connections(workspace,user_space,used_space,reason,share_memory,
             added_at,share_sign_in,contracts) VALUES(?1,?2,?3,?4,?5,unixepoch(),?6,?7)
             ON CONFLICT(workspace,user_space,used_space) DO UPDATE SET
             reason=excluded.reason,share_memory=excluded.share_memory,share_sign_in=excluded.share_sign_in,
             contracts=excluded.contracts,added_at=excluded.added_at",
            params![workspace, consumer, dependency, text, share, share_sign_in,
                serde_json::to_string(&contracts)?],
        )?;
        "space-connect"
    } else {
        ensure!(previous.is_some(), "unknown connection");
        tx.execute(
            "DELETE FROM space_connections WHERE workspace=?1 AND user_space=?2 AND used_space=?3",
            params![workspace, consumer, dependency],
        )?;
        "space-disconnect"
    };
    let mut details = json!({"from":from,"to":to,"reason":reason,"share_memory":share,
        "previous":previous.as_ref().map(|(text,memory,_,_)|(text,memory))});
    if !contracts.is_empty() {
        details["contracts"] = json!(contracts);
    }
    if let Some((_, _, _, raw)) = &previous
        && raw != "[]"
    {
        details["previous_contracts"] = serde_json::from_str(raw)?;
    }
    if share_sign_in || previous.as_ref().is_some_and(|p| p.2) {
        details["share_sign_in"] = share_sign_in.into();
        details["previous_share_sign_in"] = json!(previous.map(|p| p.2));
    }
    record(tx, action, operator, details)?;
    Ok(missing)
}

/// Add a checkout or move an existing registration, preserving its identity.
///
/// # Errors
/// Rejects conflicting registrations, unverifiable moves and busy spaces.
pub fn save(
    store: &Store,
    mut space: Registration,
    previous: Option<&Registration>,
    same_project: bool,
    operator: &str,
) -> Result<()> {
    ensure!(
        valid_name(&space.name) && valid_name(&space.workspace),
        "invalid workspace or space name"
    );
    let tx = history::immediate(&store.connection)?;
    let all = registrations(Some(store))?;
    sign_in::check_checkout(store, &space.root)?;
    validate_location(&all, &space, previous)?;
    let root = space.root.to_str().context("expected a UTF-8 folder")?;
    ensure!(
        space.root.canonicalize()? == space.root,
        "checkout folder changed"
    );
    let tracker = space
        .tracker_path
        .as_deref()
        .map(|p| p.to_str().context("expected a UTF-8 tracker folder"))
        .transpose()?;
    let definition = space
        .definition
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let action = if let Some(old) = previous {
        ensure!(
            all.contains(old)
                && old.key() == space.key()
                && old.target == space.target
                && old.tracker == space.tracker,
            "space changed during move"
        );
        overview::idle(store, old)?;
        space.repository = checkout::verify_move(old, &space.root, same_project)?;
        tx.execute(
            "UPDATE spaces SET root=?1,repository=?2,definition=?3,tracker_path=?4
            WHERE workspace=?5 AND name=?6",
            params![
                root,
                space.repository,
                definition,
                tracker,
                space.workspace,
                space.name
            ],
        )?;
        "space-move"
    } else {
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM client_workspaces WHERE name=?1)",
                [&space.workspace],
                |r| r.get::<_, bool>(0)
            )?,
            "unknown workspace"
        );
        space.repository = checkout::repository(&space.root)?;
        space.added_at = tx.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        space.identity = checkout::new_identity(&tx, &space.root, space.added_at)?;
        tx.execute("INSERT INTO spaces(workspace,name,target_workspace,target_project,root,identity,
            repository,definition,tracker,tracker_path,added_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![space.workspace,space.name,space.target.workspace,space.target.project,root,space.identity,
                space.repository,definition,space.tracker,tracker,space.added_at])?;
        "space-add"
    };
    record(
        tx,
        action,
        operator,
        json!({"space":space,"previous":previous,"same_project":same_project}),
    )
}

/// Remove only registry rows, including incident connections.
///
/// # Errors
/// Refuses busy spaces, sign-ins still in use by other spaces or unacknowledged loss of moved history.
pub fn remove(store: &Store, key: &str, forget: bool, operator: &str) -> Result<Option<String>> {
    let tx = history::immediate(&store.connection)?;
    let space = registrations(Some(store))?
        .into_iter()
        .find(|s| s.key() == key)
        .context("unknown space")?;
    let (previous, borrowed) = sign_in::before_removal(store, key)?;
    overview::idle(store, &space)?;
    ensure!(
        forget || checkout::path_hash(&space.root) == space.identity,
        "Use --forget-moved-history to confirm that previous runs, usage, solutions and instruction decisions will no longer be assigned to this folder."
    );
    tx.execute(
        "DELETE FROM spaces WHERE workspace=?1 AND name=?2",
        params![space.workspace, space.name],
    )?;
    let mut details = json!({"space":space,"forget_moved_history":forget});
    if previous.is_some() {
        details["sign_in"] = json!(previous);
    }
    let retained = if previous.is_some() || borrowed {
        let notice = "An unregistered checkout uses the machine sign-in.";
        Some(match sign_in::release(&tx, previous.as_deref())? {
            Some(message) => format!("{message} {notice}"),
            None => notice.to_owned(),
        })
    } else {
        None
    };
    details["operator"] = operator.into();
    history::append(&tx, &history::Entry::space_removal(&space, details))?;
    tx.commit()?;
    Ok(retained)
}

pub(crate) fn memory(store: &Store, from: &str, to: &str) -> Result<()> {
    if from == to {
        return Ok(());
    }
    let all = registrations(Some(store))?;
    let source = all.iter().find(|space| space.identity == from);
    let destination = all.iter().find(|space| space.identity == to);
    match (source, destination) {
        (None, None) => Ok(()),
        (Some(a), Some(b)) if a.workspace == b.workspace => {
            ensure!(store.connection.prepare("SELECT 1 FROM space_connections WHERE workspace=?1
                AND share_memory=1 AND ((user_space=?2 AND used_space=?3) OR (user_space=?3 AND used_space=?2))")?
                .exists(params![a.workspace,a.name,b.name])?,
                "Memory sharing requires space connect {} {} --reason TEXT --share-memory",b.key(),a.key());
            Ok(())
        }
        (Some(_), Some(_)) => anyhow::bail!("Spaces in different workspaces cannot share memory."),
        _ => anyhow::bail!(
            "Use space add to register both checkouts in the same workspace before using space connect with --share-memory."
        ),
    }
}
