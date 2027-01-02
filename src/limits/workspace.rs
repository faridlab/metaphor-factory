//! Workspace membership is evaluated on the same connection as admission.
use std::path::Path;

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{BTreeMap, Budget, Limits, RunId, Scope, Store, Total, clock, totals};
use crate::{
    spaces, spend,
    store::{SPACES_VERSION, schema_version},
};

pub type WorkspaceLimits = BTreeMap<String, WorkspaceBudget>;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceBudget {
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<Budget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    day: Option<Budget>,
}

impl WorkspaceBudget {
    #[must_use]
    pub fn limits(self) -> Limits {
        [
            (Scope::Workspace, self.total),
            (Scope::WorkspaceDay, self.day),
        ]
        .into_iter()
        .filter_map(|(scope, cap)| cap.filter(Budget::configured).map(|cap| (scope, cap)))
        .collect()
    }
}

impl Scope {
    pub(super) fn is_workspace(self) -> bool {
        matches!(self, Self::Workspace | Self::WorkspaceDay)
    }

    pub(super) fn label(self, workspace: Option<&str>) -> String {
        match workspace {
            Some(name) if self.is_workspace() => format!("{self} {name}"),
            _ => self.to_string(),
        }
    }
}

// Public targets contain the full digest of the registered workspace name.
// Older removals can only be attributed while their private fields survive.
pub(super) const MEMBERSHIP: &str = ",
    (EXISTS(SELECT 1 FROM spaces s WHERE s.identity=u.project AND s.workspace=?9)
     OR EXISTS(SELECT 1 FROM history_entries h
        WHERE h.action='space-remove' AND h.target='space:'||?10||':'||u.project
          AND h.at>=unixepoch(a.started_at))
     OR EXISTS(SELECT 1 FROM history_entries h JOIN history_details d USING(seq)
        WHERE h.action='space-remove' AND h.target='registry' AND h.at>=unixepoch(a.started_at)
          AND json_extract(d.document,'$.fields.space.workspace')=?9
          AND json_extract(d.document,'$.fields.space.identity')=u.project)) AS in_workspace";

#[derive(Serialize)]
pub struct Window {
    #[serde(flatten)]
    metrics: spend::Metrics,
    calls: u64,
    calls_without_cost: u64,
}

pub type WorkspaceUsage = BTreeMap<&'static str, Window>;

impl Store {
    #[must_use]
    pub fn with_workspace_limits(mut self, limits: WorkspaceLimits) -> Self {
        self.workspace_limits = limits;
        self.limits_configured = true;
        self
    }

    pub(crate) fn unknown_limits(&self) -> rusqlite::Result<Vec<String>> {
        self.unknown_names(self.workspace_limits.keys())
    }

    pub(crate) fn unknown_rules(&self) -> rusqlite::Result<Vec<String>> {
        self.unknown_names(self.rule_names.iter())
    }

    fn unknown_names<'a>(
        &self,
        names: impl Iterator<Item = &'a String>,
    ) -> rusqlite::Result<Vec<String>> {
        let mut unknown = Vec::new();
        let mut names = names.peekable();
        if names.peek().is_some() {
            let db = &self.connection;
            if schema_version(db)? < SPACES_VERSION {
                return Ok(names.cloned().collect());
            }
            let mut query = db.prepare("SELECT 1 FROM client_workspaces WHERE name=?1")?;
            for name in names {
                if !query.exists([name])? {
                    unknown.push(name.clone());
                }
            }
        }
        Ok(unknown)
    }

    /// # Errors
    /// Rejects every unregistered name before dispatch.
    pub fn check_workspace_limits(&self) -> anyhow::Result<()> {
        let unknown = self.unknown_limits()?;
        anyhow::ensure!(
            unknown.is_empty(),
            "workspace_limits names the unknown workspace {}. Correct the name or add the workspace.",
            unknown.join(", ")
        );
        let unknown = self.unknown_rules()?;
        anyhow::ensure!(
            unknown.is_empty(),
            "workspace_rules names the unknown workspace {}. Correct the name or add the workspace.",
            unknown.join(", ")
        );
        Ok(())
    }

    fn configured_workspace(&self, name: Option<String>) -> Option<String> {
        name.filter(|key| self.workspace_limits.contains_key(key))
    }

    pub(super) fn project_workspace(&self, identity: &str) -> rusqlite::Result<Option<String>> {
        if self.workspace_limits.is_empty() || schema_version(&self.connection)? < SPACES_VERSION {
            return Ok(None);
        }
        let name = self
            .connection
            .query_row(
                "SELECT workspace FROM spaces WHERE identity=?1",
                [identity],
                |row| row.get(0),
            )
            .optional()?;
        Ok(self.configured_workspace(name))
    }

    pub(super) fn run_workspace(&self, id: RunId) -> rusqlite::Result<Option<String>> {
        let db = &self.connection;
        if self.workspace_limits.is_empty() || schema_version(db)? < SPACES_VERSION {
            return Ok(None);
        }
        // An unregistered latest identity must not fall back to a reused target.
        let sql = format!(
            "WITH target(w,p,recorded_w,recorded_p) AS (
                SELECT {},x.workspace,x.project FROM runs r
                LEFT JOIN queue_entries q ON q.run_id=r.id
                LEFT JOIN run_controls x ON x.run_id=r.id WHERE r.id=?1)
             SELECT workspace FROM spaces WHERE identity=coalesce(
                (SELECT u.project FROM attempts a JOIN attempt_usage u ON u.attempt_id=a.id
                 WHERE a.run_id=?1 ORDER BY a.id DESC LIMIT 1),
                (SELECT s.identity FROM target JOIN spaces s
                 ON s.target_workspace=coalesce(w,recorded_w) AND s.target_project=coalesce(p,recorded_p)))",
            crate::queue::TARGET_COLUMNS);
        let name = db
            .query_row(&sql, [id.get()], |row| row.get(0))
            .optional()?;
        Ok(self.configured_workspace(name))
    }

    pub(super) fn merged_limits(&self, workspace: Option<&str>) -> Limits {
        let mut limits = self.limits.clone();
        if let Some(cap) = workspace.and_then(|name| self.workspace_limits.get(name)) {
            limits.extend(cap.limits());
        }
        limits
    }

    /// # Errors
    /// Returns a database error if the selected checkout cannot be resolved.
    pub fn project_limits(&self, root: &Path) -> rusqlite::Result<Limits> {
        if self.workspace_limits.is_empty() {
            return Ok(self.limits.clone());
        }
        let identity = spaces::identity(&self.connection, root)?;
        let name = self.project_workspace(&identity)?;
        Ok(self.merged_limits(name.as_deref()))
    }

    pub(crate) fn run_limits(&self, id: RunId) -> rusqlite::Result<Limits> {
        let name = self.run_workspace(id)?;
        Ok(self.merged_limits(name.as_deref()))
    }

    /// # Errors
    /// Returns a database error if the current workspace counters cannot be read.
    pub fn workspace_usage(&self) -> rusqlite::Result<BTreeMap<String, WorkspaceUsage>> {
        let tx = self.connection.unchecked_transaction()?;
        self.workspace_usage_at(&tx, clock(&tx)?)
    }

    pub(crate) fn workspace_usage_at(
        &self,
        db: &Connection,
        now: i64,
    ) -> rusqlite::Result<BTreeMap<String, WorkspaceUsage>> {
        let mut result = BTreeMap::new();
        if self.workspace_limits.is_empty() || schema_version(db)? < SPACES_VERSION {
            return Ok(result);
        }
        let first = db.query_row("SELECT min(id) FROM runs", [], |row| {
            row.get::<_, Option<i64>>(0)
        })?;
        for (name, budget) in &self.workspace_limits {
            let limits = budget.limits();
            let mut history = if let Some(id) = first {
                let run = RunId::new(id).map_err(|_| rusqlite::Error::InvalidQuery)?;
                totals(db, run, "", now, &limits, None, Some(name))?
            } else {
                BTreeMap::new()
            };
            let mut windows = WorkspaceUsage::new();
            for (scope, cap) in limits {
                let total: Total = history.remove(&scope).unwrap_or_default();
                let key = if scope == Scope::Workspace {
                    "total"
                } else {
                    "day"
                };
                windows.insert(
                    key,
                    Window {
                        metrics: spend::metrics(&total, now, cap),
                        calls: total.calls,
                        calls_without_cost: total.calls - total.priced,
                    },
                );
            }
            result.insert(name.clone(), windows);
        }
        Ok(result)
    }
}
