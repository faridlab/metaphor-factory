//! One bounded recovery step per incident. No access to tracker or provider data.
mod approval;
mod database;
mod reasons;
mod recorded;
mod rules;
#[cfg(test)]
mod scenario;
pub(crate) mod steps;
#[cfg(test)]
mod tests;
mod worker;

use crate::{
    history::{self, Entry, Refused},
    limits::clock,
    presence,
    prompts::digest,
    safety,
    store::Store,
    watch,
    workflow::weekly::deploy::Target,
};
use anyhow::{Context, Result, ensure};
pub(crate) use database::retire;
use database::{Observation, Row};
pub(crate) use reasons::message;
pub(crate) use recorded::action_records;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub(crate) use worker::spawn;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    #[serde(rename = "after_release_seconds")]
    after_release: u32,
    #[serde(rename = "confirm_seconds")]
    confirm: u32,
    #[serde(rename = "approval_seconds")]
    approval: u32,
}

impl Settings {
    pub(crate) fn valid(&self, recover: u32, interval: u32) -> bool {
        (60..=86400).contains(&self.after_release)
            && (recover.saturating_add(interval)..=86400).contains(&self.confirm)
            && (60..=3600).contains(&self.approval)
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Restart,
    Rollback,
}

impl Step {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Restart => "restart",
            Self::Rollback => "rollback",
        }
    }
    fn action(self) -> &'static str {
        match self {
            Self::Restart => "recovery-restart",
            Self::Rollback => "recovery-rollback",
        }
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub incident: i64,
    pub target: String,
    pub production: bool,
    pub step: Step,
    pub from: String,
    pub to: String,
    pub deployment: Option<String>,
    pub configuration: String,
}

fn hash(value: &impl Serialize) -> Result<String> {
    Ok(digest(&serde_json::to_vec(value)?))
}

#[derive(clap::Subcommand)]
pub enum Action {
    /// Allow named steps on a test target through a UTC date.
    Allow {
        target: String,
        #[arg(long = "step", required = true)]
        steps: Vec<Step>,
        #[arg(long)]
        until: String,
        #[arg(long)]
        operator: String,
    },
    /// Withdraw the current rule without a prompt.
    Withdraw { target: String },
    /// Authorize one exact plan for the watcher.
    Approve {
        incident: i64,
        #[arg(long)]
        plan: String,
        #[arg(long)]
        operator: String,
    },
    /// Inspect rules and recovery outcomes.
    Status,
    /// Inspect the evidence and authority for one incident.
    Show { incident: i64 },
}

pub struct Controls<'a> {
    pub deployments: &'a BTreeMap<String, Target>,
    pub watch: Option<&'a watch::Settings>,
    pub approval: Option<&'a presence::Settings>,
}

impl Controls<'_> {
    fn target(&self, name: &str) -> Result<(&Target, &Settings)> {
        let settings = self
            .watch
            .and_then(|w| w.recovery(name))
            .context("configure recovery for this target first")?;
        Ok((
            self.deployments.get(name).context("unknown deployment")?,
            settings,
        ))
    }
}

impl Action {
    #[must_use]
    pub fn history_action(&self) -> Option<&'static str> {
        match self {
            Self::Allow { .. } | Self::Withdraw { .. } => Some("recovery-rule"),
            Self::Approve { .. } => Some("recovery-approval"),
            Self::Status | Self::Show { .. } => None,
        }
    }

    /// # Errors
    /// Refuses stale evidence, missing authority and unsafe targets.
    pub fn execute(&self, path: &std::path::Path, controls: &Controls<'_>) -> Result<Value> {
        let store = if self.history_action().is_some() {
            Store::open_for_write(path)?
        } else {
            if !path.try_exists()? && matches!(self, Self::Status) {
                return Ok(json!({"rules":[],"recoveries":[]}));
            }
            Store::open_for_read(path)?
        };
        match self {
            Self::Allow {
                target,
                steps,
                until,
                operator,
            } => rules::allow(&store, controls, target, steps, until, operator),
            Self::Withdraw { target } => rules::withdraw(&store.connection, target),
            Self::Approve {
                incident,
                plan,
                operator,
            } => approval::approve(&store, controls, *incident, plan, operator),
            Self::Status => database::status(&store.connection, controls),
            Self::Show { incident } => database::show(&store.connection, controls, *incident),
        }
    }
}
