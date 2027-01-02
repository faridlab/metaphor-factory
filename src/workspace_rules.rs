//! Operator settings are resolved by registered checkout, independently of target names.
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    context::DOCUMENT_LIMIT,
    extensions::operator_file,
    prompts::digest,
    review::Severity,
    run::RunId,
    secret_scan::Scanner,
    store::{CHECKPOINT_VERSION, SPACES_VERSION, Store, schema_version},
    workflow::WorkflowError,
};

pub type Settings = BTreeMap<String, Entry>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub guidance: Option<PathBuf>,
    #[serde(default)]
    protected_paths: Vec<PathBuf>,
    blocking_severity: Option<Severity>,
    #[serde(default)]
    dependency_review: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Safety {
    pub protected_paths: Vec<PathBuf>,
    pub blocking_severity: Option<Severity>,
    pub dependency_review: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Bound {
    pub workspace: String,
    pub guidance: Option<String>,
    pub safety: Safety,
    pub digest: String,
}

pub(crate) fn valid_path(text: &str) -> bool {
    !text.chars().any(char::is_control) && text.split('/').all(|s| !matches!(s, "" | "." | ".."))
}

pub(crate) fn under(path: &str, prefix: &str) -> bool {
    Path::new(&path.to_lowercase()).starts_with(prefix.to_lowercase())
}

/// Validate settings without reading any guidance.
///
/// # Errors
/// Rejects ineffective rules, unsafe paths and settings in a checkout.
pub fn validate(settings: &Settings, config: &Path) -> Result<()> {
    ensure!(
        operator_file(config),
        "workspace_rules requires a regular, single-link configuration file outside Git"
    );
    for (name, entry) in settings {
        ensure!(
            entry.guidance.is_some()
                || !entry.protected_paths.is_empty()
                || entry.blocking_severity.is_some()
                || entry.dependency_review,
            "workspace_rules.{name} has no effect"
        );
        if let Some(path) = &entry.guidance {
            ensure!(
                path.is_relative() && !path.as_os_str().is_empty(),
                "workspace_rules.{name}.guidance must be relative to the configuration file"
            );
        }
        for path in &entry.protected_paths {
            let text = path.to_string_lossy();
            ensure!(
                valid_path(&text),
                "workspace_rules.{name}.protected_paths requires normal repository-relative paths"
            );
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error(
    "Cannot read workspace rules for {workspace} from {file}: {reason}. Repair the guidance file or correct workspace_rules.{workspace}.guidance and retry."
)]
pub struct Unavailable {
    workspace: String,
    file: String,
    reason: String,
}

fn read(path: &Path) -> Result<String> {
    ensure!(
        operator_file(path),
        "expected a readable regular file with one link outside Git"
    );
    let mut bytes = Vec::new();
    File::open(path)?
        .take(DOCUMENT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= DOCUMENT_LIMIT, "guidance exceeds 64 KiB");
    let text = String::from_utf8(bytes)?;
    ensure!(
        !text.trim().is_empty() && !text.contains('\0'),
        "expected nonempty text without NUL"
    );
    ensure!(
        Scanner::default().check("workspace rules", &text).is_ok(),
        "possible secret"
    );
    Ok(text)
}

impl Entry {
    /// # Errors
    /// Reports a damaged guidance file only for the requested workspace.
    pub fn resolve(&self, name: &str, config: &Path) -> Result<Bound> {
        let guidance = self
            .guidance
            .as_ref()
            .map(|file| {
                let path = config.parent().unwrap_or(Path::new(".")).join(file);
                read(&path).map_err(|error| Unavailable {
                    workspace: name.to_owned(),
                    file: path.display().to_string(),
                    reason: error.to_string(),
                })
            })
            .transpose()?;
        let mut rules = Bound {
            workspace: name.to_owned(),
            guidance,
            safety: Safety {
                protected_paths: self.protected_paths.clone(),
                blocking_severity: self.blocking_severity,
                dependency_review: self.dependency_review,
            },
            digest: String::new(),
        };
        rules.digest = rules.checksum();
        Ok(rules)
    }
}

pub(crate) const KEY: &str = "workspace rules";

impl Bound {
    pub(crate) fn has_prompt(&self) -> bool {
        self.guidance.is_some() || !self.safety.protected_paths.is_empty()
    }

    fn checksum(&self) -> String {
        let mut value =
            json!({"workspace":self.workspace, "guidance":self.guidance, "safety":self.safety});
        value.sort_all_objects();
        digest(value.to_string().as_bytes())
    }

    pub(crate) fn saved(value: Option<&Value>) -> Result<Option<Self>, WorkflowError> {
        let Some(value) = value else { return Ok(None) };
        let damaged = || WorkflowError::Resume("saved workspace rules are damaged".into());
        let rules: Self = serde_json::from_value(value.clone()).map_err(|_| damaged())?;
        if rules.digest != rules.checksum() || serde_json::to_value(&rules)? != *value {
            return Err(damaged());
        }
        Ok(Some(rules))
    }

    #[must_use]
    pub fn summary(&self) -> Value {
        json!({"workspace":self.workspace,"digest":self.digest,"safety":self.safety,
            "guidance_bytes":self.guidance.as_ref().map_or(0,String::len)})
    }

    #[must_use]
    pub fn current(&self, settings: &Settings, config: &Path) -> &'static str {
        match settings
            .get(&self.workspace)
            .map(|entry| entry.resolve(&self.workspace, config))
        {
            None => "removed",
            Some(Err(_)) => "unreadable",
            Some(Ok(now)) if now.digest == self.digest => "same",
            Some(Ok(_)) => "changed",
        }
    }

    pub(crate) fn protects(&self, path: &Path) -> bool {
        if self.safety.protected_paths.is_empty() {
            return false;
        }
        let text = path.to_string_lossy();
        self.safety
            .protected_paths
            .iter()
            .any(|prefix| under(&text, &prefix.to_string_lossy()))
    }
}

pub enum Checkpoint {
    New,
    Started(Option<Bound>),
}

impl Store {
    #[must_use]
    pub fn with_workspace_rules(mut self, settings: &Settings) -> Self {
        self.rule_names = settings.keys().cloned().collect();
        self
    }

    /// # Errors
    /// Returns registry or file errors for the selected checkout.
    pub fn project_rules(
        &self,
        root: &Path,
        settings: &Settings,
        config: &Path,
    ) -> Result<Option<Bound>> {
        if settings.is_empty() || schema_version(&self.connection)? < SPACES_VERSION {
            return Ok(None);
        }
        let name: Option<String> = self
            .connection
            .query_row(
                "SELECT workspace FROM spaces WHERE root=?1",
                [root.canonicalize()?.to_str()],
                |row| row.get(0),
            )
            .optional()?;
        name.as_ref()
            .and_then(|key| settings.get(key).map(|entry| entry.resolve(key, config)))
            .transpose()
    }

    /// # Errors
    /// Rejects corrupt checkpoints, including edits to the saved instructions.
    pub fn checkpoint_rules(&self, run: RunId) -> Result<Checkpoint> {
        if schema_version(&self.connection)? >= CHECKPOINT_VERSION {
            let saved: Option<String> = self
                .connection
                .query_row(
                    "SELECT inputs FROM run_checkpoints WHERE run_id=?1",
                    [run.get()],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(raw) = saved {
                let inputs: Value = serde_json::from_str(&raw)?;
                return Ok(Checkpoint::Started(Bound::saved(inputs.get(KEY))?));
            }
        }
        Ok(Checkpoint::New)
    }
}

/// # Errors
/// Rejects missing, replaced or unreadable checkouts and unsafe instruction files.
pub fn repository_rules(
    space: &crate::spaces::Registration,
) -> Result<Vec<(crate::context::InstructionSource, String)>> {
    crate::spaces::check_root(std::slice::from_ref(space), &space.root)?;
    let revision = crate::context::commit(&space.root, "HEAD")?;
    let files = crate::context::load_instructions(&space.root, revision.trim(), Path::new("."))?;
    for (_, text) in &files {
        ensure!(
            Scanner::default()
                .check("repository guidance", text)
                .is_ok(),
            "possible secret in repository guidance"
        );
    }
    Ok(files)
}

impl Store {
    /// # Errors
    /// Rejects unreadable reports or damaged rules.
    pub fn report_rules(&self, run: RunId) -> Result<Option<Bound>> {
        Ok(Bound::saved(
            self.local_report(run)?.get("workspace_rules"),
        )?)
    }
}
