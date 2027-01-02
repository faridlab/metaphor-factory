//! Offline release preparation. All evidence lives outside the checkout.
use std::collections::BTreeMap;
use std::io::{BufRead, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Batch, Job, LocalLease, Operator, Repository, Revision, Store, checks, digest, extensions, fs,
    git, model_policy, private_dir, risks, safety, save, timed,
};
use crate::{history::Refused, secret_scan::Scanner};

pub(crate) mod approved;
mod changes;
mod components;
mod database;
mod package;
pub(crate) use changes::semver;
pub use database::words as database_words;
pub(crate) use package::{executable, reject_shell};
mod record;
mod recorded;
mod signing;
#[cfg(test)]
pub(super) mod tests;

#[derive(clap::Subcommand)]
pub enum Action {
    /// Pin the local branch tip or an approved hotfix and prepare a package without publishing.
    Prepare {
        repository: String,
        #[arg(long)]
        hotfix: Option<i64>,
        #[arg(long, requires = "reason")]
        version: Option<String>,
        #[arg(long, requires = "version")]
        reason: Option<String>,
    },
    /// Inspect the latest prepared record and recheck its evidence.
    Show { repository: String },
    /// Confirm a record digest at an operator terminal.
    Approve {
        repository: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        operator: String,
    },
    /// Compare published files and the local tag with an approved release.
    Verify {
        repository: String,
        #[arg(long)]
        folder: Option<PathBuf>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    checks: Repository,
    rule: String,
    pub(crate) tag_pattern: String,
    pub(crate) version_file: String,
    pub(crate) json_pointer: Option<String>,
    pub(crate) toml_key: Option<String>,
    issues: PathBuf,
    previous: PathBuf,
    artifacts: Vec<String>,
    tools: BTreeMap<String, Vec<String>>,
    build: Vec<String>,
    version_command: Vec<String>,
    install: Vec<String>,
    upgrade: Vec<String>,
    verify: Option<Vec<String>>,
    #[serde(default)]
    forbidden_words: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Selection {
    commit: Revision,
    version: Option<String>,
    reason: Option<String>,
    digest: Option<String>,
}

impl Action {
    fn name(&self) -> &str {
        match self {
            Self::Prepare { repository, .. }
            | Self::Show { repository }
            | Self::Approve { repository, .. }
            | Self::Verify { repository, .. } => repository,
        }
    }

    fn check_hotfix(&self, store: &Store, job: &Job<'_>, view: &Value) -> Result<()> {
        if !matches!(self, Self::Show { .. }) {
            crate::hotfix::containment::full_check(
                store,
                job.name,
                &job.source,
                &job.revision,
                view,
            )?;
        }
        Ok(())
    }

    fn pin(
        &self,
        store: &Store,
        job: &mut Job<'_>,
        selection: &mut Selection,
    ) -> Result<Option<i64>> {
        let mut hotfix = None;
        if let Self::Prepare {
            hotfix: Some(id), ..
        } = self
        {
            job.revision = crate::hotfix::containment::select(
                store,
                *id,
                job.name,
                &job.source,
                job.batch.operator.approval,
            )?;
            selection.commit.clone_from(&job.revision);
            hotfix = Some(*id);
        }
        if !matches!(self, Self::Show { .. }) {
            crate::hotfix::containment::require(store, job.name, &job.source, &job.revision)?;
        }
        Ok(hotfix)
    }

    fn select(&self, job: &mut Job<'_>, latest: &Path) -> Result<Selection> {
        let selection = if let Self::Prepare {
            version, reason, ..
        } = self
        {
            Selection {
                commit: job.revision.clone(),
                version: version.clone(),
                reason: reason.clone(),
                digest: None,
            }
        } else {
            let saved: Selection = serde_json::from_value(read(latest)?)?;
            ensure!(
                saved.digest.is_some(),
                Refused::Evidence("missing prepared digest")
            );
            job.revision.clone_from(&saved.commit);
            saved
        };
        Ok(selection)
    }

    /// Run a release action for an operator-configured repository.
    ///
    /// # Errors
    /// Refuses unattended approval, unsafe inputs or stale evidence.
    pub fn execute(
        &self,
        repositories: &BTreeMap<String, Settings>,
        operator: &Operator<'_>,
    ) -> Result<Value> {
        if matches!(self, Self::Approve { .. }) {
            crate::presence::check_requirement(operator.approval)?;
            safety::require_operator()?;
        }
        let settings = repositories
            .get(self.name())
            .context("configure this repository in releases first")?;
        settings.process(self, operator, |expected| {
            eprintln!("Type the release digest to approve {expected}");
            let mut answer = String::new();
            std::io::BufReader::new(std::io::stdin().lock().take(128)).read_line(&mut answer)?;
            ensure!(
                answer.trim_end() == expected,
                Refused::Confirmation("approval was not confirmed")
            );
            Ok(())
        })
    }
}

fn operator_input(job: &Job<'_>, path: &Path) -> Result<Vec<u8>> {
    input_bytes(&job.batch.parent.join(path))
}

fn input_bytes(file: &Path) -> Result<Vec<u8>> {
    ensure!(
        extensions::operator_file(file) && file.metadata()?.len() <= 16 * 1024 * 1024,
        "expected small operator input outside Git"
    );
    Ok(fs::read(file)?)
}

fn read(path: &Path) -> Result<Value> {
    ensure!(
        extensions::operator_file(path),
        Refused::Evidence("missing or unsafe release receipt")
    );
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn state(operator: &Operator<'_>, name: &str) -> Result<PathBuf> {
    ensure!(
        extensions::operator_file(operator.config) && model_policy::valid_id(name),
        "unsafe release configuration"
    );
    let ancestor = operator
        .state
        .ancestors()
        .find(|p| p.exists())
        .context("missing state parent")?;
    ensure!(
        extensions::outside_git(ancestor)
            && !operator
                .state
                .components()
                .any(|p| p == Component::ParentDir),
        "release state must be outside Git"
    );
    let base = operator.state.join("releases");
    private_dir(&base)?;
    let root = base.join(name);
    private_dir(&root)?;
    let meta = root.metadata()?;
    ensure!(
        meta.mode().trailing_zeros() >= 6 && meta.uid() == nix::unistd::geteuid().as_raw(),
        "expected private release state"
    );
    Ok(root.canonicalize()?)
}

impl Settings {
    fn scan(&self, text: &str) -> Result<()> {
        Scanner::default().check("release text", text)?;
        let lower = text.to_lowercase();
        ensure!(
            !self
                .forbidden_words
                .iter()
                .any(|word| lower.contains(&word.to_lowercase())),
            "forbidden release wording"
        );
        Ok(())
    }

    fn process(
        &self,
        action: &Action,
        operator: &Operator<'_>,
        confirm: impl FnOnce(&str) -> Result<()>,
    ) -> Result<Value> {
        self.with_selection(action, operator, false, confirm, |job, latest| {
            action.select(job, latest)
        })
    }

    fn with_selection(
        &self,
        action: &Action,
        operator: &Operator<'_>,
        compare_migrations: bool,
        confirm: impl FnOnce(&str) -> Result<()>,
        select: impl FnOnce(&mut Job<'_>, &Path) -> Result<Selection>,
    ) -> Result<Value> {
        let name = action.name();
        let root = state(operator, name)?;
        let _lease = LocalLease::open(&root.join("release.lock"))?;
        let latest = root.join("latest.json");
        let batch = Batch {
            operator,
            parent: operator
                .config
                .parent()
                .context("missing configuration parent")?,
            root: root.clone(),
            week: 0,
            deadline: Instant::now() + Duration::from_secs(self.checks.seconds.into()),
            action: super::Action::Plan,
            store: None,
        };
        let mut job = batch.prepare(name, &self.checks)?;
        let mut selection = select(&mut job, &latest)?;
        let store = Store::open_for_write(&operator.state.join("factory.sqlite3"))?;
        let _scope = safety::for_store(&store)?;
        ensure!(
            git::text(&job.source, &["for-each-ref", "--count=1", "refs/replace"])?.is_empty(),
            "release requires original Git objects"
        );
        let hotfix = action.pin(&store, &mut job, &mut selection)?;
        let version = self.version(&job)?;
        let tag = self.tag(&job, &version)?;
        if matches!(action, Action::Prepare { .. })
            || (operator.approval.is_none() && matches!(action, Action::Approve { .. }))
        {
            absent(&job, &tag)?;
        }
        if let Action::Approve {
            digest: expected, ..
        } = action
        {
            ensure!(
                selection.digest.as_ref() == Some(expected)
                    && expected.len() == 64
                    && expected.bytes().all(|b| b.is_ascii_hexdigit()),
                Refused::Evidence("wrong release digest")
            );
            if operator.approval.is_none() {
                confirm(expected)?;
            }
        }
        let mut plan = self.changes(&job, &store, &tag)?;
        if plan["decisions"] != json!([]) {
            ensure!(
                selection.digest.is_none(),
                Refused::Evidence("release issue links changed")
            );
            return Ok(json!({"state":"needs a decision","changes":plan}));
        }
        if let Some(reason) = &selection.reason {
            self.scan(reason)?;
            ensure!(
                !reason.trim().is_empty() && selection.version.as_ref() == Some(&version),
                "override must match committed version and have a reason"
            );
        } else if plan["proposed"] != version {
            ensure!(
                selection.digest.is_none(),
                Refused::Evidence("release proposal changed")
            );
            return Ok(json!({"state":"needs a decision","committed":version,"changes":plan}));
        }
        self.complete_plan(&job, &selection, &version, &tag, &mut plan)?;
        job.history = root.join(digest(&serde_json::to_vec(&plan)?));
        let preparing = selection.digest.is_none();
        if preparing {
            private_dir(&job.history)?;
            self.prepare(&mut job, &store, &plan)?;
        }
        let mut view = self
            .review(&job, &plan)
            .context("release inputs or evidence changed")?;
        action.check_hotfix(&store, &job, &view)?;
        selection.check_digest(&job, &tag, &latest, &view)?;
        if let Some(id) = hotfix {
            crate::hotfix::containment::prepared(&store, id, &view)?;
        }
        let confirmed = self.confirmation(&job, &store, action, &view, &plan)?;
        crate::history::release(&store, action, || {
            self.decision(&job, &store, action, &tag, &mut view, confirmed.as_ref())?;
            if compare_migrations && let Some(fact) = self.migration_fact(&job, &view["record"]) {
                view["migrations"] = fact;
            }
            Ok(view)
        })
    }

    fn complete_plan(
        &self,
        job: &Job<'_>,
        selection: &Selection,
        version: &str,
        tag: &str,
        plan: &mut Value,
    ) -> Result<()> {
        plan["reason"] = json!(selection.reason);
        plan["version"] = json!(version);
        plan["tag"] = json!(tag);
        plan["commit"] = json!(job.revision);
        plan["source"] = json!(job.source);
        plan["policy"] = json!(job.policy.digest);
        plan["inputs"] = self.binding(job)?;
        plan["components"] = components::inventory(job)?;
        self.scan(&plan["components"].to_string())?;
        Ok(())
    }

    fn binding(&self, job: &Job<'_>) -> Result<Value> {
        let policy = &job.policy;
        let operator = job.batch.operator;
        ensure!(
            digest(&operator_input(job, &job.repo.policy)?) == policy.digest,
            Refused::Evidence("release policy changed")
        );
        Ok(json!({"configuration":digest(&fs::read(operator.config)?),
            "settings":digest(&serde_json::to_vec(self)?),"workflow":policy.flow.sha256,
            "scenarios":policy.scenario_digest(),"morse":policy.document.morse_fingerprint()?,
            "programs":self.commands(job)?}))
    }

    fn instructions(&self, job: &Job<'_>, tag: &str, view: &mut Value) -> Result<()> {
        view["commands_directory"] = json!(job.source);
        let mut publish = json!([
            "gh",
            "release",
            "create",
            tag,
            "--verify-tag",
            "--notes-file",
            job.history.join("notes.md")
        ]);
        for name in &self.artifacts {
            publish
                .as_array_mut()
                .context("invalid command")?
                .push(json!(job.history.join("files").join(name)));
        }
        view["commands"] = json!([
            ["git", "-C", job.source, "tag", tag, job.revision],
            [
                "git",
                "-C",
                job.source,
                "push",
                "origin",
                format!("refs/tags/{tag}")
            ],
            publish
        ]);
        Ok(())
    }

    fn decision(
        &self,
        job: &Job<'_>,
        store: &Store,
        action: &Action,
        tag: &str,
        view: &mut Value,
        confirmed: Option<&Value>,
    ) -> Result<()> {
        let path = job.history.join("approval.json");
        if let Action::Approve { operator, .. } = action {
            safety::check()?;
            let owner = store.approval_operator(operator)?;
            absent(job, tag)?;
            if let Some(saved) = confirmed {
                save(&path, saved)?;
                fs::File::open(&job.history)?.sync_all()?;
            } else if !path.try_exists()? {
                save(
                    &path,
                    &json!({"operator":owner,"digest":view["digest"],"at":SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs()}),
                )?;
            }
        }
        if !path.try_exists()? {
            ensure!(
                !matches!(action, Action::Verify { .. }),
                Refused::Evidence("approval required")
            );
            return Ok(());
        }
        view["approval"] = read(&path)?;
        if !self.verified_approval(job, store, action, view)? {
            return Ok(());
        }
        if let Action::Verify { folder, .. } = action {
            let target = git::text(
                &job.source,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/tags/{tag}^{{commit}}"),
                ],
            )?;
            ensure!(
                target.trim() == job.revision.as_str(),
                Refused::Evidence("published tag mismatch")
            );
            let files = timed(job.deadline, |cancel| {
                package::Runner {
                    settings: self,
                    programs: &view["record"]["inputs"]["programs"],
                    job,
                    cancel,
                }
                .downloaded(folder.as_deref())
            })?;
            ensure!(
                files == view["record"]["build"]["files"],
                Refused::Evidence("published files differ")
            );
            view["verified"] = json!(true);
        } else if !tag_exists(job, tag)? {
            self.instructions(job, tag, view)?;
        }
        Ok(())
    }
}

fn tag_exists(job: &Job<'_>, tag: &str) -> Result<bool> {
    let reference = format!("refs/tags/{tag}");
    Ok(git::text(
        &job.source,
        &["for-each-ref", "--format=%(refname)", &reference],
    )?
    .lines()
    .any(|s| s == reference))
}

fn absent(job: &Job<'_>, tag: &str) -> Result<()> {
    ensure!(
        !tag_exists(job, tag)?,
        Refused::Evidence("release tag already exists")
    );
    Ok(())
}

impl Selection {
    fn check_digest(
        &mut self,
        job: &Job<'_>,
        tag: &str,
        latest: &Path,
        view: &Value,
    ) -> Result<()> {
        if self.digest.is_none() {
            absent(job, tag)?;
            self.digest = Some(
                view["digest"]
                    .as_str()
                    .context("missing record digest")?
                    .to_owned(),
            );
            save(latest, self)?;
        } else {
            ensure!(
                self.digest.as_deref() == view["digest"].as_str(),
                Refused::Evidence("prepared record changed")
            );
        }
        Ok(())
    }
}

impl Settings {
    pub(crate) fn branch(&self) -> &str {
        &self.checks.branch
    }
    #[must_use]
    pub fn checkout(&self) -> &Path {
        &self.checks.checkout
    }
}
