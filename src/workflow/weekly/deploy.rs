//! Explicit operator commands only. A deployment never dispatches a workflow.
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    LocalLease, Operator, Store, digest, extensions, model_policy, private_dir, release, safety,
};
use crate::{
    history::{self, Refused},
    secret_scan::Scanner,
};

mod orcargo;
pub(crate) mod probe;
pub(crate) mod receipts;
mod recorded;
pub(crate) mod recovery;
mod rollout;
mod stages;
pub use recorded::recorded;
pub(crate) mod signing;
#[cfg(test)]
pub(crate) mod tests;

use orcargo::Host;
use receipts::{Phase, Record, Session};

#[derive(clap::Subcommand)]
pub enum Action {
    /// Install an approved and published release.
    Start {
        target: String,
        #[arg(long)]
        release: String,
    },
    /// Inspect the last deployment and reconcile interrupted work.
    Show { target: String },
    /// Confirm a single production deployment at a terminal.
    Approve {
        target: String,
        #[arg(long)]
        release: String,
        #[arg(long)]
        operator: String,
    },
    /// Confirm one wider share of requests at an operator terminal.
    Widen {
        target: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        operator: Option<String>,
    },
    /// Confirm the return to the previous version.
    Back {
        target: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        operator: Option<String>,
    },
    /// Close a pending deployment after manual recovery without changing the stack.
    Settle {
        target: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        operator: Option<String>,
        #[arg(long)]
        reason: String,
    },
    /// Plant a failed check and prove recovery on a test target.
    Practise { target: String },
    /// List test targets that need practice without starting programs.
    Due,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Test,
    Production,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Way {
    Propose,
    Automatic,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rate {
    command: Vec<String>,
    maximum: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub(crate) repository: String,
    kind: Kind,
    orcargo: PathBuf,
    settings: PathBuf,
    environment: String,
    services: Vec<String>,
    checks: BTreeMap<String, Vec<String>>,
    error_rate: Option<Rate>,
    data_check: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restart: Option<Vec<String>>,
    #[serde(skip)]
    recovery_source: Option<(PathBuf, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stages: Option<stages::Settings>,
    #[serde(skip)]
    stage_source: Option<(PathBuf, String)>,
    way_back: Way,
    practice_days: u32,
    seconds: u32,
}

#[derive(Clone, Serialize, Deserialize)]
struct Release {
    digest: String,
    approval: String,
    previous: String,
    version: String,
    migration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    migrations: Option<String>,
}

impl Release {
    fn require_upgrade(&self, previous: &str) -> Result<()> {
        ensure!(
            release::semver(&self.version)? > release::semver(previous)?,
            "release must be newer than the running version"
        );
        Ok(())
    }
}

fn hash(value: &impl Serialize) -> Result<String> {
    Ok(digest(&serde_json::to_vec(value)?))
}

fn now() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn confirm(expected: &str) -> Result<()> {
    safety::require_operator()?;
    eprintln!("Type {expected} to confirm");
    let mut answer = String::new();
    std::io::BufReader::new(std::io::stdin().lock().take(128)).read_line(&mut answer)?;
    ensure!(
        answer.trim_end() == expected,
        Refused::Confirmation("operation was not confirmed")
    );
    safety::check()?;
    Ok(())
}

impl Target {
    fn verify(
        &self,
        repositories: &BTreeMap<String, release::Settings>,
        expected: Option<&str>,
        operator: &Operator<'_>,
    ) -> Result<(Release, PathBuf, String)> {
        let settings = repositories
            .get(&self.repository)
            .context(Refused::Evidence("missing release configuration"))?;
        let view = settings.for_deployment(
            &self.repository,
            expected,
            operator,
            self.recovery_source.is_some() || self.stages.is_some(),
        )?;
        ensure!(
            view["verified"] == true && view["approval"].is_object(),
            Refused::Evidence("published proof required")
        );
        let record = &view["record"];
        let [major, minor, patch]: [u32; 3] = serde_json::from_value(record["base"].clone())?;
        let gates = record["checks"]["gates"]
            .as_array()
            .context(Refused::Evidence("missing full checks"))?;
        let migration = gates
            .iter()
            .find(|gate| gate["name"] == crate::workflow::migrations::NAME)
            .map(|gate| serde_json::from_value(gate["sha256"].clone()))
            .transpose()?;
        Ok((
            Release {
                digest: serde_json::from_value(view["digest"].clone())?,
                approval: hash(&view["approval"])?,
                previous: format!("{major}.{minor}.{patch}"),
                version: serde_json::from_value(record["version"].clone())?,
                migration,
                migrations: view["migrations"].as_str().map(str::to_owned),
            },
            serde_json::from_value(record["source"].clone())?,
            serde_json::from_value(record["commit"].clone())?,
        ))
    }
}

impl Action {
    /// Run a single deployment action under the target lease.
    ///
    /// # Errors
    /// Refuses missing configuration, stale proof, unsafe programs and unattended decisions.
    pub fn execute(
        &self,
        targets: &BTreeMap<String, Target>,
        repositories: &BTreeMap<String, release::Settings>,
        operator: &Operator<'_>,
    ) -> Result<Value> {
        ensure!(
            targets.is_empty() || extensions::operator_file(operator.config),
            "expected an operator configuration outside Git"
        );
        let name = match self {
            Self::Due => {
                let mut due = Vec::new();
                for (name, target) in targets {
                    if target.kind == Kind::Test && target.due(name, operator.state)? {
                        due.push(name);
                    }
                }
                return Ok(json!({"due":due}));
            }
            Self::Start { target, .. }
            | Self::Show { target }
            | Self::Approve { target, .. }
            | Self::Widen { target, .. }
            | Self::Back { target, .. }
            | Self::Settle { target, .. }
            | Self::Practise { target } => target,
        };
        let config = targets
            .get(name)
            .context("configure the deployment target first")?;
        self.require_name(operator)?;
        if matches!(
            self,
            Self::Approve { .. } | Self::Widen { .. } | Self::Back { .. } | Self::Settle { .. }
        ) || (config.kind == Kind::Production && matches!(self, Self::Start { .. }))
        {
            safety::require_operator()?;
        }
        ensure!(
            !matches!(self, Self::Practise { .. }) || config.kind == Kind::Test,
            "practice requires a test target"
        );
        ensure!(
            !matches!(self, Self::Approve { .. }) || config.kind == Kind::Production,
            "approval requires production"
        );
        safety::check()?;
        let store = Store::open_for_write(&operator.state.join("factory.sqlite3"))?;
        let mut session = Session::open(name, config, operator.state)
            .map_err(|_| anyhow::anyhow!("target busy or unsafe deployment settings"))?;
        let _scope = safety::for_store(&store)?;
        let _lease = store.lock_orcargo().context("busy Orcargo environment")?;
        session.authority = self.authority(operator, &store)?;
        if let Some(view) = self.inspect(&session, &store)? {
            return Ok(self.answer(config, view));
        }

        let view = history::deploy(&store, self, name, |start| {
            // Interactive operations check their receipts before asking for confirmation.
            let confirmed = |expected: &str| {
                if operator.approval.is_none() {
                    confirm(expected)?;
                }
                start()
            };
            match self {
                Self::Widen { digest, .. } => return session.widen(digest, confirmed),
                Self::Back { digest, .. } => return session.back(digest, confirmed),
                Self::Settle { digest, reason, .. } => {
                    return session.settle(digest, reason, confirmed);
                }
                _ => {}
            }
            let expected = match self {
                Self::Start { release, .. } | Self::Approve { release, .. } => {
                    Some(release.as_str())
                }
                _ => None,
            };
            let (proof, source, commit) =
                config
                    .verify(repositories, expected, operator)
                    .map_err(|error| {
                        if error.is::<crate::hotfix::containment::Missing>() {
                            return error;
                        }
                        history::verification_error(
                            &error,
                            "check release approval, tag and published files with release verify",
                        )
                    })?;
            if !matches!(self, Self::Practise { .. }) {
                eprintln!("{}", config.plan(proof.migrations.as_deref()));
            }
            self.install(&mut session, &store, &proof, (&source, &commit), start)
        })?;
        Ok(self.answer(config, view))
    }

    fn answer(&self, config: &Target, mut view: Value) -> Value {
        if matches!(
            self,
            Self::Approve { .. } | Self::Start { .. } | Self::Show { .. }
        ) {
            let comparison = view["record"]["release"]["migrations"]
                .as_str()
                .or_else(|| view["approval"]["release"]["migrations"].as_str());
            view["plan"] = json!(config.plan(comparison));
        }
        view
    }

    fn install<'a>(
        &self,
        session: &mut Session<'a>,
        store: &'a Store,
        proof: &Release,
        source: (&Path, &str),
        start: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Value> {
        session.scope = Some((store, source.0.to_owned(), source.1.to_owned()));
        if let Self::Approve { operator, .. } = self {
            let owner = store.approval_operator(operator)?;
            return session.approve(proof, owner, |expected| {
                if session.authority.is_none() {
                    confirm(expected)?;
                }
                start()
            });
        }
        if session.host.config.production() {
            return session.start(proof, false, |expected| {
                confirm(expected)?;
                start()
            });
        }
        if let Some((db, action)) = session.deployment(proof) {
            action.authorize(db, None, || session.host.version())?;
        }
        start()?;
        session.start(proof, matches!(self, Self::Practise { .. }), confirm)
    }

    fn inspect(&self, session: &Session<'_>, store: &Store) -> Result<Option<Value>> {
        let current = session.current()?;
        let inspect = match self {
            Self::Show { .. } => true,
            Self::Back { .. } => current
                .as_ref()
                .is_some_and(|r| matches!(r.phase, Phase::Returning | Phase::Drilling)),
            Self::Widen { .. } | Self::Settle { .. } => false,
            _ => current.as_ref().is_some_and(|r| r.phase.pending()),
        };
        if inspect {
            let view = session.show()?;
            if let Some(before) = current
                && before.phase.pending()
                && let Some(after) = session.current()?
            {
                history::reconcile(store, session.name, &before.view()?, &after.view()?)?;
            }
            return Ok(Some(view));
        }

        Ok(None)
    }
}
