use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{Monitor, Responder, Store, redact, safety};
use crate::dit::DitError;
use crate::model_policy::Provider;
use crate::prompts;
use crate::provider::{Adapter, ProviderError, Request};
use crate::run::{RunId, RunStatus};
use crate::secret_scan::Scanner;
use crate::store::{AttemptKind, AttemptOptions, StoreError};
use crate::supervisor::ExecutionError;
use crate::workflow::WorkflowError;

pub(super) const WARNING: &str =
    "An estimate by a model from untrusted logs. Not verified. Nothing was carried out.";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Estimate {
    impact: String,
    likely_cause: String,
    confidence: String,
    unknowns: Vec<String>,
    first_step: Step,
    evidence: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    causes: Option<Vec<Claim>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    cause: String,
    supports: Vec<String>,
    contradicts: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Step {
    kind: String,
    text: String,
}

fn literal(field: &str) -> String {
    let mut text = String::new();
    for ch in field.chars() {
        if r"\*_~[]<>|&".contains(ch) {
            text.push('\\');
        }
        text.push(if matches!(ch, '\u{2028}' | '\u{2029}') {
            ' '
        } else {
            ch
        });
    }
    text
}

pub(super) fn comment(reply: &Value) -> Result<String> {
    use std::fmt::Write as _;

    let estimate: Estimate = serde_json::from_value(reply.clone())?;
    let mut text = format!(
        "{WARNING}\nImpact  {}\nLikely cause  {}\nConfidence  {}\n",
        literal(&estimate.impact),
        literal(&estimate.likely_cause),
        estimate.confidence
    );
    for field in &estimate.unknowns {
        writeln!(text, "Unknown  {}", literal(field))?;
    }
    let step = estimate.first_step;
    writeln!(
        text,
        "Suggested first step  {}  {}",
        step.kind,
        literal(&step.text)
    )?;
    let sources = if estimate.evidence.is_empty() {
        "measurements only".into()
    } else {
        estimate.evidence.join(", ")
    };
    write!(text, "Based on  {sources}")?;
    Ok(text)
}

type Sources = BTreeMap<String, String>;

fn repeats(field: &str, sources: &Sources) -> bool {
    let offsets: Vec<_> = field
        .char_indices()
        .map(|(i, _)| i)
        .chain([field.len()])
        .collect();
    offsets.windows(49).any(|pair| {
        sources
            .values()
            .any(|text| text.contains(&field[pair[0]..pair[48]]))
    })
}

pub(super) fn validate(text: &str, sources: &Sources) -> Result<Value> {
    let scanner = Scanner::default();
    ensure!(
        text.len() <= 32 * 1024 && text.starts_with('{') && !text.chars().any(char::is_control),
        "invalid reply"
    );
    scanner.check("incident estimate", text)?;
    let mut result: Estimate = serde_json::from_str(text)?;
    ensure!(
        serde_json::to_value(&result)? == serde_json::from_str::<Value>(text)?
            && matches!(result.confidence.as_str(), "low" | "medium" | "high")
            && (1..=5).contains(&result.unknowns.len())
            && matches!(
                result.first_step.kind.as_str(),
                "roll_back"
                    | "restart_service"
                    | "switch_off_feature"
                    | "wake_a_person"
                    | "keep_watching"
            )
            && result
                .evidence
                .iter()
                .all(|name| sources.contains_key(name))
            && result.evidence.len() <= sources.len(),
        "invalid estimate"
    );
    if let Some(claims) = &result.causes {
        ensure!(
            (1..=5).contains(&claims.len())
                && claims
                    .iter()
                    .all(|claim| claim.supports.len() <= 4 && claim.contradicts.len() <= 4),
            "invalid causes"
        );
    }
    let claims = result.causes.iter_mut().flatten().flat_map(|claim| {
        std::iter::once(&mut claim.cause)
            .chain(&mut claim.supports)
            .chain(&mut claim.contradicts)
    });
    for (field, limit) in [
        &mut result.impact,
        &mut result.likely_cause,
        &mut result.first_step.text,
    ]
    .into_iter()
    .chain(&mut result.unknowns)
    .map(|field| (field, 600))
    .chain(claims.map(|field| (field, 300)))
    {
        ensure!(
            !field.trim().is_empty()
                && field.len() <= limit
                && !field.chars().any(char::is_control),
            "invalid field"
        );
        scanner.check("estimate field", field)?;
        let safe = redact::field(field);
        if repeats(field, sources) || repeats(&safe, sources) {
            "[quoted evidence removed]".clone_into(field);
        } else {
            ensure!(
                safe.len() <= limit && !safe.trim().is_empty(),
                "invalid redaction"
            );
            *field = safe;
        }
    }
    if !sources.values().any(|text| {
        text.lines()
            .any(|line| !matches!(line.trim(), "" | "[withheld]" | "[redacted]"))
    }) {
        "low".clone_into(&mut result.confidence);
    }
    scanner.check("clean estimate", &serde_json::to_string(&result)?)?;
    Ok(serde_json::to_value(result)?)
}

pub(super) fn reason(error: &anyhow::Error) -> &'static str {
    let cause = match error.downcast_ref::<WorkflowError>() {
        Some(WorkflowError::UnknownProvider(_)) => return "provider missing",
        Some(WorkflowError::Store(error)) => Some(error),
        _ => error.downcast_ref::<StoreError>(),
    };
    match cause {
        Some(StoreError::RecoveryRequired) => "local run needs recovery",
        Some(StoreError::Limit(_) | StoreError::Paused { .. }) => "provider limited",
        Some(StoreError::Execution(ExecutionError::Protocol(error))) => match error {
            ProviderError::Unavailable { .. } => "provider missing",
            ProviderError::AuthenticationUnavailable => "provider signed out",
            ProviderError::VersionChanged { .. } => "provider version changed",
            ProviderError::ReviewOperation => "tool use refused",
            _ => "provider refused or unavailable",
        },
        Some(StoreError::Execution(ExecutionError::Cancelled)) => "provider cancelled",
        Some(StoreError::Execution(ExecutionError::TimedOut)) => "provider timeout",
        Some(_) => "provider unavailable",
        None => "output or provider profile refused",
    }
}

pub(super) fn open(store: &Store, id: i64) -> rusqlite::Result<bool> {
    store.connection.query_row(
        "SELECT closed_at IS NULL AND json_extract(details,'$.recovered_at') IS NULL
        FROM incidents WHERE id=?1",
        [id],
        |r| r.get(0),
    )
}

pub(super) struct Call<'a> {
    pub monitor: &'a Monitor,
    pub store: &'a Store,
    pub id: i64,
    pub measurements: Value,
    pub sources: Sources,
    pub cancel: &'a AtomicBool,
}

impl Call<'_> {
    pub fn ask(&self, agent: &Responder, run: RunId) -> Result<Value> {
        let state = self.store.state_dir()?;
        let _scope = safety::enter(state, &self.monitor.watchdog, None);
        safety::check()?;
        let _lease = self.store.lock_workflow(run)?;
        let _context = safety::for_run(run);
        self.store.set_status(run, RunStatus::Checking)?;
        let error = match self.execute(agent, run) {
            Ok(reply) => {
                self.store.set_status(run, RunStatus::ReportReady)?;
                return Ok(reply);
            }
            Err(error) => match error.downcast::<StoreError>() {
                Ok(error) => WorkflowError::Store(error),
                Err(error) => error.downcast().unwrap_or(WorkflowError::InvalidReport),
            },
        };
        self.store
            .stop_with_error(run, RunStatus::Failed, &error, Scanner::default())?;
        Err(error.into())
    }

    fn execute(&self, config: &Responder, run: RunId) -> Result<Value> {
        let mut selection = config.selection.clone();
        let entry = self.monitor.providers.lookup(&selection.provider)?;
        ensure!(entry.adapter != Provider::Generic, "unsupported provider");
        entry.resolve_model(&mut selection)?;
        crate::limits::wait::Checker {
            registry: &self.monitor.providers,
            worker: None,
            settings: self.monitor.limit_checks,
            cancel: self.cancel,
        }
        .inline(
            self.store,
            run,
            entry,
            Some(&selection),
            entry.assigned_role(),
        )?;
        let mut adapter = entry.install(&crate::spaces::Account::for_run(self.store, run)?);
        adapter.require_report(true);
        ensure!(
            adapter.permission_profile(false) == "tools-disabled",
            "unsafe profile"
        );
        let agents = crate::agent::Catalogue::load(&[])?;
        let agent = agents.get("incident-responder")?;
        let data = json!({"measurements":self.measurements,"evidence":self.sources}).to_string();
        let prompt = prompts::DEFAULT.render(
            prompts::INCIDENT,
            &[
                ("agent", &agent.prompt()),
                ("revision", &self.id.to_string()),
                ("data", &prompts::data(&data)),
            ],
        )?;
        ensure!(prompt.len() <= 256 * 1024, "too much input");
        Scanner::default().check("incident prompt", &prompt)?;
        let empty = tempfile::tempdir()?;
        let verify = || {
            if open(self.store, self.id)? && !self.store.queue_stopped()? {
                Ok(())
            } else {
                Err(DitError::StaleClaim)
            }
        };
        verify()?;
        let attempt = self.store.execute_round(
            run,
            &mut adapter,
            &Request {
                role: entry.assigned_role(),
                checkout: empty.path(),
                prompt: &prompt,
            },
            Duration::from_secs(agent.timeout(config.seconds.into())),
            self.cancel,
            AttemptOptions {
                project: self.store.state_dir()?,
                selection: Some(&selection),
                agent: Some(agent),
                templates: vec![crate::context::TemplateIdentity {
                    id: prompts::INCIDENT.id.into(),
                    role: prompts::INCIDENT.role,
                    version: crate::context::PROMPT_VERSION.into(),
                    sha256: prompts::digest(include_bytes!("../../prompts/incident.v3.txt")),
                }],
                round: None,
                kind: AttemptKind::Report,
                review_pass: None,
                verify_claim: &verify,
            },
        )?;
        ensure!(
            std::fs::read_dir(empty.path())?.next().is_none(),
            "provider wrote files"
        );
        validate(attempt.output(), &self.sources).context("invalid estimate")
    }
}
