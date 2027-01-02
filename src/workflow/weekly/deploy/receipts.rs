use std::os::unix::fs::MetadataExt;
use std::path::Component;

use super::orcargo::{Attempt, Event};
use super::signing::{Authority, Choice, Confirmation, Subject};
use super::{
    Context, Deserialize, Host, Kind, LocalLease, Path, PathBuf, Release, Result, Scanner,
    Serialize, Target, Value, ensure, extensions, fs, hash, json, model_policy, now, private_dir,
};
use crate::secret_scan::fingerprint;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Started,
    Staged,
    Proposed,
    Returning,
    Drilling,
    Verified,
    Restored,
    Practised,
    PracticeFailed,
    Blocked,
    Settled,
}

impl Phase {
    pub fn pending(self) -> bool {
        matches!(
            self,
            Self::Started
                | Self::Staged
                | Self::Proposed
                | Self::Returning
                | Self::Drilling
                | Self::Blocked
        )
    }

    fn state(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Staged => "staged",
            Self::Settled => "settled",
            Self::Restored => "restored",
            Self::Practised => "practised",
            Self::PracticeFailed => "practice failed",
            Self::Started | Self::Returning | Self::Drilling | Self::Proposed | Self::Blocked => {
                "needs a decision"
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Settlement {
    pub digest: String,
    pub reason: String,
    pub version: String,
    at_ms: u64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    pub target: String,
    pub configuration: String,
    pub release: Release,
    pub production_approval: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmations: Vec<Confirmation>,
    pub previous: String,
    pub backup: Event,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub preflight: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settlement: Option<Settlement>,
    pub attempts: usize,
    pub prefix: String,
    pub update: Option<Attempt>,
    pub checks: Value,
    pub rollback: Option<Attempt>,
    pub recovery: Value,
    pub data_before: Option<String>,
    pub data_after: Option<String>,
    pub planted: bool,
    pub drill_count: usize,
    pub drill: Option<Event>,
    pub phase: Phase,
    pub started_ms: u64,
    pub returning_ms: Option<u64>,
    pub recovery_ms: Option<u64>,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incident: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollout: Option<super::stages::Rollout>,
}

impl Record {
    pub fn view(&self) -> Result<Value> {
        let record = serde_json::to_value(self)?;
        let id = hash(&record)?;
        let mut view = json!({"record":record,"digest":id,"state":self.phase.state()});
        if self.phase == Phase::Proposed {
            view["command"] = json!(format!("deploy back {} --digest {id}", self.target));
        }
        if self.phase == Phase::Staged
            && self
                .rollout
                .as_ref()
                .filter(|r| !r.stages.is_empty())
                .and_then(super::stages::Rollout::next)
                .is_some()
        {
            view["command"] = json!(format!("deploy widen {} --digest {id}", self.target));
        }
        Scanner::default().check("deployment receipt", &view.to_string())?;
        Ok(view)
    }
}

pub(super) struct Session<'a> {
    pub name: &'a str,
    pub host: Host<'a>,
    pub scope: Option<(&'a super::Store, PathBuf, String)>,
    pub authority: Option<Authority<'a>>,
    pub root: PathBuf,
    _lease: LocalLease,
}

pub(super) fn folder(name: &str, state: &Path) -> Result<PathBuf> {
    ensure!(
        model_policy::valid_id(name)
            && !state.components().any(|p| p == Component::ParentDir)
            && state
                .ancestors()
                .find(|p| p.exists())
                .is_some_and(extensions::outside_git),
        "unsafe target or state"
    );
    Ok(state.join("deployments").join(name))
}

pub(super) fn read(path: &Path) -> Result<Value> {
    ensure!(
        extensions::operator_file(path) && path.metadata()?.len() <= 1024 * 1024,
        crate::history::Refused::Evidence("unsafe deployment receipt")
    );
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(super) fn load(path: &Path, name: &str) -> Result<Option<Record>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let view = read(path)?;
    let record: Record = serde_json::from_value(view["record"].clone())
        .map_err(|_| anyhow::anyhow!("invalid deployment receipt"))?;
    ensure!(
        record.target == name && record.view()? == view,
        crate::history::Refused::Evidence("deployment receipt changed")
    );
    Ok(Some(record))
}

impl Target {
    pub(super) fn due(&self, name: &str, state: &Path) -> Result<bool> {
        let file = folder(name, state)?.join("practice.json");
        let host = Host::bind(self)?;
        let Some(record) = load(&file, name)? else {
            return Ok(true);
        };
        let finished = record.started_ms.saturating_add(record.duration_ms);
        Ok(record.phase != Phase::Practised
            || record.configuration != host.binding
            || now()?
                .checked_sub(finished)
                .is_none_or(|age| age >= u64::from(self.practice_days) * 86_400_000))
    }
}

impl<'a> Session<'a> {
    pub fn open(name: &'a str, config: &'a Target, state: &Path) -> Result<Self> {
        let root = folder(name, state)?;
        let host = Host::bind(config)?;
        for dir in [root.parent().context("missing parent")?, root.as_path()] {
            private_dir(dir)?;
            let meta = dir.metadata()?;
            ensure!(
                meta.mode().trailing_zeros() >= 6 && meta.uid() == nix::unistd::geteuid().as_raw(),
                "expected private deployment state"
            );
            fs::File::open(dir.parent().context("missing parent")?)?.sync_all()?;
        }
        let lease = LocalLease::open(&root.join("target.lock"))?;
        Ok(Self {
            name,
            host,
            root,
            _lease: lease,
            authority: None,
            scope: None,
        })
    }

    pub(super) fn write(&self, name: &str, value: &Value) -> Result<()> {
        Scanner::default().check("deployment receipt", &value.to_string())?;
        super::super::save(&self.root.join(name), value)?;
        fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }

    pub fn save(&self, record: &Record) -> Result<Value> {
        let view = record.view()?;
        let id = view["digest"]
            .as_str()
            .context("missing deployment digest")?;
        self.write(&format!("{id}.json"), &view)?;
        if matches!(record.phase, Phase::Practised | Phase::PracticeFailed) {
            self.write("practice.json", &view)?;
        }
        self.write("current.json", &view)?;
        Ok(view)
    }

    pub fn current(&self) -> Result<Option<Record>> {
        load(&self.root.join("current.json"), self.name)
    }

    pub fn pending(&self) -> Result<bool> {
        Ok(self.current()?.is_some_and(|r| r.phase.pending()))
    }

    pub fn settle(
        &self,
        id: &str,
        reason: &str,
        confirm: impl FnOnce(&str) -> Result<()>,
    ) -> Result<Value> {
        let mut record = self.current()?.context("no deployment")?;
        ensure!(
            record.phase.pending() && record.view()?["digest"] == id,
            crate::history::Refused::Evidence("expected the current pending deployment digest")
        );
        ensure!(
            !reason.trim().is_empty()
                && reason.len() <= 512
                && !reason.chars().any(char::is_control)
                && !reason.contains(['/', '\\']),
            "use a single line of up to 512 bytes without paths"
        );
        Scanner::default().check("settlement reason", reason)?;
        self.host.supported()?;
        let version = self.host.version()?;
        if record.rollout.is_some() {
            self.host.undivided(&version)?;
        }
        if self.authority.is_some() {
            self.confirm_recovery(&mut record, id, Choice::Settle(&version, reason))?;
            confirm(id)?;
        } else {
            eprintln!(
                "Settle pending deployment on {} at {version} after manual recovery",
                self.name
            );
            confirm(id)?;
            self.host.finished_history()?;
            ensure!(
                self.host.version()? == version,
                "running version changed during confirmation"
            );
        }
        if record.rollout.is_some() {
            self.host.undivided(&version)?;
        }
        let at_ms = now()?;
        record.phase = Phase::Settled;
        if record.rollout.is_none() {
            record.duration_ms = at_ms.saturating_sub(record.started_ms);
        }
        record.settlement = Some(Settlement {
            digest: id.into(),
            reason: reason.into(),
            version,
            at_ms,
        });
        self.persist(&mut record)
    }

    pub(super) fn binding(&self, release: &Release, previous: &str) -> Value {
        json!({"target":self.name,"configuration":self.host.binding,"release":release,
            "previous":previous})
    }

    pub(super) fn deployment<'b>(
        &'b self,
        release: &'b Release,
    ) -> Option<(&'b super::Store, crate::hotfix::approval::Deployment<'b>)> {
        let (store, source, commit) = self.scope.as_ref()?;
        Some((
            *store,
            crate::hotfix::approval::Deployment {
                target: self.name,
                repository: &self.host.config.repository,
                source,
                commit,
                release: &release.digest,
                version: &release.version,
                configuration: &self.host.binding,
                production: self.host.config.production(),
                settings: self.authority.as_ref().map(|a| a.settings),
            },
        ))
    }

    pub fn approve(
        &self,
        release: &Release,
        owner: &str,
        confirm: impl FnOnce(&str) -> Result<()>,
    ) -> Result<Value> {
        ensure!(
            self.host.config.kind == Kind::Production && !self.pending()?,
            "approval unavailable"
        );
        self.host.supported()?;
        let previous = self.host.version()?;
        release.require_upgrade(&previous)?;
        let mut receipt = self.binding(release, &previous);
        if let Some(share) = self.host.config.first_share() {
            receipt["first_share"] = json!(share);
        }
        receipt["operator_hash"] =
            json!(fingerprint(Some(&self.root), &format!("operator {owner}"))?);
        let at = now()?;
        receipt["at_ms"] = json!(at);
        let coverage = if let Some((store, action)) = self.deployment(release) {
            action.coverage(store, &previous, i64::try_from(at / 1000)?)?
        } else {
            None
        };
        if let Some(extra) = &coverage {
            extra.insert(&mut receipt);
        }
        let id = hash(&receipt)?;
        let mut saved = json!({"approval":receipt});
        let mut view = json!({"state":"approved","digest":id,"approval":receipt});
        if let Some(authority) = &self.authority {
            let subject = Subject {
                session: self,
                release,
                previous: &previous,
                id: &id,
                choice: Choice::Approve,
            };
            let (proof, summary) = subject.confirm(authority, owner, coverage.as_ref())?;
            ensure!(
                !self.pending()? && self.host.version()? == previous,
                "deployment changed during confirmation"
            );
            saved["operator"] = json!(owner);
            saved["proof"] = json!(proof);
            view["confirmation"] = json!(summary);
            view["confirmation"]["verified"] = json!(true);
            view["confirmation"]["problem"] = Value::Null;
            super::safety::check()?;
        } else {
            eprintln!(
                "Approve production {} from {previous} to {} for release {}{}",
                self.name,
                release.version,
                release.digest,
                self.first_prompt()
            );
        }
        confirm(&id)?;
        saved["signature"] = json!(fingerprint(Some(&self.root), &format!("approval {id}"))?);
        if let Some((store, action)) = self.deployment(release) {
            action.record_approval(store, &saved, &previous)?;
        }
        self.write("approval.json", &saved)?;
        Ok(view)
    }

    pub fn consume(
        &self,
        release: &Release,
        previous: &str,
        confirm: impl FnOnce(&str) -> Result<()>,
    ) -> Result<(String, Option<Confirmation>)> {
        let path = self.root.join("approval.json");
        let view = read(&path).map_err(|error| {
            crate::history::verification_error(&error, "production approval required")
        })?;
        let approval = &view["approval"];
        let id = hash(approval)?;
        let subject = Subject {
            session: self,
            release,
            previous,
            id: &id,
            choice: Choice::Approve,
        };
        self.unspent(&id)?;
        let confirmation = subject.approval(&view)?;
        let operator_config = if approval.get("hotfixes").is_some() {
            ensure!(self.scope.is_some(), "missing hotfix deployment context");
            let authority = self
                .authority
                .as_ref()
                .context("hotfix requires Touch ID")?;
            Some((
                authority.config,
                super::digest(&fs::read(authority.config)?),
            ))
        } else {
            None
        };
        if let Some((store, action)) = self.deployment(release) {
            action.check_pending(store, &view, previous)?;
        }
        let used = if confirmation.is_some() {
            self.root.join(format!("used-approve-deployment-{id}.json"))
        } else {
            self.root.join(format!("used-{id}.json"))
        };
        eprintln!(
            "Start production {} from {previous} to {}{}",
            self.name,
            release.version,
            self.first_prompt()
        );
        confirm(&release.digest)?;
        if let Some((file, before)) = operator_config {
            ensure!(
                super::digest(&fs::read(file)?) == before,
                "deployment configuration changed during confirmation"
            );
        }
        if confirmation.is_some() {
            ensure!(
                read(&path)? == view
                    && self.host.version()? == previous
                    && self.host.config.binding()? == self.host.binding,
                "production approval changed during confirmation"
            );
            self.unspent(&id)?;
            subject.approval(&view)?;
            super::safety::check()?;
        }
        // Spend the database links first. If the process dies before the
        // rename, the still-present file has no unspent links and cannot run.
        // Both writes must finish before prepare can start the backup.
        if let Some((store, action)) = self.deployment(release) {
            action.authorize(store, Some(&view), || Ok(previous.into()))?;
        }
        fs::rename(path, used)?;
        fs::File::open(&self.root)?.sync_all()?;
        Ok((id, confirmation))
    }
}

// A newer release may already have replaced current.json. Keep using the
// digest-named snapshots as evidence, never an unverified JSON fragment.
pub(crate) fn hotfix_receipt(state: &Path, name: &str, release: &str) -> Result<Value> {
    let root = folder(name, state)?;
    if let Some(record) = load(&root.join("current.json"), name)?
        && record.release.digest == release
    {
        return record.view();
    }
    if !root.try_exists()? {
        return Ok(Value::Null);
    }
    let mut last = None;
    snapshots(&root, name, Some(release), |record| {
        let key = (
            record.started_ms,
            record.duration_ms,
            !record.phase.pending(),
            record.rollback.is_some(),
        );
        if last.as_ref().is_none_or(|(old, _)| *old < key) {
            last = Some((key, record.view()?));
        }
        Ok(())
    })?;
    Ok(last.map_or(Value::Null, |(_, view)| view))
}

pub(super) fn snapshots(
    root: &Path,
    name: &str,
    release: Option<&str>,
    mut visit: impl FnMut(Record) -> Result<()>,
) -> Result<usize> {
    // The history reader counts each bad file. Commands that use a specific
    // release still stop on a read error.
    let mut damaged = 0;
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if release.is_none() && path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        let record = match load(&path, name) {
            Ok(Some(record)) => record,
            Ok(None) => continue,
            Err(error) => {
                if release.is_some() {
                    return Err(error);
                }
                damaged += 1;
                continue;
            }
        };
        if release.is_none_or(|expected| record.release.digest == expected) {
            if record.view()?["digest"] == id {
                visit(record)?;
            } else if release.is_none() {
                damaged += 1;
            }
        }
    }
    Ok(damaged)
}

// One approval pays for one attempt. Its pending and verified snapshots
// remain on disk even when that same attempt has since been rolled back.
pub(crate) fn production_restored(state: &Path, name: &str, release: &str) -> Result<bool> {
    let latest = hotfix_receipt(state, name, release)?;
    if latest["record"]["phase"] != "restored" {
        return Ok(false);
    }
    let mut attempts = std::collections::BTreeMap::new();
    if let Some(id) = latest["record"]["production_approval"].as_str() {
        attempts.insert(id.to_owned(), true);
    }
    snapshots(&folder(name, state)?, name, Some(release), |record| {
        if let Some(id) = record.production_approval {
            *attempts.entry(id).or_default() |= record.phase == Phase::Restored;
        }
        Ok(())
    })?;
    Ok(!attempts.is_empty() && attempts.values().all(|restored| *restored))
}

pub(crate) fn pending_matches(state: &Path, target: &str, raw: &str) -> bool {
    folder(target, state)
        .and_then(|root| read(&root.join("approval.json")))
        .is_ok_and(|v| serde_json::to_string(&v).is_ok_and(|text| text == raw))
}
