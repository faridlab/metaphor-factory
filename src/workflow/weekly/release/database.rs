//! Compare committed migration files and describe the saved result without Git.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Job, Path, Refused, Revision, Settings, digest, extensions, fs, git, tag_exists};
use crate::workflow::migrations;

fn previous(plan: &Value) -> serde_json::Result<String> {
    let [major, minor, patch]: [u32; 3] = serde_json::from_value(plan["base"].clone())?;
    Ok(format!("{major}.{minor}.{patch}"))
}

impl Settings {
    pub(super) fn database_comparison(&self, job: &Job<'_>, plan: &Value) -> Result<Value> {
        let unknown = |reason: &str| json!({"state":"unknown","reason":reason});
        if job.policy.document.migrations.is_none() {
            return Ok(unknown("no_migration_rules"));
        }
        let tag = self.tag(job, &previous(plan)?)?;
        if !tag_exists(job, &tag)? {
            return Ok(unknown("no_previous_release"));
        }
        let id = git::text(
            &job.source,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/tags/{tag}^{{commit}}"),
            ],
        )?;
        let base = Revision::try_from(id.trim().to_owned())?;
        Ok(
            match migrations::comparison(&job.source, &job.policy, &base, &job.revision)? {
                Some(state) => json!({"state":state}),
                None => unknown("no_migration_files"),
            },
        )
    }
}

pub(super) fn receipt(root: &Path) -> Result<Option<(Value, String)>> {
    let file = root.join("database.json");
    if file
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    ensure!(
        extensions::operator_file(&file),
        Refused::Evidence("unsafe migration comparison receipt")
    );
    let bytes = fs::read(file)?;
    let value = serde_json::from_slice(&bytes).context(Refused::Evidence(
        "cannot read the migration comparison receipt",
    ))?;
    Ok(Some((value, digest(&bytes))))
}

/// Describe the prepared comparison using only the trusted release record.
#[must_use]
pub fn words(record: &Value) -> Value {
    let unknown = |reason: &str| {
        json!({"code":"unknown","sentence":format!(
            "It is not known whether this release changes the database. {reason}"
        )})
    };
    if !record.is_object() {
        return unknown("The release evidence cannot be trusted.");
    }
    let Some(fact) = record.get("database") else {
        return unknown(
            "This release was prepared before Factory recorded migration comparisons. Prepare it again with --version and --reason to compare.",
        );
    };
    let unreadable = "The migration comparison cannot be read.";
    if fact["state"] == "unknown" {
        return unknown(match fact["reason"].as_str() {
            Some("no_migration_rules") => "The release policy has no migration rules.",
            Some("no_previous_release") => "There is no previous release tag to compare with.",
            Some("no_migration_files") => {
                "A configured migration folder has no regular files in this release."
            }
            _ => unreadable,
        });
    }
    let Ok(version) = previous(record) else {
        return unknown(unreadable);
    };
    let sentence = if fact == &json!({"state":"changed"}) {
        format!("The migration files changed since release {version}.")
    } else if fact == &json!({"state":"unchanged"}) {
        format!("The migration files are the same as in release {version}.")
    } else {
        return unknown(unreadable);
    };
    json!({"code":fact["state"],"sentence":sentence})
}
