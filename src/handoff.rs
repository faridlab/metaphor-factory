//! Validate immutable changes and evidence before presenting them to the reviewer.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MAX_HANDOFF_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String")]
pub struct Revision(String);

impl TryFrom<String> for Revision {
    type Error = HandoffError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if matches!(value.len(), 40 | 64)
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Ok(Self(value));
        }
        Err(HandoffError::Revision)
    }
}

impl Revision {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn builtin_pair(source: &str, reviewer: &str) -> bool {
    [source, reviewer]
        .into_iter()
        .all(|id| matches!(id, "codex" | "claude"))
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    Runner,
    Agent,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GateOutcome {
    Skipped,
    Passed,
    Failed,
    Unavailable,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub gate: String,
    pub revision: Revision,
    pub environment: String,
    pub outcome: GateOutcome,
    pub source: EvidenceSource,
    pub artifact: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub version: u32,
    pub run_id: i64,
    pub source: String,
    pub reviewer: String,
    pub base: Revision,
    pub tested: Revision,
    pub environment: String,
    pub changed_files: Vec<PathBuf>,
    pub evidence: Vec<Evidence>,
    pub remaining_work: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

#[derive(Serialize)]
#[serde(transparent)]
pub struct Handoff(Draft);

#[derive(Debug, Error)]
pub enum HandoffError {
    #[error("handoff exceeds the size limit")]
    Size,
    #[error("could not decode handoff: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("unsupported handoff version {0}")]
    Version(u32),
    #[error("handoff needs valid provider IDs, a positive run ID and a named environment")]
    Identity,
    #[error("expected a full lowercase Git object ID")]
    Revision,
    #[error("source and reviewer must be different providers")]
    SameProvider,
    #[error("handoff paths must be relative and remain within their approved roots")]
    Path,
    #[error("evidence must name its gate and match the tested revision and environment")]
    Evidence,
    #[error("handoff needs at least one independently recorded gate result")]
    MissingVerifiedEvidence,
}

impl Handoff {
    /// Parse and validate the handoff before it can reach a provider.
    ///
    /// # Errors
    /// Returns an error for invalid schema, evidence scope, identities, or paths.
    pub fn decode(bytes: &[u8]) -> Result<Self, HandoffError> {
        if bytes.len() > MAX_HANDOFF_BYTES {
            return Err(HandoffError::Size);
        }
        Self::try_from(serde_json::from_slice::<Draft>(bytes)?)
    }

    #[must_use]
    pub fn details(&self) -> &Draft {
        &self.0
    }
}

impl TryFrom<Draft> for Handoff {
    type Error = HandoffError;

    fn try_from(draft: Draft) -> Result<Self, Self::Error> {
        if !matches!(draft.version, 1 | 2) {
            return Err(HandoffError::Version(draft.version));
        }
        if (draft.version == 1 && !builtin_pair(&draft.source, &draft.reviewer))
            || !crate::model_policy::valid_id(&draft.source)
            || !crate::model_policy::valid_id(&draft.reviewer)
            || draft.run_id <= 0
            || draft.environment.trim().is_empty()
        {
            return Err(HandoffError::Identity);
        }
        if draft.source == draft.reviewer {
            return Err(HandoffError::SameProvider);
        }
        if draft.changed_files.iter().any(|path| !relative(path)) {
            return Err(HandoffError::Path);
        }
        for evidence in &draft.evidence {
            if evidence.revision != draft.tested
                || evidence.environment != draft.environment
                || evidence.gate.trim().is_empty()
            {
                return Err(HandoffError::Evidence);
            }
            if !relative(&evidence.artifact) {
                return Err(HandoffError::Path);
            }
        }
        if !draft
            .evidence
            .iter()
            .any(|evidence| evidence.source == EvidenceSource::Runner)
        {
            return Err(HandoffError::MissingVerifiedEvidence);
        }
        Ok(Self(draft))
    }
}

fn relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}
