use std::os::unix::fs::MetadataExt;
use std::path::Component;

use super::orcargo::{Attempt, Event};
use super::{
    Context, Deserialize, Host, Kind, LocalLease, Path, PathBuf, Release, Result, Scanner,
    Serialize, Target, Value, ensure, extensions, fs, hash, json, model_policy, now, private_dir,
};
use crate::secret_scan::fingerprint;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Started,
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
            Self::Started | Self::Proposed | Self::Returning | Self::Drilling | Self::Blocked
        )
    }

    fn state(self) -> &'static str {
        match self {
            Self::Verified => "verified",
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
    digest: String,
    reason: String,
    version: String,
    at_ms: u64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    pub target: String,
    pub configuration: String,
    pub release: Release,
    pub production_approval: Option<String>,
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
}

impl Record {
    pub fn view(&self) -> Result<Value> {
        let record = serde_json::to_value(self)?;
        let id = hash(&record)?;
        let mut view = json!({"record":record,"digest":id,"state":self.phase.state()});
        if self.phase == Phase::Proposed {
            view["command"] = json!(format!("deploy back {} --digest {id}", self.target));
        }
        Scanner::default().check("deployment receipt", &view.to_string())?;
        Ok(view)
    }
}

pub(super) struct Session<'a> {
    pub name: &'a str,
    pub host: Host<'a>,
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

fn read(path: &Path) -> Result<Value> {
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
        })
    }

    fn write(&self, name: &str, value: &Value) -> Result<()> {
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
        let at_ms = now()?;
        record.phase = Phase::Settled;
        record.duration_ms = at_ms.saturating_sub(record.started_ms);
        record.settlement = Some(Settlement {
            digest: id.into(),
            reason: reason.into(),
            version,
            at_ms,
        });
        self.save(&record)
    }

    fn binding(&self, release: &Release, previous: &str) -> Value {
        json!({"target":self.name,"configuration":self.host.binding,"release":release,
            "previous":previous})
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
        receipt["operator_hash"] =
            json!(fingerprint(Some(&self.root), &format!("operator {owner}"))?);
        receipt["at_ms"] = json!(now()?);
        let id = hash(&receipt)?;
        eprintln!(
            "Approve production {} from {previous} to {} for release {}",
            self.name, release.version, release.digest
        );
        confirm(&id)?;
        let signature = fingerprint(Some(&self.root), &format!("approval {id}"))?;
        self.write(
            "approval.json",
            &json!({"approval":receipt,"signature":signature}),
        )?;
        Ok(json!({"state":"approved","digest":id,"approval":receipt}))
    }

    pub fn consume(
        &self,
        release: &Release,
        previous: &str,
        confirm: impl FnOnce(&str) -> Result<()>,
    ) -> Result<String> {
        let path = self.root.join("approval.json");
        let view = read(&path).map_err(|error| {
            crate::history::verification_error(&error, "production approval required")
        })?;
        let approval = &view["approval"];
        let id = hash(approval)?;
        let mut expected = self.binding(release, previous);
        expected["operator_hash"] = approval["operator_hash"].clone();
        expected["at_ms"] = approval["at_ms"].clone();
        let used = self.root.join(format!("used-{id}.json"));
        ensure!(
            *approval == expected
                && view["signature"] == fingerprint(Some(&self.root), &format!("approval {id}"))?
                && !used.try_exists()?,
            crate::history::Refused::Evidence("wrong or used production approval")
        );
        eprintln!(
            "Start production {} from {previous} to {}",
            self.name, release.version
        );
        confirm(&release.digest)?;
        fs::rename(path, used)?;
        fs::File::open(&self.root)?.sync_all()?;
        Ok(id)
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
    snapshots(&root, name, release, |record| {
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

fn snapshots(
    root: &Path,
    name: &str,
    release: &str,
    mut visit: impl FnMut(Record) -> Result<()>,
) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let Some(id) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        if let Some(record) = load(&path, name)?
            && record.release.digest == release
            && record.view()?["digest"] == id
        {
            visit(record)?;
        }
    }
    Ok(())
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
    snapshots(&folder(name, state)?, name, release, |record| {
        if let Some(id) = record.production_approval {
            *attempts.entry(id).or_default() |= record.phase == Phase::Restored;
        }
        Ok(())
    })?;
    Ok(!attempts.is_empty() && attempts.values().all(|restored| *restored))
}
