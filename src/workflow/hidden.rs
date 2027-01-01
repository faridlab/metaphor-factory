//! Owner-written examples. Only criterion IDs and verdicts enter provider feedback.
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Inputs, ReviewPolicy, Round, WorkflowError, review_copy::ReviewCopy};
use crate::{
    gates::{
        Gate, GateError, GateFailure, GateRecord, HiddenEvidence, ScenarioResult, verify_revision,
    },
    git,
    handoff::Revision,
};

pub(super) const NAME: &str = "hidden";
pub(super) const PLAN: &str = "Check hidden scenarios in disposable copies. Ordinary Codex read-only and workspace-write can read host files and are refused. Factory probes factory-read-only and factory-workspace-write before use. Claude uses tools-disabled or filtered-read-only on the review copy. Trusted local programs can disclose input outside the copy.";
const LIMIT: u64 = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    id: String,
    criterion: String,
    version: u32,
    program: String,
    stdin: String,
    exit_code: u8,
    stdout: String,
}

impl Scenario {
    fn valid(&self) -> bool {
        let path = Path::new(&self.program);
        let relative = path.strip_prefix(".").unwrap_or(path);
        crate::model_policy::valid_id(&self.id)
            && self.version > 0
            && self.criterion.strip_prefix("ac-").is_some_and(|hash| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            })
            && self.stdin.len() <= 65536
            && self.stdout.len() <= 65536
            && self.program.len() <= 4096
            && !self.program.ends_with('/')
            && self
                .program
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b))
            && path.file_name().is_some()
            && !matches!(
                path.file_name().and_then(std::ffi::OsStr::to_str),
                Some("sh" | "bash" | "dash" | "zsh" | "ksh" | "fish")
            )
            && relative
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    }

    fn marker(&self, file: &Path) -> PathBuf {
        file.with_added_extension(format!("{}.{}.visible", self.id, self.version))
    }
}

fn read(file: &Path) -> Result<(Document, String), WorkflowError> {
    let metadata = file.symlink_metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > LIMIT {
        return Err(WorkflowError::HiddenPolicy);
    }
    let mut bytes = Vec::new();
    File::open(file)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    // A serde error can quote a private value.
    let doc: Document = serde_json::from_slice(&bytes).map_err(|_| WorkflowError::HiddenPolicy)?;
    let mut ids = BTreeSet::new();
    if bytes.len() > 1024 * 1024
        || doc.version != 1
        || !(1..=32).contains(&doc.scenarios.len())
        || doc
            .scenarios
            .iter()
            .any(|s| !s.valid() || !ids.insert(&s.id))
    {
        return Err(WorkflowError::HiddenPolicy);
    }
    Ok((doc, super::digest(&bytes)))
}

/// Record disclosure next to the owner's file. A replacement must use a new version.
///
/// # Errors
/// Returns an error for an invalid document, unknown pair or unwritable marker.
pub fn mark_visible(file: &Path, id: &str, version: u32) -> Result<(), WorkflowError> {
    let file = file.canonicalize()?;
    let (document, _) = read(&file)?;
    let scenario = document
        .scenarios
        .iter()
        .find(|s| s.id == id && s.version == version)
        .ok_or(WorkflowError::HiddenPolicy)?;
    let mut marker = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(scenario.marker(&file))?;
    writeln!(
        marker,
        "{}",
        json!({"id":id,"version":version,"criterion":scenario.criterion})
    )?;
    Ok(())
}

pub(super) struct Suite {
    pub(super) file: PathBuf,
    pub(super) digest: String,
    document: Document,
}

impl Suite {
    pub(super) fn bind(
        path: &Path,
        source: &Path,
        policy: &Path,
        review: &ReviewPolicy,
    ) -> Result<Self, WorkflowError> {
        let source = source.canonicalize()?;
        let file = path.canonicalize()?;
        if !path.is_absolute()
            || file.starts_with(&source)
            || policy.starts_with(&source)
            || file == policy
        {
            return Err(WorkflowError::HiddenPolicy);
        }
        let (document, digest) = read(&file)?;
        let linked: BTreeSet<_> = review
            .criterion_gates
            .iter()
            .filter(|(_, gates)| gates.iter().any(|name| name == NAME))
            .map(|(id, _)| id.as_str())
            .collect();
        if linked
            != document
                .scenarios
                .iter()
                .map(|s| s.criterion.as_str())
                .collect::<BTreeSet<_>>()
        {
            return Err(WorkflowError::CriterionLink);
        }
        let suite = Self {
            file,
            digest,
            document,
        };
        suite.check_visible()?;
        Ok(suite)
    }

    fn check_visible(&self) -> Result<(), WorkflowError> {
        for scenario in &self.document.scenarios {
            if scenario.marker(&self.file).try_exists()? {
                return Err(WorkflowError::VisibleScenario);
            }
        }
        Ok(())
    }

    pub(super) fn validate(&self, input: &Inputs<'_>) -> Result<(), WorkflowError> {
        let source = input.source.canonicalize()?;
        let state = input.state_dir.canonicalize()?;
        let policy = input
            .policy
            .origin
            .as_ref()
            .ok_or(WorkflowError::HiddenPolicy)?;
        for path in [&self.file, policy] {
            if path.canonicalize()? != *path || path.starts_with(&source) {
                return Err(WorkflowError::HiddenPolicy);
            }
            for dir in ["artifacts", "worktrees"] {
                let root = state.join(dir);
                if root.try_exists()? && path.starts_with(root.canonicalize()?) {
                    return Err(WorkflowError::HiddenPolicy);
                }
            }
        }
        if let Some(settings) = input.policy.decisions() {
            for source in settings.bound.values() {
                if self.file.starts_with(source.root.canonicalize()?) {
                    return Err(WorkflowError::HiddenPolicy);
                }
            }
        }
        if input
            .policy
            .document
            .hidden_scenarios
            .as_ref()
            .ok_or(WorkflowError::HiddenPolicy)?
            .canonicalize()?
            != self.file
            || read(&self.file)?.1 != self.digest
        {
            return Err(WorkflowError::HiddenPolicy);
        }
        self.check_visible()?;
        for scenario in &self.document.scenarios {
            if input.worker.is_some() {
                Gate::scenario(&scenario.program)
                    .verify_worker()
                    .map_err(|_| WorkflowError::HiddenPolicy)?;
            } else if Path::new(&scenario.program).is_absolute() {
                let program = fs::canonicalize(&scenario.program)?;
                if !program.is_file() || program.starts_with(&source) || program.starts_with(&state)
                {
                    return Err(WorkflowError::HiddenPolicy);
                }
            }
        }
        Ok(())
    }

    pub(super) fn verify(
        &self,
        round: &Round<'_>,
        tested: &Revision,
        artifact: &Path,
    ) -> Result<GateRecord, WorkflowError> {
        let input = round.input;
        self.validate(input)?;
        verify_revision(round.checkout.path(), tested)?;
        round.store.gate_event(input.run, "gate_started", NAME)?;
        let result =
            input
                .policy
                .resource_limits
                .run(round.store, input.run, &[], round.cancel, || {
                    self.execute(round, tested)
                });
        let finished = round.store.gate_event(input.run, "gate_finished", NAME);
        let mut record = result?;
        finished?;
        if !record.cancelled() {
            verify_revision(round.checkout.path(), tested)?;
            self.check_visible()?;
        }
        record.bind_policy(&input.policy.digest);
        record.persist(artifact)?;
        if record.cancelled() {
            return Err(WorkflowError::Cancelled);
        }
        if !record.redacted_log().is_empty() {
            crate::safety::gate_failure(NAME, None, record.redacted_log());
        }
        Ok(record)
    }

    fn execute(&self, round: &Round<'_>, tested: &Revision) -> Result<GateRecord, WorkflowError> {
        let input = round.input;
        let directory = self.file.parent().ok_or(WorkflowError::HiddenPolicy)?;
        let mut file = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o600))
            .prefix("hidden-")
            .suffix(".jsonl")
            .tempfile_in(directory)?;
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let clock = Instant::now();
        let mut scenarios = Vec::new();
        let mut failure = None;
        let mut log = String::new();
        for scenario in &self.document.scenarios {
            round.check_owner()?;
            let result = scenario.run(round, tested)?;
            let passed = result.failure.is_none()
                && result.code == Some(i32::from(scenario.exit_code))
                && result.stdout.complete() == scenario.stdout.as_bytes();
            scenarios.push(ScenarioResult {
                criterion: scenario.criterion.clone(),
                version: scenario.version,
                passed,
            });
            writeln!(
                file,
                "{}",
                json!({
                    "run":input.run.get(),"revision":tested,"scenario":scenario,
                    "exit_code":result.code,"stdout":bytes(result.stdout.complete()),"stderr":bytes(result.stderr.complete()),
                    "failure":result.failure,"passed":passed
                })
            )?;
            if !passed {
                failure = result.failure.or(Some(GateFailure::Hidden));
                log = format!("{}: a hidden scenario failed", scenario.criterion);
                break;
            }
        }
        let millis = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        let mut record = GateRecord::built_in(
            NAME,
            tested,
            input.environment,
            millis(started),
            millis(clock.elapsed()),
            failure,
            log,
        );
        if let Some(worker) = input.worker {
            record.image_digest = Some(worker.image_digest().to_owned());
            record.limits = Some(worker.limits());
        }
        let (_, details) = file.keep().map_err(|err| err.error)?;
        record.hidden = Some(HiddenEvidence { scenarios, details });
        Ok(record)
    }
}

fn bytes(data: &[u8]) -> serde_json::Value {
    std::str::from_utf8(data).map_or_else(|_| json!(data), |text| json!(text))
}

impl Scenario {
    fn run(
        &self,
        round: &Round<'_>,
        tested: &Revision,
    ) -> Result<crate::gates::PrivateResult, WorkflowError> {
        // Both verified host profiles deny /tmp. Keep the copy away from
        // the private results and from the provider's worktree.
        let copy = tempfile::Builder::new()
            .prefix("check-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(Path::new("/tmp").canonicalize()?)?;
        let root = copy.path();
        populate(round.checkout.path(), tested, root, round.cancel)?;
        // The gate mount requires a regular, read-only .git file. Never point
        // back into the real repository or give the program its object store.
        File::create_new(root.join(".git"))?;
        let program = if Path::new(&self.program).is_absolute() || self.program.starts_with("./") {
            self.program.clone()
        } else {
            format!("./{}", self.program)
        };
        let result = Gate::scenario(&program).run_private(
            root,
            &self.stdin,
            round.input.worker,
            Duration::from_secs(round.input.policy.document.timeout_seconds),
            round.cancel,
        );
        copy.close()?;
        Ok(result?)
    }
}

// Stream the tested blobs directly, bypassing checkout filters, ignored build
// products and Git links. Refuse trees that cannot be reproduced as regular files.
pub(crate) fn populate(
    source: &Path,
    tested: &Revision,
    root: &Path,
    cancel: &AtomicBool,
) -> Result<(), WorkflowError> {
    let tree = git::text(
        source,
        &["--no-replace-objects", "ls-tree", "-rz", tested.as_str()],
    )
    .map_err(GateError::from)?;
    let mut blobs = Vec::new();
    let mut executable = BTreeSet::new();
    for entry in tree.split_terminator('\0') {
        let (meta, name) = entry.split_once('\t').ok_or(WorkflowError::HiddenPolicy)?;
        let path = Path::new(name);
        let (mode, oid) = meta
            .split_once(" blob ")
            .ok_or(WorkflowError::HiddenPolicy)?;
        if !matches!(mode, "100755" | "100644")
            || !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(WorkflowError::HiddenPolicy);
        }
        if mode == "100755" {
            executable.insert(path);
        }
        blobs.push((path, oid));
    }
    ReviewCopy::stream_blobs(source, root, &blobs, cancel, |reader, path, _, size| {
        let target = root.join(path);
        fs::create_dir_all(target.parent().ok_or(WorkflowError::HiddenPolicy)?)?;
        let mut file = File::create_new(target)?;
        if std::io::copy(&mut reader.take(size), &mut file)? != size {
            return Err(WorkflowError::HiddenPolicy);
        }
        if executable.contains(path) {
            file.set_permissions(Permissions::from_mode(0o700))?;
        }
        Ok(())
    })
}
