//! Reviewer output and recorded findings.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Nit,
    #[default]
    Minor,
    Major,
    Critical,
}

impl Severity {
    pub const DESCENDING: [Self; 4] = [Self::Critical, Self::Major, Self::Minor, Self::Nit];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nit => "nit",
            Self::Minor => "minor",
            Self::Major => "major",
            Self::Critical => "critical",
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReviewMode {
    #[default]
    PatchOnly,
    Context,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewPolicy {
    #[serde(default)]
    pub(crate) mode: ReviewMode,
    #[serde(default)]
    pub(crate) blocking_severity: Severity,
    #[serde(default)]
    pub(crate) require_criteria: bool,
    #[serde(default)]
    pub(crate) criterion_gates: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewOutput {
    pub(crate) summary: String,
    pub findings: Vec<ReportedFinding>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "decode_rows"
    )]
    pub(crate) criteria: Option<Vec<CriterionRow>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "decode_rows"
    )]
    pub(crate) resolutions: Option<Vec<Resolution>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "decode_rows"
    )]
    pub(crate) verdicts: Option<Vec<Verdict>>,
    // Named reviewers can agree on the ID but give different locations or
    // scenarios. Check all of them for sensitivity before discarding duplicates.
    #[cfg(unix)]
    #[serde(skip)]
    pub(crate) variants: Vec<RecordedFinding>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Verdict {
    pub id: String,
    #[serde(rename = "verdict")]
    pub judgment: Judgment,
    pub sensitive: bool,
    pub reason: String,
    pub evidence: Vec<Citation>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Judgment {
    Defect,
    NotADefect,
    OwnerChoice,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Citation {
    pub file: String,
    pub line: u32,
    pub quote: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Dismissal {
    pub finding: RecordedFinding,
    pub judge_attempt: i64,
    pub revision: String,
    pub reason: String,
    pub evidence: Vec<Citation>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resolution {
    pub(crate) id: String,
    pub(crate) status: ResolutionStatus,
}

#[derive(Clone, Copy, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResolutionStatus {
    Fixed,
    StillOpen,
}

// Omission selects the original schema. Explicit null is invalid in both schemas.
fn decode_rows<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    decoder: D,
) -> Result<Option<Vec<T>>, D::Error> {
    Vec::deserialize(decoder).map(Some)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CriterionRow {
    pub(crate) id: String,
    pub(crate) evidence: Proof,
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Proof {
    Gate { gate: String },
    Code { file: String, line: u32 },
    NotProven {},
}

impl std::fmt::Display for Proof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gate { gate } => write!(f, "gate {gate}"),
            Self::Code { file, line } => write!(f, "{file}:{line}"),
            Self::NotProven {} => f.write_str("not proven"),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Criterion {
    #[serde(skip)]
    pub(crate) gate_listed: bool,
    pub text: String,
    pub evidence: Proof,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub passes: BTreeMap<String, Proof>,
}

impl Criterion {
    pub(crate) fn unchecked_gate(&self) -> bool {
        !self.gate_listed && matches!(self.evidence, Proof::Gate { .. })
    }

    #[must_use]
    pub fn evidence_label(&self) -> String {
        if self.unchecked_gate() {
            format!("{} (relevance not checked)", self.evidence)
        } else {
            self.evidence.to_string()
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedFinding {
    pub severity: Severity,
    pub category: String,
    pub file: Option<PathBuf>,
    pub line: Option<u32>,
    pub summary: String,
    pub failure_scenario: String,
    pub suggested_fix: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct RecordedFinding {
    pub id: String,
    pub anchored: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    #[serde(flatten)]
    pub details: ReportedFinding,
}

const CITATION_WARNING: &str = "[unverified decision citation] ";

// Selection can change between rounds. Keep citation warnings out of finding identities.
pub(crate) fn identity_summary(summary: &str) -> &str {
    summary.trim_start_matches(CITATION_WARNING)
}

impl RecordedFinding {
    pub(crate) fn is_reuse(&self) -> bool {
        self.id.starts_with("reuse-")
    }

    pub(crate) fn blocks(&self, threshold: Severity) -> bool {
        self.id == "change-size"
            || self.id.starts_with("ac-")
            || (!self.is_reuse() && self.details.severity >= threshold)
    }

    pub(crate) fn from_report(
        mut details: ReportedFinding,
        reviewed: impl FnOnce(&Path) -> bool,
    ) -> Self {
        let canonical_file = details.file.as_deref().and_then(|path| {
            let cleaned: PathBuf = path
                .components()
                .map(|part| match part {
                    Component::Normal(part) => Some(part),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            (!cleaned.as_os_str().is_empty()).then_some(cleaned)
        });
        if let Some(path) = canonical_file {
            details.file = Some(path);
        }
        let anchored = details.file.as_deref().is_some_and(reviewed) && details.line != Some(0);
        let mut digest = Sha256::new();
        for part in [
            details.category.as_str(),
            details
                .file
                .as_deref()
                .and_then(Path::to_str)
                .unwrap_or_default(),
            identity_summary(&details.summary),
        ] {
            for word in part.split_whitespace() {
                digest.update(word.to_lowercase());
                digest.update(b" ");
            }
            digest.update(b"\0");
        }
        let hash = digest.finalize();
        let id = std::fmt::from_fn(|formatter| {
            for byte in &hash {
                write!(formatter, "{byte:02x}")?;
            }
            Ok(())
        })
        .to_string();
        Self {
            id,
            anchored,
            reviewers: Vec::new(),
            details,
        }
    }

    /// Number a problem that one review reports at several lines of the same file.
    pub(crate) fn distinguish(&mut self, seen: &mut BTreeMap<String, u32>) {
        let count = seen.entry(self.id.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            self.id = format!("{}-{count}", self.id);
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub enum Finding {
    Structured(RecordedFinding),
    Legacy(String),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Findings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_adapter_review: Option<String>,
    pub summary: String,
    pub findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed: Vec<Dismissal>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub owner_choices: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_findings: Option<u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub criteria: BTreeMap<String, Criterion>,
}

impl Findings {
    pub(crate) fn structured(&self) -> impl Iterator<Item = &RecordedFinding> {
        self.findings.iter().filter_map(|finding| match finding {
            Finding::Structured(row) => Some(row),
            Finding::Legacy(_) => None,
        })
    }

    #[must_use]
    pub fn blocks_approval(&self) -> bool {
        self.blocking_findings
            .map_or(!self.findings.is_empty(), |count| count > 0)
    }
}

#[cfg(unix)]
impl ReportedFinding {
    pub(crate) fn check_citations(&mut self, selected: &[crate::context::Decision]) {
        let known = |id: &str| {
            selected
                .iter()
                .any(|record| record.id.eq_ignore_ascii_case(id))
        };
        let unverified = [
            &self.summary,
            &self.category,
            &self.failure_scenario,
            &self.suggested_fix,
        ]
        .iter()
        .any(|field| {
            let lower = field.to_ascii_lowercase();
            // The explicit form also covers IDs derived from standard page names.
            lower
                .split("[decision:")
                .skip(1)
                .filter_map(|part| part.split_once(']'))
                .any(|(id, _)| !known(id.trim()))
                || lower
                    .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
                    .any(|id| {
                        id.strip_prefix("adr-")
                            .or_else(|| id.strip_prefix("ns"))
                            .is_some_and(|number| {
                                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
                            })
                            && !known(id)
                    })
        });
        if unverified && !self.summary.starts_with(CITATION_WARNING) {
            self.summary.insert_str(0, CITATION_WARNING);
        }
    }
}
