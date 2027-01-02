//! A system minimum applies to both new decisions and evidence read from storage.
#[cfg(any(target_os = "macos", test))]
mod acl;
mod reader;
#[cfg(test)]
pub(crate) mod tests;

use super::{Method, Settings};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
const PATH: &str = "/Library/Application Support/metaphor-factory/approval-requirement.json";
#[cfg(not(target_os = "macos"))]
const PATH: &str = "/etc/metaphor-factory/approval-requirement.json";

const KEYS_LIMIT: u64 = 1024 * 1024;

// The fields are private. Only unit tests construct another source, so a built
// program has no way to select another requirement path or trusted owner.
#[derive(Clone)]
struct Source {
    anchor: PathBuf,
    path: PathBuf,
    owner: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    #[serde(rename = "version")]
    _version: u64,
    presence: Method,
    #[serde(default, deserialize_with = "pin")]
    enrolment: Option<PathBuf>,
}

fn pin<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<PathBuf>, D::Error> {
    PathBuf::deserialize(input).map(Some)
}

fn parse(bytes: &[u8]) -> Result<Rule> {
    #[derive(Deserialize)]
    struct Header {
        version: u64,
    }
    ensure!(
        bytes.trim_ascii_start().starts_with(b"{"),
        "expected a requirement JSON object"
    );
    let header: Header = serde_json::from_slice(bytes).context("invalid requirement JSON")?;
    ensure!(
        header.version == 1,
        "unsupported requirement version {}. Use version 1",
        header.version
    );
    Ok(serde_json::from_slice(bytes)?)
}

#[derive(Clone)]
pub(super) struct Administrator {
    source: Source,
    presence: Option<Method>,
    enrolment: Option<PathBuf>,
    pub(super) problem: Option<String>,
    pub(super) configured: bool,
}

impl Administrator {
    pub(super) fn report(&self, problem: Option<&str>) -> Value {
        json!({"path":self.source.path,"presence":self.presence,"enrolment":self.enrolment,
            "satisfied":problem.is_none(),"problem":problem})
    }

    pub(super) fn read_pin<const CHECK_ACL: bool>(&self) -> Result<Option<Vec<u8>>> {
        let Some(path) = &self.enrolment else {
            return Ok(None);
        };
        let data = self
            .source
            .walk::<CHECK_ACL>(path, KEYS_LIMIT)?
            .with_context(|| {
                format!(
                    "{} is missing. Restore the pinned enrolment",
                    path.display()
                )
            })?;
        Ok(Some(data))
    }

    fn apply(&self, settings: Option<&Settings>, binding: Result<()>) -> Result<()> {
        if let Some(path) = &self.enrolment
            && let Some(bytes) = self.read_pin::<true>()?
        {
            super::decode_keys(&bytes)
                .with_context(|| format!("check enrolment {}", path.display()))?;
        }
        binding?;
        let config = settings.context("configure the approval section")?;
        ensure!(
            self.presence != Some(Method::TouchId) || config.touch(),
            "set approval.presence to touch-id"
        );
        if let Some(path) = &self.enrolment {
            ensure!(
                config.enrolment == *path,
                "set approval.enrolment to {}",
                path.display()
            );
        }
        Ok(())
    }
}

impl Source {
    fn system() -> Self {
        Self {
            anchor: PathBuf::from("/"),
            path: PathBuf::from(PATH),
            owner: 0,
        }
    }

    fn load(&self) -> Result<Option<Rule>> {
        self.read(&self.path, 64 * 1024)?
            .as_deref()
            .map(parse)
            .transpose()
    }

    fn configure(
        &self,
        settings: &mut Option<Settings>,
        config: &Path,
        state: &Path,
    ) -> Result<()> {
        let rule = self.load();
        let binding = settings
            .as_mut()
            .map_or(Ok(()), |value| value.bind(config, state));
        if matches!(rule, Ok(None)) {
            return binding;
        }
        let mut admin = Administrator {
            source: self.clone(),
            presence: None,
            enrolment: None,
            problem: None,
            configured: settings.is_some(),
        };
        // A broken pin can also make normal path binding fail (e.g. a hard link).
        // Never probe unresolved paths, and keep status and safety commands usable.
        if binding.is_err()
            && let Some(value) = settings.as_mut()
        {
            value.enrolment.clear();
            value.key_file = None;
            value.helper = None;
        }
        let result = rule.and_then(|rule| {
            let rule = rule.context("missing requirement")?;
            admin.presence = Some(rule.presence);
            admin.enrolment = rule.enrolment;
            admin.apply(settings.as_ref(), binding)
        });
        if let Err(error) = result {
            admin.problem = Some(format!(
                "Administrator requirement {}: {error:#}",
                self.path.display()
            ));
        }
        let value = settings.get_or_insert_with(Settings::unconfigured);
        value.administrator = Some(Box::new(admin));
        Ok(())
    }
}

pub(crate) fn check_requirement(settings: Option<&Settings>) -> Result<()> {
    if let Some(problem) = settings
        .and_then(|s| s.administrator.as_ref())
        .and_then(|a| a.problem.as_ref())
    {
        anyhow::bail!(crate::history::Refused::Policy(problem.clone()));
    }
    Ok(())
}

impl Settings {
    // Only used with a blocking administrator problem. The empty field never
    // names a file. Keep enrolment mandatory when deserializing a real section.
    fn unconfigured() -> Self {
        Self {
            presence: Method::Terminal,
            enrolment: PathBuf::new(),
            key_file: None,
            helper: None,
            administrator: None,
            #[cfg(test)]
            test_signer: None,
        }
    }

    /// Check the administrator requirement before asking for a terminal.
    /// # Errors
    /// Refuses a blocked configuration or an unattended caller.
    pub fn require_operator(&self) -> Result<()> {
        check_requirement(Some(self))?;
        crate::safety::require_operator()
    }

    pub(crate) fn enrolment_path(&self) -> Option<&Path> {
        (!self.enrolment.as_os_str().is_empty()).then_some(self.enrolment.as_path())
    }

    pub(super) fn pinned(&self) -> bool {
        self.administrator
            .as_deref()
            .is_some_and(|admin| admin.enrolment.is_some())
    }
}

/// Resolve operator paths and apply the system approval requirement, even
/// when the operator configuration has no approval section.
/// # Errors
/// Returns configuration errors in the absence of a system requirement.
/// A broken requirement blocks approvals and is reported by approval status.
pub fn configure(settings: &mut Option<Settings>, config: &Path, state: &Path) -> Result<()> {
    Source::system().configure(settings, config, state)
}
