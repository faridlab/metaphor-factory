//! Extra context for the data views, independent of the built-in page labels.
use super::{
    Clock, Config, Decision, Identity, List, Path, RunId, Serialize, Store, Words, command,
};
use crate::console::work::{self, Stage};
use metaphor_factory::run::RunStatus;
use std::collections::BTreeSet;

pub(super) fn stage(value: Stage) -> Words {
    match value {
        Stage::Waiting => Words::new("waiting", "Queued"),
        Stage::Approval => Words::new("approval", "Approval"),
        Stage::Done => Words::new("approved", "Approved"),
        _ => value.words(),
    }
}

#[derive(Serialize)]
pub(super) struct Reason {
    #[serde(flatten)]
    words: Words,
    #[serde(flatten)]
    coverage: Option<Coverage>,
}

#[derive(Serialize)]
struct Coverage {
    binds: Option<String>,
}

impl Reason {
    pub fn new(config: &Config, store: &Store, id: RunId, words: Words) -> anyhow::Result<Self> {
        let coverage = if words.code == "limit" {
            Some(Coverage {
                binds: store.limit_coverage(id, &config.providers)?,
            })
        } else {
            None
        };
        Ok(Self { words, coverage })
    }
}

#[derive(Serialize)]
pub(super) struct Pause {
    paused: bool,
    pub code: &'static str,
    pub sentence: String,
}

pub(super) fn pause(config: &Config, stopped: bool, items: &[Decision]) -> Option<Pause> {
    let (code, sentence) = if stopped {
        (
            "stopped",
            "The queue or the Factory is stopped. No new work can start.".into(),
        )
    } else if config.decision_limits.full(items, None) {
        (
            "decisions_open",
            format!(
                "{} decisions are open. The limit is {}. Only hotfixes and repairs can still start.",
                items.len(),
                config.decision_limits.total
            ),
        )
    } else {
        return None;
    };
    Some(Pause {
        paused: true,
        code,
        sentence,
    })
}

#[derive(Serialize)]
pub(super) struct Provider {
    pub(super) name: String,
    pub(super) state: Words,
    pub(super) retry_at: Option<String>,
}

/// The accounts that are paused now, with why and until when.
pub(super) fn pauses(
    config: &Config,
    store: Option<&Store>,
) -> anyhow::Result<Vec<(String, Words, i64)>> {
    let waits = store
        .map(|db| db.provider_waits(config.limit_checks))
        .transpose()?
        .unwrap_or_default();
    let paused = store
        .map(Store::paused_accounts)
        .transpose()?
        .unwrap_or_default();
    Ok(paused
        .into_iter()
        .map(|(key, until, check)| {
            if check {
                let next = waits
                    .iter()
                    .find(|wait| wait["provider"] == key.as_str())
                    .and_then(|wait| wait["next_check"].as_i64());
                let state = Words::new(
                    "rate_limited",
                    "The provider must pass a check before work continues.",
                );
                (key, state, next.map_or(until, |time| time.max(until)))
            } else {
                let state = Words::new("paused", "The provider asked for a short pause.");
                (key, state, until)
            }
        })
        .collect())
}

pub(super) fn providers(
    config: &Config,
    store: Option<&Store>,
    clock: &Clock,
) -> anyhow::Result<Vec<Provider>> {
    let paused = pauses(config, store)?;
    let configured: BTreeSet<_> = config
        .providers
        .entries()
        .iter()
        .map(|entry| entry.adapter.as_str())
        .collect();
    let mut rows = Vec::new();
    for provider in configured {
        if paused.iter().all(|(key, ..)| key != provider) {
            rows.push(Provider {
                name: super::name(provider),
                state: Words::new("available", "No trouble is recorded."),
                retry_at: None,
            });
        }
        // A separate sign-in adds an identifier after the provider. Never show it.
        for (key, state, retry) in paused
            .iter()
            .filter(|(key, ..)| key.split('@').next() == Some(provider))
        {
            rows.push(Provider {
                name: if key == provider {
                    super::name(provider)
                } else {
                    let spaces = store
                        .map(|db| metaphor_factory::spaces::Account::users(db, key))
                        .transpose()?
                        .unwrap_or_default();
                    let spaces = if spaces.is_empty() {
                        "separate sign-in".to_owned()
                    } else {
                        spaces.join(", ")
                    };
                    format!("{} ({spaces})", super::name(provider))
                },
                state: *state,
                retry_at: clock.unix(*retry),
            });
        }
    }
    Ok(rows)
}

#[derive(Serialize)]
pub(super) struct Failure {
    #[serde(flatten)]
    identity: Identity,
    reason: Words,
    failed_at: Option<String>,
    command: Option<String>,
}

pub(super) fn failed(
    config: &Config,
    store: Option<&Store>,
    path: &Path,
    clock: &Clock,
) -> anyhow::Result<List<Failure>> {
    let Some(db) = store else {
        return Ok(List::empty());
    };
    let mut rows = Vec::new();
    for entry in db.run_page(None, None)? {
        if !matches!(
            entry.recorded_status,
            RunStatus::Failed | RunStatus::NotReproduced
        ) {
            continue;
        }
        let record = db.stage_record(entry.id)?;
        if record.replaced
            || record
                .status_seconds
                .is_none_or(|age| !(0..86_400).contains(&age))
        {
            continue;
        }
        let audit = config.audit(db, entry.id)?;
        let code = audit
            .stop
            .as_ref()
            .map_or(entry.recorded_status.as_str(), |stop| stop.code.as_str());
        rows.push(Failure {
            identity: Identity::new(&audit.run, entry.project.as_ref()),
            reason: work::stop_words(code),
            failed_at: record.changed_at.and_then(|time| clock.unix(time)),
            command: (code != "secret")
                .then(|| command(path, &format!("console show {}", entry.id.get()))),
        });
    }
    rows.sort_by(|a, b| b.failed_at.cmp(&a.failed_at));
    Ok(rows.into_iter().collect())
}
