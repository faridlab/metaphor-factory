//! Reopen the selected approval under the release lock, even if a later
//! preparation replaced latest.json. Use the normal verifier for every byte.
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{Action, Operator, Refused, Selection, Settings, fs, read};

impl Settings {
    pub(in crate::workflow::weekly) fn for_deployment(
        &self,
        repository: &str,
        expected: Option<&str>,
        operator: &Operator<'_>,
        compare_migrations: bool,
    ) -> Result<Value> {
        let action = Action::Verify {
            repository: repository.into(),
            folder: None,
        };
        self.with_selection(
            &action,
            operator,
            compare_migrations,
            |_| anyhow::bail!("unexpected approval"),
            |job, latest| {
                let selection =
                    approved(latest.parent().context("missing release root")?, expected)?;
                job.revision.clone_from(&selection.commit);
                Ok(selection)
            },
        )
    }
}

fn approved(root: &Path, expected: Option<&str>) -> Result<Selection> {
    let mut candidates = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path().join("approval.json");
        if !path.try_exists()? {
            continue;
        }
        let approval = read(&path)?;
        let id = approval["digest"]
            .as_str()
            .context(Refused::Evidence("missing approved digest"))?;
        if expected.is_none_or(|wanted| wanted == id) {
            candidates.push((
                approval["at"]
                    .as_u64()
                    .context(Refused::Evidence("missing approval time"))?,
                entry.path(),
                id.to_owned(),
            ));
        }
    }
    candidates.sort_unstable();
    let (at, dir, id) = candidates
        .pop()
        .context(Refused::Evidence("approved release required"))?;
    ensure!(
        candidates.last().is_none_or(|other| other.0 < at),
        Refused::Evidence("ambiguous approval time")
    );
    let record = read(&dir.join("record.json"))?;
    let reason: Option<String> = serde_json::from_value(record["reason"].clone())?;
    Ok(Selection {
        commit: serde_json::from_value(record["commit"].clone())?,
        version: reason
            .as_ref()
            .map(|_| serde_json::from_value(record["version"].clone()))
            .transpose()?,
        reason,
        digest: Some(id),
    })
}

impl Settings {
    pub(super) fn migration_fact(
        &self,
        job: &super::Job<'_>,
        plan: &Value,
    ) -> Option<&'static str> {
        job.policy.document.migrations.as_ref()?;
        let [major, minor, patch]: [u32; 3] = serde_json::from_value(plan["base"].clone()).ok()?;
        let tag = self.tag(job, &format!("{major}.{minor}.{patch}")).ok()?;
        let id = super::git::text(
            &job.source,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/tags/{tag}^{{commit}}"),
            ],
        )
        .ok()?;
        let base = super::Revision::try_from(id.trim().to_owned()).ok()?;
        crate::workflow::migrations::comparison(&job.source, &job.policy, &base, &job.revision)
    }
}

pub(super) fn record(folder: &Path) -> Result<(Value, String)> {
    let file = folder.join("record.json");
    ensure!(
        super::extensions::operator_file(&file),
        "unsafe release record"
    );
    let bytes = fs::read(file)?;
    Ok((serde_json::from_slice(&bytes)?, super::digest(&bytes)))
}

pub(crate) fn evidence(root: &Path, expected: &str) -> Result<(Value, Value)> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path().join("approval.json");
        if !path.try_exists()? {
            continue;
        }
        let approval = read(&path)?;
        if approval["digest"] == expected {
            let (record, id) = record(&entry.path())?;
            ensure!(id == expected, "release digest differs");
            return Ok((record, approval));
        }
    }
    anyhow::bail!("missing release approval")
}
