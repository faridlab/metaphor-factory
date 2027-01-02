use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Area, Kind, Mode, Project, Settings, records::Peer};
use crate::{
    git,
    handoff::{Handoff, Revision},
    integration::{IntegrationReceipt, PullRequestState},
    run::RunId,
    store::Store,
    supervisor,
    worktree::common_directory,
};

const MAX_PEERS: u32 = 32;
const MAX_PATCH: usize = 1024 * 1024;
const MAX_INPUT: usize = crate::workflow::MAX_INPUT_BYTES;

fn read(path: &Path, limit: usize) -> Option<Vec<u8>> {
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(u64::try_from(limit).ok()? + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

#[derive(Deserialize)]
struct Scope {
    write_paths: Vec<PathBuf>,
}

fn scope(path: &Path) -> Option<Vec<PathBuf>> {
    Some(
        serde_json::from_slice::<Scope>(&read(path, MAX_INPUT)?)
            .ok()?
            .write_paths,
    )
}

pub struct Work {
    id: RunId,
    project: Project,
    repo: Option<PathBuf>,
    area: Area,
    diff: Option<(Revision, Revision)>,
    approved: bool,
    planned_base: Option<Revision>,
}

impl Work {
    /// Read only declarative inputs. Dispatch still checks their full fingerprint.
    #[must_use]
    pub fn planned(
        id: RunId,
        project: Project,
        repo: Option<PathBuf>,
        policy: &Path,
        task: &Path,
        base: &str,
    ) -> Self {
        let paths = scope(policy);
        let task = read(task, MAX_INPUT).and_then(|bytes| String::from_utf8(bytes).ok());
        let mut area = Area::planned(
            paths.as_deref().unwrap_or_default(),
            task.as_deref().unwrap_or_default(),
        );
        area.partial |= paths.is_none() || task.is_none();
        Self {
            id,
            project,
            repo,
            area,
            diff: None,
            approved: false,
            planned_base: Revision::try_from(base.to_owned()).ok(),
        }
    }
}

#[derive(Deserialize)]
struct Pull {
    number: u64,
    files: Vec<Changed>,
    #[serde(rename = "changedFiles")]
    count: usize,
}

#[derive(Deserialize)]
struct Changed {
    path: PathBuf,
}

fn pulls(
    account: &crate::spaces::Account,
    repository: &str,
    cancel: &AtomicBool,
) -> Option<Vec<Pull>> {
    if !crate::integration::valid_repository(repository) {
        return None;
    }
    let mut command = Command::new("gh");
    account.gh(&mut command).ok()?;
    command.env("GH_PROMPT_DISABLED", "1").args([
        "pr",
        "list",
        "--repo",
        repository,
        "--state",
        "open",
        "--limit",
        "21",
        "--json",
        "number,changedFiles,files",
    ]);
    let result = supervisor::capture(command, Duration::from_secs(4), cancel).ok()?;
    if !result.status.success() {
        return None;
    }
    serde_json::from_slice(&result.stdout).ok()
}

fn delivered(dir: &Path, peer: &Peer) -> bool {
    let Some(receipt) = read(&dir.join("integration.json"), MAX_INPUT)
        .and_then(|bytes| serde_json::from_slice::<IntegrationReceipt>(&bytes).ok())
    else {
        return false;
    };
    peer.revision.as_deref() == Some(receipt.revision.as_str())
        && peer.issue.as_ref() == Some(&receipt.issue)
        && receipt
            .pull_request
            .is_none_or(|pr| matches!(pr.state, PullRequestState::Merged))
}

// Repair patches are cumulative. Only use a round with matching object IDs.
fn patch(
    dir: &Path,
    root: &Path,
    base: &Revision,
    tested: &Revision,
    cancel: &AtomicBool,
) -> Option<String> {
    #[derive(Deserialize)]
    struct Changes {
        base: Revision,
        tested: Revision,
    }
    for n in 1..=9 {
        let round = dir.join(format!("round-{n}"));
        let Some(bytes) = read(&round.join("changes.json"), MAX_INPUT) else {
            break;
        };
        if let Ok(changes) = serde_json::from_slice::<Changes>(&bytes)
            && changes.base == *base
            && changes.tested == *tested
            && let Some(bytes) = read(&round.join("changes.patch"), MAX_PATCH)
        {
            return String::from_utf8(bytes).ok();
        }
    }
    let mut command = git::command(root);
    command.env("GIT_NO_LAZY_FETCH", "1").args([
        "--no-replace-objects",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-color",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        base.as_str(),
        tested.as_str(),
        "--",
    ]);
    let result = supervisor::capture(command, Duration::from_secs(2), cancel).ok()?;
    if !result.status.success() {
        return None;
    }
    String::from_utf8(result.stdout).ok()
}

fn included(
    cache: &mut BTreeMap<(String, String), bool>,
    repo: &Path,
    tested: &Revision,
    base: &Revision,
    cancel: &AtomicBool,
) -> bool {
    let key = (tested.as_str().to_owned(), base.as_str().to_owned());
    if let Some(found) = cache.get(&key) {
        return *found;
    }
    if cache.len() >= 16 {
        return false;
    }
    let mut command = git::command(repo);
    command.env("GIT_NO_LAZY_FETCH", "1").args([
        "--no-replace-objects",
        "merge-base",
        "--is-ancestor",
        tested.as_str(),
        base.as_str(),
    ]);
    let found = supervisor::capture(command, Duration::from_millis(250), cancel)
        .is_ok_and(|result| result.status.success());
    cache.insert(key, found);
    found
}

pub struct Inspector<'a> {
    settings: &'a Settings,
    cancel: &'a AtomicBool,
    cache: BTreeMap<(String, String), Area>,
    remote: BTreeMap<(String, Option<PathBuf>), Option<Vec<Pull>>>,
    open: Vec<Work>,
    partial: bool,
    remaining: usize,
    ancestry: BTreeMap<(String, String), bool>,
    repositories: BTreeMap<PathBuf, PathBuf>,
}

impl<'a> Inspector<'a> {
    #[must_use]
    pub fn new(settings: &'a Settings, cancel: &'a AtomicBool) -> Self {
        Self {
            settings,
            cancel,
            cache: BTreeMap::new(),
            remote: BTreeMap::new(),
            open: Vec::new(),
            partial: false,
            remaining: 0,
            ancestry: BTreeMap::new(),
            repositories: BTreeMap::new(),
        }
    }

    /// Start a pass with fresh network state and retain immutable Git comparisons.
    pub fn begin(&mut self) {
        self.remote.clear();
        self.ancestry.clear();
        self.repositories.clear();
        self.remaining = 8;
    }

    fn load(&mut self, state: &Path, peer: Peer) -> Option<Work> {
        let id = peer.id;
        let dir = state.join(format!("artifacts/run-{}", id.get()));
        if peer.approved && delivered(&dir, &peer) {
            return None;
        }
        let root = peer
            .worktree
            .unwrap_or_else(|| state.join(format!("worktrees/run-{}", id.get())));
        let repo = self.repositories.get(&root).cloned().or_else(|| {
            let repo = common_directory(&root).ok()?;
            self.repositories.insert(root.clone(), repo.clone());
            Some(repo)
        });
        let project = peer.project.unwrap_or_default();
        let handoff = read(&dir.join("handoff.json"), MAX_INPUT)
            .and_then(|bytes| Handoff::decode(&bytes).ok());
        let Some(details) = handoff.as_ref().map(Handoff::details).filter(|details| {
            details.run_id == id.get() && Some(details.tested.as_str()) == peer.revision.as_deref()
        }) else {
            let paths = scope(&dir.join("plan.json"));
            let mut area = Area::files(paths.as_deref().unwrap_or_default());
            area.partial = true;
            return Some(Work {
                id,
                project,
                repo,
                area,
                diff: None,
                approved: peer.approved,
                planned_base: None,
            });
        };
        let key = (
            details.base.as_str().to_owned(),
            details.tested.as_str().to_owned(),
        );
        let area = if let Some(area) = self.cache.get(&key) {
            area.clone()
        } else if self.remaining == 0 {
            Area::reviewed(&details.changed_files, None)
        } else {
            self.remaining -= 1;
            let text = patch(&dir, &root, &details.base, &details.tested, self.cancel);
            let area = Area::reviewed(&details.changed_files, text.as_deref());
            if text.is_some() {
                if self.cache.len() >= 64 {
                    self.cache.pop_first();
                }
                self.cache.insert(key, area.clone());
            }
            area
        };
        Some(Work {
            id,
            project,
            repo,
            area,
            diff: Some((details.base.clone(), details.tested.clone())),
            approved: peer.approved,
            planned_base: None,
        })
    }

    /// Refresh open reviews and direct runs after workers finish. Compare real
    /// patches as well, since a new caller may have been absent from the task.
    ///
    /// # Errors
    /// Returns an error if queue state cannot be read or recorded.
    pub fn refresh(&mut self, store: &Store) -> anyhow::Result<()> {
        if self.settings.mode == Mode::Off {
            return Ok(());
        }
        let state = store.state_dir()?;
        let peers = store.peers(MAX_PEERS + 1)?;
        self.partial = peers.len() > MAX_PEERS as usize;
        self.open.clear();
        for peer in peers.into_iter().take(MAX_PEERS as usize) {
            if let Some(work) = self.load(state, peer) {
                self.open.push(work);
            }
        }
        for (index, work) in self.open.iter().enumerate() {
            if work.diff.is_none() {
                continue;
            }
            let mut report = Report::new(work, self.partial);
            for other in &self.open[index + 1..] {
                if other.diff.is_some() && self.related(work, other) {
                    report.compare(store, self.settings, work, other)?;
                }
            }
            if !report.comparisons.is_empty() {
                store.save_estimate(work.id, &report.json(work, Mode::Warn), false)?;
            }
        }
        Ok(())
    }

    fn related(&self, work: &Work, other: &Work) -> bool {
        work.id.get() != other.id.get()
            && (work.same_repository(other) || !self.settings.contracts.is_empty())
    }

    /// Check before dispatch, including workers spawned since the last refresh.
    ///
    /// # Errors
    /// Returns an error if the local estimate cannot be saved.
    pub fn check<'b>(
        &'b mut self,
        store: &Store,
        work: &Work,
        active: impl Iterator<Item = &'b Work>,
    ) -> anyhow::Result<(bool, Value)> {
        let mut report = Report::new(work, self.partial);
        let mut seen = BTreeSet::new();
        for other in active.chain(self.open.iter()) {
            if !self.related(work, other) || !seen.insert(other.id.get()) {
                continue;
            }
            // Policies without a delivery step can be integrated manually.
            // Check the queued base, never the detached review checkout's HEAD.
            if other.approved
                && work.same_repository(other)
                && let (Some(base), Some((_, tested)), Some(repo)) =
                    (&work.planned_base, &other.diff, &work.repo)
                && included(&mut self.ancestry, repo, tested, base, self.cancel)
            {
                continue;
            }
            report.compare(store, self.settings, work, other)?;
        }
        if let Some(remote) = self
            .settings
            .pull_requests
            .iter()
            .find(|r| r.workspace == work.project.0 && r.project == work.project.1)
        {
            let account = crate::spaces::Account::for_run(store, work.id)?;
            let pulls = self
                .remote
                .entry((
                    remote.repository.clone(),
                    account.folder().map(Path::to_owned),
                ))
                .or_insert_with(|| pulls(&account, &remote.repository, self.cancel));
            report.remote = Some("not checked");
            report.partial |= pulls.is_none();
            if let Some(pulls) = pulls {
                report.remote = Some("checked");
                report.partial |= pulls.len() > 20;
                for pr in pulls.iter().take(20) {
                    let paths: Vec<_> = pr.files.iter().map(|file| file.path.clone()).collect();
                    let mut area = Area::files(&paths);
                    area.partial |= paths.len() != pr.count;
                    let evidence = work.area.compare(&area);
                    let mut pair = serde_json::to_value(&evidence)?;
                    pair["pull_request"] = json!(pr.number);
                    report.add(&evidence, pair, false);
                }
            }
        }
        let hold = report.blocked
            && self.settings.mode == Mode::Hold
            && !store.hotfix_queue()?.contains(&work.id.get());
        let output = report.json(work, self.settings.mode);
        store.save_estimate(work.id, &output, hold)?;
        Ok((hold, output))
    }
}

impl Work {
    fn same_repository(&self, other: &Self) -> bool {
        match (&self.repo, &other.repo) {
            (Some(a), Some(b)) => a == b,
            _ => !self.project.0.is_empty() && self.project == other.project,
        }
    }
}

struct Report {
    kind: Kind,
    comparisons: Vec<Value>,
    blocked: bool,
    partial: bool,
    remote: Option<&'static str>,
}

impl Report {
    fn new(work: &Work, partial: bool) -> Self {
        Self {
            kind: Kind::Independent,
            comparisons: Vec::new(),
            blocked: false,
            partial: partial || work.area.partial,
            remote: None,
        }
    }

    fn compare(
        &mut self,
        store: &Store,
        settings: &Settings,
        work: &Work,
        other: &Work,
    ) -> anyhow::Result<()> {
        let evidence = settings.compare(
            (&work.project, &work.area),
            (&other.project, &other.area),
            work.same_repository(other),
        );
        let mut pair = serde_json::to_value(&evidence)?;
        pair["other_run"] = json!(other.id);
        let mut overridden = false;
        if let Some((base, revision)) = &other.diff {
            pair["base"] = json!(base);
            pair["revision"] = json!(revision);
            if evidence.kind != Kind::Independent
                && let Some(decision) =
                    store.exception(work.id, other.id, base.as_str(), revision.as_str())?
            {
                pair["override"] = json!(decision);
                overridden = true;
            }
        }
        self.add(&evidence, pair, overridden);
        Ok(())
    }

    fn add(&mut self, evidence: &super::Estimate, mut pair: Value, overridden: bool) {
        self.partial |= evidence.partial;
        if evidence.kind != Kind::Independent {
            if self.kind != Kind::SameContract {
                self.kind = evidence.kind;
            }
            self.blocked |= !overridden;
            pair["order"] = json!(if evidence.kind == Kind::SameContract {
                "Agree on the contract, integrate the compatible definition first, then run its callers."
            } else {
                "Integrate the other change first, then run this task."
            });
        }
        self.comparisons.push(pair);
    }

    fn json(&self, work: &Work, mode: Mode) -> Value {
        let mut output = json!({
            "run_id":work.id,
            "estimate":self.kind,
            "files":work.area.sample(),
            "comparisons":self.comparisons,
            "partial":self.partial,
            "mode":mode,
            "held":self.blocked && mode==Mode::Hold
        });
        if let Some(status) = self.remote {
            output["pull_requests"] = json!(status);
        }
        output
    }
}
