//! Explicit model choices and accepted provider CLI versions.

use serde::{Deserialize, Serialize};

use crate::provider::{ProviderError, Role};
#[cfg(unix)]
use crate::{
    provider::{Adapter, Invocation, Request},
    store::{Store, StoreError},
    supervisor::{self, ExecutionError},
    workflow::WorkflowError,
};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Codex,
    Claude,
    Generic,
}

impl Provider {
    // The original built-in role comes first. Registry defaults and compatibility
    // keys rely on that order. Generic entries use their configured role list.
    pub(crate) const fn roles(self) -> &'static [Role] {
        match self {
            Self::Codex | Self::Generic => &[Role::Implement, Role::Review],
            Self::Claude => &[Role::Review, Role::Implement],
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Generic => "generic",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSelection {
    pub provider: String,
    #[serde(default, deserialize_with = "explicit_model")]
    pub model: String,
    pub effort: Option<String>,
    pub accepted_tool_version: String,
}

fn explicit_model<'de, D: serde::Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let value = String::deserialize(input)?;
    if value.is_empty() {
        return Err(serde::de::Error::custom("empty provider model"));
    }
    Ok(value)
}

pub(crate) fn valid_id(value: &str) -> bool {
    value != "unknown"
        && identifier(value)
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

impl ModelSelection {
    pub(crate) fn valid(&self) -> bool {
        valid_id(&self.provider)
            && self.model != "unknown"
            && (self.model.is_empty() || identifier(&self.model))
            && identifier(&self.accepted_tool_version)
            && self.effort.as_deref().is_none_or(identifier)
    }

    pub(crate) fn check_version(&self, current: &str) -> Result<(), ProviderError> {
        if current == self.accepted_tool_version {
            Ok(())
        } else {
            Err(ProviderError::VersionChanged {
                provider: self.provider.clone(),
                accepted: self.accepted_tool_version.clone(),
                current: safe_identifier(current).unwrap_or("unknown").to_owned(),
            })
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderSet {
    pub(crate) implement: ModelSelection,
    pub(crate) review: ModelSelection,
}

impl ProviderSet {
    fn valid(&self) -> bool {
        self.implement.valid()
            && self.review.valid()
            && self.implement.provider != self.review.provider
    }

    pub(crate) fn selection(&self, role: Role) -> &ModelSelection {
        match role {
            Role::Implement => &self.implement,
            Role::Review => &self.review,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderPolicy {
    pub(crate) current: ProviderSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fallback: Option<Fallback>,
    #[serde(default)]
    pub(crate) allow_same_adapter: bool,
    pub(crate) previous: Option<ProviderSet>,
    #[serde(default = "compatibility_timeout")]
    pub(crate) compatibility_timeout_seconds: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fallback {
    #[serde(default)]
    pub implement: Vec<ModelSelection>,
    #[serde(default)]
    pub review: Vec<ModelSelection>,
    #[serde(default = "default_wait")]
    pub rate_limit_wait_seconds: u32,
}

fn default_wait() -> u32 {
    300
}

impl Fallback {
    fn valid(&self, first: &ProviderSet) -> bool {
        self.rate_limit_wait_seconds <= 604_800
            && !(self.implement.is_empty() && self.review.is_empty())
            && [
                (&self.implement, &first.implement),
                (&self.review, &first.review),
            ]
            .into_iter()
            .all(|(list, current)| {
                let mut ids = std::collections::BTreeSet::from([&current.provider]);
                list.len() <= 4
                    && list
                        .iter()
                        .all(|choice| choice.valid() && ids.insert(&choice.provider))
            })
    }
}

fn compatibility_timeout() -> u64 {
    120
}

impl ProviderPolicy {
    pub(crate) fn valid(&self) -> bool {
        self.current.valid()
            && self.previous.as_ref().is_none_or(ProviderSet::valid)
            && self
                .fallback
                .as_ref()
                .is_none_or(|f| f.valid(&self.current))
    }

    #[cfg(unix)]
    pub(crate) fn independent(
        &self,
        (writer, implement): (&ModelSelection, Provider),
        (reader, review): (&ModelSelection, Provider),
    ) -> bool {
        writer.provider != reader.provider
            && (implement != review || (self.allow_same_adapter && writer.model != reader.model))
    }

    #[cfg(unix)]
    pub(crate) fn check_independence(
        &self,
        implement: Provider,
        review: Provider,
    ) -> Result<(), WorkflowError> {
        if !self.independent(
            (&self.current.implement, implement),
            (&self.current.review, review),
        ) {
            return Err(WorkflowError::ReviewIndependence);
        }
        Ok(())
    }

    #[cfg(unix)]
    fn probe_model(
        &self,
        adapter: &dyn Adapter,
        role: Role,
        timeout: std::time::Duration,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<bool, WorkflowError> {
        use WorkflowError::ProviderCompatibility;
        let selection = self.current.selection(role);
        let caps = crate::provider::probe_for_run(adapter, timeout, cancel)
            .map_err(ProviderCompatibility)?;
        caps.require(role)
            .and_then(|()| selection.check_version(&caps.version))
            .map_err(|error| match error {
                ProviderError::AuthenticationUnavailable => {
                    ProviderCompatibility(selection.failure("sign-in required"))
                }
                other => ProviderCompatibility(other.into()),
            })?;
        Ok(self.fallback.is_none()
            || caps.authentication == crate::provider::AuthStatus::ReportedAvailable)
    }

    #[cfg(unix)]
    pub(crate) fn validate_models(
        &self,
        implementer: &mut impl Adapter,
        reviewer: &mut impl Adapter,
        timeout: std::time::Duration,
        cancel: &std::sync::atomic::AtomicBool,
        verify_claim: &dyn Fn() -> Result<(), crate::dit::DitError>,
        context: Option<(&Store, crate::run::RunId, &std::path::Path)>,
    ) -> Result<(), WorkflowError> {
        use WorkflowError::ProviderCompatibility;
        let store = context.map(|(db, _, _)| db);
        let metered = if let Some((db, _, project)) = context {
            let pair = [implementer.availability(), reviewer.availability()];
            let limits = db.project_limits(project).map_err(StoreError::from)?;
            db.check_account_limits(pair, &limits)?;
            !limits.is_empty()
        } else {
            false
        };

        let cacheable = [
            self.probe_model(implementer, Role::Implement, timeout, cancel)?,
            self.probe_model(reviewer, Role::Review, timeout, cancel)?,
        ];
        let fixture = tempfile::tempdir()?;
        let mut passed = Vec::new();
        for ((adapter, role), use_cache) in [
            (implementer as &mut dyn Adapter, Role::Implement),
            (reviewer as &mut dyn Adapter, Role::Review),
        ]
        .into_iter()
        .zip(cacheable)
        {
            verify_claim()?;
            crate::safety::begin_provider(adapter)?;
            let selection = self.current.selection(role);
            let request = Request {
                role,
                checkout: fixture.path(),
                prompt: COMPATIBILITY_PROMPT,
            };
            let invocation = adapter
                .prepare_probed(&request, Some(selection), true)
                .map_err(|error| ProviderCompatibility(error.into()))?;
            let key = store.and_then(|_| selection.cache_key(adapter, &invocation, role));
            if let (Some(db), Some(profile)) = (store, &key)
                && use_cache
                && cached(db, profile)?
            {
                continue;
            }
            let duration = std::time::Duration::from_secs(self.compatibility_timeout_seconds);
            if let Some((db, id, project)) = context
                .filter(|_| adapter.local_model() || metered || adapter.extra_limits().is_some())
            {
                let _lock = db.lock_attempt(id)?;
                db.execute_prepared(
                    adapter,
                    duration,
                    cancel,
                    crate::store::PreparedCall {
                        id,
                        request: &request,
                        project,
                        selection: Some(selection),
                        agent: None,
                        templates: Vec::new(),
                        round: None,
                        kind: crate::store::AttemptKind::Compatibility,
                        review_pass: None,
                        version: &selection.accepted_tool_version,
                        invocation: Ok(invocation),
                    },
                )
                .map_err(|error| match error {
                    StoreError::Execution(error) => ProviderCompatibility(error),
                    other => WorkflowError::Store(other),
                })?;
            } else {
                check_unmetered(
                    adapter, invocation, duration, cancel, selection, role, store,
                )?;
            }
            passed.extend(key);
        }
        if let Some(db) = store
            && !passed.is_empty()
        {
            verify_claim()?;
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(WorkflowError::Cancelled);
            }
            remember(db, &passed)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) const COMPATIBILITY_PROMPT: &str = "This is a synthetic model compatibility check. Do not use tools. Return an affirmative response. When a review schema is present, use an empty findings array.";

#[cfg(unix)]
fn check_unmetered(
    adapter: &mut dyn Adapter,
    invocation: Invocation,
    timeout: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
    selection: &ModelSelection,
    role: Role,
    store: Option<&Store>,
) -> Result<(), WorkflowError> {
    let account = adapter.account().to_owned();
    let provider = account.as_str();
    if let Some(db) = store {
        db.check_pause(
            provider,
            crate::limits::clock(&db.connection).map_err(StoreError::from)?,
        )?;
    }
    let mut limited = false;
    let mut opened = false;
    let result = supervisor::execute_observed(
        adapter,
        invocation,
        timeout,
        cancel,
        Some(supervisor::Diagnostic::Compatibility(selection)),
        &mut false,
        |event| {
            if event.name == "rate_limited"
                && !opened
                && let Some(db) = store
            {
                crate::limits::wait::unmetered(
                    &db.connection,
                    provider,
                    selection,
                    role,
                    (!limited).then_some(event.at_least),
                    event.reset,
                )
                .map_err(|error| ExecutionError::Record(Box::new(error)))?;
                limited = true;
                opened = event.reset.is_some();
            }
            Ok(())
        },
    );
    if limited
        && let Some(db) = store
        && result.as_ref().is_err_and(|error| {
            !matches!(
                error,
                ExecutionError::Cleanup { .. } | ExecutionError::Cancelled
            )
        })
    {
        if !opened {
            crate::limits::wait::unmetered(
                &db.connection,
                provider,
                selection,
                role,
                None,
                Some(crate::limits::wait::Reset::default()),
            )
            .map_err(StoreError::from)?;
        }
        db.check_pause(
            provider,
            crate::limits::clock(&db.connection).map_err(StoreError::from)?,
        )?;
    }
    result
        .map(|_| ())
        .map_err(WorkflowError::ProviderCompatibility)
}

#[cfg(unix)]
impl ModelSelection {
    fn cache_key(
        &self,
        adapter: &dyn Adapter,
        invocation: &Invocation,
        role: Role,
    ) -> Option<[u8; 32]> {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::MetadataExt;
        use std::path::Path;

        let kind = adapter.provider()?;
        if kind == Provider::Generic || adapter.provider_id() != self.provider {
            return None;
        }
        let command = &invocation.command;
        let program = Path::new(command.get_program());
        let path = if program.is_absolute() {
            program.to_path_buf()
        } else if program.components().count() > 1 {
            command.get_current_dir()?.join(program)
        } else {
            let search = command.get_envs().find(|(key, _)| *key == "PATH")?.1?;
            let directory = command.get_current_dir()?;
            std::env::split_paths(search)
                .map(|dir| directory.join(dir).join(program))
                .find(|path| {
                    path.metadata()
                        .is_ok_and(|info| info.is_file() && info.mode() & 0o111 != 0)
                })?
        };
        let executable = path.canonicalize().ok()?;
        let info = executable.metadata().ok()?;
        // The accepted version was just matched against a fresh probe. Include
        // the file identity too so replacing a CLI in place invalidates a hit.
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(self).ok()?);
        if adapter.account() != adapter.adapter_name() {
            digest.update(adapter.account());
        }
        if kind.as_str() != self.provider {
            digest.update(kind.as_str());
        }
        // The first role is the original profile. Preserve its existing cache keys.
        if role != kind.roles()[0] {
            digest.update(role.as_str());
        }
        digest.update(executable.as_os_str().as_encoded_bytes());
        digest.update(info.dev().to_le_bytes());
        digest.update(info.ino().to_le_bytes());
        digest.update(info.ctime().to_le_bytes());
        digest.update(info.ctime_nsec().to_le_bytes());
        Some(digest.finalize().into())
    }

    fn failure(&self, reason: &'static str) -> ExecutionError {
        ProviderError::Compatibility {
            provider: self.provider.clone(),
            model: self.model.clone(),
            reason,
        }
        .into()
    }

    pub(crate) fn compatibility_error(
        &self,
        error: ExecutionError,
        event: &[u8],
        stderr: &[u8],
    ) -> ExecutionError {
        if matches!(
            error,
            ExecutionError::Protocol(ProviderError::ConnectionLost)
        ) {
            return self.failure("connection lost");
        }
        if matches!(
            error,
            ExecutionError::Cancelled
                | ExecutionError::Cleanup { .. }
                | ExecutionError::TimedOut
                | ExecutionError::Protocol(
                    ProviderError::ModelUnavailable { .. }
                        | ProviderError::AuthenticationUnavailable,
                )
        ) {
            return error;
        }
        let diagnostic = format!(
            "{}\n{}",
            String::from_utf8_lossy(event),
            String::from_utf8_lossy(stderr)
        )
        .to_ascii_lowercase()
        .replace('_', " ");
        let has = |patterns: &[&str]| patterns.iter().any(|pattern| diagnostic.contains(*pattern));
        let reason = if has(&[
            "not logged in",
            "not authenticated",
            "sign in",
            "sign-in",
            "unauthorized",
            "authentication",
            "invalid api key",
            "run /login",
            "login required",
        ]) {
            "sign-in required"
        } else if String::from_utf8_lossy(stderr)
            .to_ascii_lowercase()
            .contains("rate limit")
        {
            // Preserve the synthetic CLI diagnostic without interpreting it as a rejection.
            "provider failure (CLI mentions a rate limit)"
        } else if has(&[
            "unknown model",
            "model not found",
            "invalid model",
            "unsupported model",
            "model is not supported",
        ]) || (diagnostic.contains("model")
            && has(&["does not exist", "not available for", "is not supported"]))
        {
            return ProviderError::ModelUnavailable {
                provider: self.provider.clone(),
                model: self.model.clone(),
            }
            .into();
        } else {
            "provider failure"
        };
        self.failure(reason)
    }
}

#[cfg(unix)]
const CHECK_LIFETIME_SECONDS: i64 = 900;

#[cfg(unix)]
fn cached(store: &Store, key: &[u8]) -> Result<bool, StoreError> {
    Ok(store.connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM provider_checks WHERE profile = ?1
         AND unixepoch() - checked_at BETWEEN 0 AND ?2 - 1)",
        (key, CHECK_LIFETIME_SECONDS),
        |row| row.get(0),
    )?)
}

#[cfg(unix)]
fn remember(store: &Store, passed: &[[u8; 32]]) -> Result<(), StoreError> {
    // Commit only after both roles have succeeded. Hits never renew their own lifetime.
    let tx = store.connection.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM provider_checks WHERE checked_at <= unixepoch() - ?1 OR checked_at > unixepoch()",
        [CHECK_LIFETIME_SECONDS],
    )?;
    for key in passed {
        tx.execute(
            "INSERT OR REPLACE INTO provider_checks (profile, checked_at) VALUES (?1, unixepoch())",
            [key.as_slice()],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn safe_identifier(value: &str) -> Option<&str> {
    identifier(value).then_some(value)
}

fn identifier(value: &str) -> bool {
    #[cfg(unix)]
    if crate::secret_scan::Scanner::default()
        .check("provider identifier", value)
        .is_err()
    {
        return false;
    }
    !value.is_empty()
        && !value.starts_with('-')
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/+".contains(&byte))
}

#[cfg(all(unix, test))]
#[path = "model_policy_tests.rs"]
mod tests;
