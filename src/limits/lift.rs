//! Determine which changes admit a retry without depending on publication status.
use super::{
    BTreeMap, Budget, Limits, Reached, RunId, Scope, Store, Total, WorkspaceLimits, clock, reached,
    totals,
};
use crate::{registry::Registry, store::StoreError};
use rusqlite::OptionalExtension;

pub(super) fn spent<'a>(
    limits: &'a Limits,
    history: &'a BTreeMap<Scope, Total>,
    now: i64,
    workspace: Option<&'a str>,
) -> impl Iterator<Item = Reached> + 'a {
    limits.iter().flat_map(move |(&scope, cap)| {
        let total = &history[&scope];
        let seconds = total.wall_seconds(now);
        [
            ("sessions", reached(&total.sessions, cap.sessions.as_ref())),
            ("attempts", reached(&total.attempts, cap.attempts.as_ref())),
            ("wall_seconds", reached(&seconds, cap.wall_seconds.as_ref())),
            ("tokens", reached(&total.tokens, cap.tokens.as_ref())),
            ("cost_usd", reached(&total.cost, cap.cost_usd.as_ref())),
        ]
        .into_iter()
        .filter_map(move |(metric, values)| {
            values.map(|pair| Reached::new(scope, workspace, metric, pair))
        })
    })
}

impl Budget {
    pub(super) fn value(self, metric: &str) -> Option<String> {
        match metric {
            "sessions" => self.sessions.map(|n| n.to_string()),
            "attempts" => self.attempts.map(|n| n.to_string()),
            "wall_seconds" => self.wall_seconds.map(|n| n.to_string()),
            "tokens" => self.tokens.map(|n| n.to_string()),
            "cost_usd" => self.cost_usd.map(|n| n.to_string()),
            _ => None,
        }
    }
}

/// The operator limits of one store, for a second read-only connection.
#[derive(Clone)]
pub struct LimitSettings {
    limits: Limits,
    workspaces: WorkspaceLimits,
    entries: BTreeMap<String, Limits>,
    configured: bool,
}

/// Guidance for the current spending hold.
pub struct LimitAction(Advice);

enum Advice {
    Raise(Vec<(Reached, String)>),
    Release(&'static str),
    Provider,
    Inspect,
}

/// An available console choice for a spending hold.
pub struct LimitOption {
    pub label: String,
    pub args: String,
    pub recommendation: Option<String>,
}

impl LimitAction {
    #[must_use]
    pub fn options(&self, id: i64) -> Vec<LimitOption> {
        match &self.0 {
            Advice::Raise(raises) => raises.iter().map(|(limit, value)| {
                let scope = limit.scope;
                let metric = limit.metric;
                let currency = if metric == "cost_usd" { "$" } else { "" };
                LimitOption {
                    label: if raises.len() == 1 {
                        format!("Raise the limit to {currency}{value}")
                    } else {
                        format!("Raise the {} {metric} limit to {currency}{value}", limit.label())
                    },
                    args: format!(
                        "run raise-limit {id} --scope {scope} --metric {metric} --value {value} --operator \"$OPERATOR\" --reason \"$REASON\""
                    ),
                    recommendation: (!daily(scope) && metric != "sessions").then(|| {
                        format!("The {} {metric} total for the retry is {} against a limit of {}.", limit.label(), limit.used, limit.limit)
                    }),
                }
            }).collect(),
            Advice::Release(_) => vec![LimitOption {
                label: "Release the hold".into(),
                args: release(id),
                recommendation: None,
            }],
            Advice::Provider | Advice::Inspect => Vec::new(),
        }
    }

    #[must_use]
    pub fn sentence(&self, id: i64, command: impl Fn(&str) -> String) -> String {
        match &self.0 {
            Advice::Raise(raises) => {
                let commands = self
                    .options(id)
                    .iter()
                    .map(|option| format!("`{}`", command(&option.args)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let each = if raises.len() > 1 {
                    "Run all of these in your own terminal before restarting the run and confirm the run ID each time"
                } else {
                    "In your own terminal, run the following command and confirm the run ID"
                };
                format!("{each}. {commands}.")
            }
            Advice::Release(reason) => format!(
                "{reason} In your own terminal, run `{}` and confirm the run ID.",
                command(&release(id))
            ),
            Advice::Provider => format!(
                "The provider's own limit still binds. A per-run raise only changes global limits. Ask the owner to raise the provider limit in the operator settings, then run `{}` in your own terminal and confirm the run ID.",
                command(&release(id))
            ),
            Advice::Inspect => format!(
                "Factory cannot tell which command lifts this limit. Read the hold with `{}` in your own terminal. Releasing the hold keeps the current limits.",
                command(&inspect(id))
            ),
        }
    }

    #[must_use]
    pub(crate) fn primary_args(&self, id: i64) -> String {
        let mut options = self.options(id);
        if options.len() == 1 {
            options.remove(0).args
        } else {
            inspect(id)
        }
    }
}

fn release(id: i64) -> String {
    format!("run release-limit {id}")
}

fn inspect(id: i64) -> String {
    format!("console show {id}")
}

fn daily(scope: Scope) -> bool {
    matches!(scope, Scope::Day | Scope::WorkspaceDay)
}

fn value_at_least(metric: &str, value: &str, limit: &str) -> bool {
    if metric == "cost_usd" {
        value
            .parse::<f64>()
            .ok()
            .zip(limit.parse::<f64>().ok())
            .is_some_and(|(v, cap)| v >= cap)
    } else {
        value
            .parse::<u128>()
            .ok()
            .zip(limit.parse::<u128>().ok())
            .is_some_and(|(v, cap)| v >= cap)
    }
}

impl Store {
    #[must_use]
    pub fn limit_settings(&self) -> LimitSettings {
        LimitSettings {
            limits: self.limits.clone(),
            workspaces: self.workspace_limits.clone(),
            entries: self.entry_limits.clone(),
            configured: self.limits_configured,
        }
    }

    #[must_use]
    pub fn with_limit_settings(mut self, settings: LimitSettings) -> Self {
        self.limits = settings.limits;
        self.workspace_limits = settings.workspaces;
        self.entry_limits = settings.entries;
        self.limits_configured = settings.configured;
        self
    }

    /// Load current per-provider ceilings for read-only recovery guidance.
    #[must_use]
    pub fn with_provider_budgets(mut self, registry: &Registry) -> Self {
        self.entry_limits = registry
            .entries()
            .iter()
            .map(|entry| (entry.id.clone(), entry.limits.clone()))
            .collect();
        self
    }

    pub(crate) fn lift_limit(&self, id: RunId) -> Result<LimitAction, StoreError> {
        if crate::store::schema_version(&self.connection)? < crate::store::LIMITS_VERSION {
            return Ok(LimitAction(Advice::Inspect));
        }
        let saved = self
            .connection
            .query_row(
                "SELECT h.reason,unixepoch(c.waiting_since)
             FROM limit_holds h LEFT JOIN run_controls c USING(run_id)
             WHERE h.run_id=?1 AND h.released=0",
                [id.get()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .optional()?;
        let Some((raw, since)) = saved else {
            return Ok(LimitAction(Advice::Inspect));
        };
        let Some(hold) = Reached::parse(&raw) else {
            return Ok(LimitAction(Advice::Inspect));
        };
        let advice = if self.limits_configured {
            self.budget_advice(id, &hold, since)?
        } else {
            raises(vec![hold])
        };
        Ok(LimitAction(advice))
    }

    fn budget_advice(
        &self,
        id: RunId,
        hold: &Reached,
        since: Option<i64>,
    ) -> rusqlite::Result<Advice> {
        let db = &self.connection;
        let workspace = self.run_workspace(id)?;
        let global = self.effective_limits(id, workspace.as_deref())?;
        let cap_value =
            |caps: &Limits| caps.get(&hold.scope).and_then(|cap| cap.value(hold.metric));
        let global_value = cap_value(&global);
        let now = clock(db)?;
        let (midnight, _) = super::wait::day(db, now)?;
        let new_day = daily(hold.scope) && since.is_some_and(|since| since < midnight);
        let moved = hold.scope.is_workspace() && hold.workspace != workspace;
        let carry = !new_day && !moved && hold.metric != "sessions";
        let project: Option<String> = db
            .query_row(
                "SELECT u.project FROM attempt_usage u JOIN attempts a ON a.id=u.attempt_id
             WHERE a.run_id=?1 ORDER BY a.id DESC LIMIT 1",
                [id.get()],
                |row| row.get(0),
            )
            .optional()?;
        let read = |caps: &Limits, provider: Option<&str>| -> rusqlite::Result<Vec<Reached>> {
            let name = workspace.as_deref();
            let history = totals(
                db,
                id,
                project.as_deref().unwrap_or_default(),
                now,
                caps,
                provider,
                name,
            )?;
            Ok(spent(caps, &history, now, name)
                .filter(|reason| reason.scope != Scope::Project || project.is_some())
                .collect())
        };

        // Admission checks the global ceilings first, and their totals include
        // the provider's calls. An equal provider ceiling does not identify the source.
        let mut provider = None;
        if global_value.as_ref() != Some(&hold.limit) {
            let mut matching = self
                .entry_limits
                .iter()
                .filter(|(_, limits)| cap_value(limits).as_ref() == Some(&hold.limit));
            provider = matching.next();
            if matching.next().is_some() {
                return Ok(Advice::Inspect);
            }
        }
        if let Some((entry, limits)) = provider
            // Recorded use above the ceiling includes a review reservation that the
            // totals no longer show. A project without usage cannot be totalled.
            && (carry
                && (hold.used != hold.limit
                    || hold.scope == Scope::Project && project.is_none())
                && value_at_least(hold.metric, &hold.used, &hold.limit)
                || read(limits, Some(entry))?
                    .iter()
                    .any(|row| row.scope == hold.scope && row.metric == hold.metric))
        {
            return Ok(Advice::Provider);
        }

        let mut binding = read(&global, None)?;
        if carry
            && provider.is_none()
            && let Some(value) = global_value.as_ref()
            && value_at_least(hold.metric, &hold.used, value)
        {
            keep_recorded(&mut binding, hold, value);
        }
        if !binding.is_empty() {
            return Ok(raises(binding));
        }
        let workspace_limit_removed = hold
            .workspace
            .as_ref()
            .is_some_and(|name| !self.workspace_limits.contains_key(name));
        Ok(if moved && !workspace_limit_removed {
            Advice::Release("The run has left the workspace that held it.")
        } else if workspace_limit_removed || (global_value.is_none() && provider.is_none()) {
            Advice::Release("The recorded limit has been removed.")
        } else if new_day {
            Advice::Release(
                "A new local day has started and the current budget permits another call.",
            )
        } else if hold.metric == "sessions" {
            Advice::Release("A provider session is free again.")
        } else if global_value.is_some_and(|value| {
            value != hold.limit && value_at_least(hold.metric, &value, &hold.limit)
        }) {
            Advice::Release("The higher limit now permits another call.")
        } else {
            Advice::Inspect
        })
    }
}

// The saved use can include a review reservation that is gone from the totals.
fn keep_recorded(binding: &mut Vec<Reached>, hold: &Reached, value: &str) {
    if let Some(reason) = binding
        .iter_mut()
        .find(|row| row.scope == hold.scope && row.metric == hold.metric)
    {
        if value_at_least(hold.metric, &hold.used, &reason.used) {
            reason.used.clone_from(&hold.used);
        }
    } else {
        binding.push(Reached::new(
            hold.scope,
            hold.workspace.as_deref(),
            hold.metric,
            (hold.used.clone(), value.to_owned()),
        ));
    }
}

fn raises(binding: Vec<Reached>) -> Advice {
    binding
        .into_iter()
        .map(|hold| hold.higher_value().map(|value| (hold, value)))
        .collect::<Option<Vec<_>>>()
        .map_or(Advice::Inspect, Advice::Raise)
}
