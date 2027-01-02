//! Rebuild the signed bytes only from reviewed release evidence.
use super::{
    Action, Context, Job, Refused, Result, Serialize, Settings, Store, Value, absent, ensure, git,
    json, read, safety,
};
use crate::presence::{self, Proof};

#[derive(Serialize)]
struct Artifact<'a> {
    name: &'a str,
    sha256: &'a str,
}

#[derive(Serialize)]
struct Statement<'a> {
    purpose: &'static str,
    version: u32,
    operation: &'static str,
    repository: &'a str,
    release_version: &'a str,
    tag: &'a str,
    commit: &'a str,
    digest: &'a str,
    artifacts: &'a [Artifact<'a>],
    operator: &'a str,
    method: &'a str,
    key: Option<&'a str>,
    signed_at: i64,
}

pub(super) struct Subject<'a> {
    repository: &'a str,
    record: &'a Value,
    digest: &'a str,
    artifacts: Vec<Artifact<'a>>,
}

impl<'a> Subject<'a> {
    pub(super) fn new(repository: &'a str, names: &'a [String], view: &'a Value) -> Result<Self> {
        let record = &view["record"];
        let mut artifacts = Vec::new();
        for name in names {
            let sha256 = record["build"]["files"][name]["sha256"]
                .as_str()
                .context("missing artifact digest")?;
            artifacts.push(Artifact { name, sha256 });
        }
        Ok(Self {
            repository,
            record,
            digest: view["digest"].as_str().context("missing release digest")?,
            artifacts,
        })
    }

    pub(super) fn bytes(
        &self,
        operator: &str,
        method: &str,
        key: Option<&str>,
        signed_at: i64,
    ) -> Result<String> {
        Ok(serde_json::to_string(&Statement {
            purpose: "metaphor-factory approval",
            version: 1,
            operation: "approve-release",
            repository: self.repository,
            release_version: self.record["version"].as_str().context("missing version")?,
            tag: self.record["tag"].as_str().context("missing tag")?,
            commit: self.record["commit"].as_str().context("missing commit")?,
            digest: self.digest,
            artifacts: &self.artifacts,
            operator,
            method,
            key,
            signed_at,
        })?)
    }

    pub(super) fn check<'b>(
        &self,
        store: &Store,
        settings: Option<&presence::Settings>,
        saved: &'b Value,
    ) -> Result<&'b str> {
        let proof: Option<Proof> = serde_json::from_value(saved["proof"].clone())?;
        ensure!(
            saved["digest"] == self.digest,
            Refused::Evidence("approval does not match record")
        );
        let owner =
            store.approval_operator(saved["operator"].as_str().context("missing operator")?)?;
        Proof::check_digest(proof.as_ref(), settings, |method, key, time| {
            ensure!(saved["at"] == time, "approval time changed");
            self.bytes(owner, method, key, time)
        })?;
        Ok(owner)
    }
}

impl Settings {
    pub(super) fn confirmation(
        &self,
        job: &Job<'_>,
        store: &Store,
        action: &Action,
        view: &Value,
        plan: &Value,
    ) -> Result<Option<Value>> {
        let (
            Some(settings),
            Action::Approve {
                operator, digest, ..
            },
        ) = (job.batch.operator.approval, action)
        else {
            return Ok(None);
        };
        let tag = plan["tag"].as_str().context("missing release tag")?;
        absent(job, tag)?;
        let owner = store.approval_operator(operator)?;
        let subject = Subject::new(job.name, &self.artifacts, view)?;
        let path = job.history.join("approval.json");
        let previous = path.try_exists()?.then(|| read(&path)).transpose()?;
        if let Some(saved) = &previous
            && let Ok(prior) = subject.check(store, Some(settings), saved)
        {
            ensure!(
                prior == owner,
                Refused::Evidence("already approved by another operator")
            );
        }
        let version = plan["version"]
            .as_str()
            .context("missing release version")?;
        let reason = format!(
            "Approve release {} {version} at {}",
            job.name,
            &digest[..12]
        );
        let at = store
            .connection
            .query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        eprintln!("{reason}");
        let proof = Proof::confirm_digest(
            Some(settings),
            at,
            &reason,
            "the release digest",
            digest,
            |method, key, time| subject.bytes(owner, method, key, time),
        )?;

        let mut current = job.batch.prepare(job.name, job.repo)?;
        let latest = action.select(&mut current, &job.batch.root.join("latest.json"))?;
        current.history.clone_from(&job.history);
        let mut fresh = self.changes(&current, store, tag)?;
        self.complete_plan(&current, &latest, &self.version(&current)?, tag, &mut fresh)?;
        ensure!(
            git::text(
                &current.source,
                &["for-each-ref", "--count=1", "refs/replace"]
            )?
            .is_empty()
                && latest.digest.as_ref() == Some(digest)
                && self.review(&current, &fresh)?["digest"] == *digest
                && path.try_exists()?.then(|| read(&path)).transpose()? == previous,
            Refused::Evidence("release changed during confirmation")
        );
        let saved = json!({"operator":owner,"digest":digest,"at":at,"proof":proof});
        subject.check(store, Some(settings), &saved)?;
        safety::check()?;
        absent(job, tag)?;
        Ok(Some(saved))
    }

    pub(super) fn verified_approval(
        &self,
        job: &Job<'_>,
        store: &Store,
        action: &Action,
        view: &mut Value,
    ) -> Result<bool> {
        let settings = job.batch.operator.approval;
        let saved = &view["approval"];
        let checked = Subject::new(job.name, &self.artifacts, view)?.check(store, settings, saved);
        if settings.is_none() && saved.get("proof").is_none() {
            let owner = checked?;
            if let Action::Approve { operator, .. } = action {
                ensure!(
                    operator.trim() == owner,
                    Refused::Evidence("already approved by another operator")
                );
            }
            return Ok(true);
        }
        let details = &saved["proof"]["details"];
        let time = serde_json::from_value::<Proof>(saved["proof"].clone())
            .ok()
            .and_then(|p| p.signed_at().ok());
        let status = json!({"method":details["method"].as_str().unwrap_or("unsigned"),"key":details["key"],
            "signed_at":time,"verified":checked.is_ok(),"problem":checked.as_ref().err().map(ToString::to_string)});
        if !matches!(action, Action::Show { .. }) {
            checked?;
        }
        let valid = status["verified"] == true;
        view["confirmation"] = status;
        Ok(valid)
    }
}
