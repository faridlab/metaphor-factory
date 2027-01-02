use std::{fs, path::Path};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::{ChangeSets, Facts, Repository, tree};
use crate::{
    git,
    handoff::Revision,
    integration::{IntegrationReceipt, Mode, PullRequestState, moved::git_steps},
    run::RunId,
    safety,
};

/// A permit exists only during the verified step that owns the set lease.
pub struct Delivery<'a> {
    pub(crate) name: &'a str,
    pub(crate) run: RunId,
    pub(crate) base: &'a Revision,
    pub(crate) attempt: i64,
    pub(crate) revision: &'a Revision,
    pub(crate) reconcile: bool,
}

pub struct Outcome {
    pub report: Value,
    pub waiting: bool,
    pub error: Option<anyhow::Error>,
}

pub(super) struct Observation {
    pub merged: bool,
    pub commit: String,
}

pub(super) fn observe(
    store: &crate::store::Store,
    part: &Repository,
    facts: &Facts,
) -> Result<Observation> {
    // Fetch into a temporary repository. A read-only show must not update
    // even private references in the project or compete with delivery.
    let scratch = tempfile::tempdir()?;
    let run = RunId::new(facts.run)?;
    let account = crate::spaces::Account::for_run(store, run)?;
    let (root, tip) = if part.integration.mode == Mode::LocalBranch {
        (
            part.root.as_path(),
            git_steps::target(&part.root, &part.integration, run, &account)?,
        )
    } else {
        let root = scratch.path();
        let common = crate::worktree::common_directory(&part.root)?;
        let format = if facts.base.as_str().len() == 64 {
            "sha256"
        } else {
            "sha1"
        };
        git::output(
            root,
            &[
                "init",
                "--bare",
                "--template=",
                &format!("--object-format={format}"),
            ],
        )?;
        let objects = common.join("objects");
        let path = objects.to_str().context("invalid Git path")?;
        ensure!(!path.contains(['\r', '\n']), "invalid object path");
        fs::create_dir_all(root.join("objects/info"))?;
        fs::write(root.join("objects/info/alternates"), format!("{path}\n"))?;
        let tip = git_steps::remote_target(
            root,
            &part.integration,
            run,
            part.integration.destination(&part.root, &account)?,
            &account,
        )?;
        (root, tip)
    };
    let expected = tree(root, &facts.revision)?;
    ensure!(expected != tree(root, &facts.base)?, "empty change");
    if git_steps::ancestor(root, &facts.revision, &tip)? {
        return Ok(Observation {
            merged: true,
            commit: tip.as_str().to_owned(),
        });
    }
    let range = format!("{}..{}", facts.base.as_str(), tip.as_str());
    for line in git::text(
        root,
        &["log", "--first-parent", "--format=%H %T", &range, "--"],
    )?
    .lines()
    {
        if let Some((commit, hash)) = line.split_once(' ')
            && hash == expected
        {
            return Ok(Observation {
                merged: true,
                commit: commit.into(),
            });
        }
    }
    Ok(Observation {
        merged: false,
        commit: tip.as_str().to_owned(),
    })
}

#[derive(Default)]
pub(super) struct Step {
    pub state: String,
    pub published: bool,
    pub error: Option<String>,
    pub commit: Option<String>,
}

impl Step {
    fn status(&self, seen: &Observation) -> &'static str {
        if seen.merged {
            "merged"
        } else if self.published {
            "waiting_for_merge"
        } else {
            "not_merged"
        }
    }

    pub(super) fn waiting(&self) -> bool {
        self.published
            && self.error.is_none()
            && !matches!(self.state.as_str(), "started" | "merged")
    }
}

type Publish<'a> = dyn Fn(&Delivery<'_>, &Path) -> Result<IntegrationReceipt> + 'a;

impl ChangeSets<'_> {
    // The ordinary receipt is durable before tracker publication. A tracker
    // failure must not hide a published branch or cause another PR creation.
    fn receipt(&self, facts: &Facts) -> Result<bool> {
        let file = self
            .store
            .state_dir()?
            .join(format!("artifacts/run-{}/integration.json", facts.run));
        if !file.try_exists()? {
            return Ok(false);
        }
        let receipt: IntegrationReceipt = serde_json::from_slice(&fs::read(file)?)?;
        Ok(receipt.revision == facts.revision && !receipt.branch.is_empty())
    }

    pub(super) fn last(&self, name: &str, facts: &Facts) -> Result<Step> {
        let mut latest = self
            .store
            .connection
            .query_row(
                "SELECT state,published,error,target_commit FROM change_set_steps
            WHERE name=?1 AND project=?2 AND run_id=?3 AND revision=?4 ORDER BY id DESC LIMIT 1",
                params![name, facts.project, facts.run, facts.revision.as_str()],
                |r| {
                    Ok(Step {
                        state: r.get(0)?,
                        published: r.get(1)?,
                        error: r.get(2)?,
                        commit: r.get(3)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        if !latest.published && self.receipt(facts).unwrap_or(false) {
            latest.published = true;
        }
        Ok(latest)
    }

    /// # Errors
    /// Returns a report even on delivery failure unless the set itself cannot be read.
    pub fn integrate(&self, name: &str, publish: &Publish<'_>) -> Result<Outcome> {
        let _scope = safety::for_store(self.store)?;
        let lease = self.lock(name);
        let result = match &lease {
            Ok(_) => self.advance(name, publish),
            Err(error) => Err(anyhow::anyhow!("{error:#}")),
        };
        let mut report = self.report(name, true)?;
        let waiting = matches!(result, Ok(false));
        let mut error = result.err();
        if !waiting && error.is_none() && (report["merged"] != true || report["approved"] != true) {
            error = Some(anyhow::anyhow!(
                "approval or target changed or became unreadable after delivery"
            ));
        }
        if let Some(problem) = &error {
            report["error"] = Value::String(format!("{problem:#}"));
        }
        Ok(Outcome {
            report,
            waiting,
            error,
        })
    }

    fn advance(&self, name: &str, publish: &Publish<'_>) -> Result<bool> {
        crate::presence::check_requirement(self.settings)?;
        let state = self.load(name)?;
        let approved = self
            .verify(&state)
            .context(crate::history::Refused::Evidence(
                "invalid change set approval",
            ))?;
        for (part, facts) in state.plan.parts.iter().zip(state.reviews()?) {
            safety::check()?;
            let previous = self.last(name, &facts)?;
            let seen = observe(self.store, part, &facts);
            ensure!(
                self.verify(&self.load(name)?)? == approved,
                "approval changed during integration"
            );
            let before = match seen {
                Ok(value) => value,
                Err(error) => {
                    let row = self.start(name, &facts, previous.published)?;
                    self.finish(
                        row,
                        "unknown",
                        None,
                        previous.published,
                        previous.error.as_deref(),
                    )?;
                    return Err(error.context(format!("{} target unknown", part.project)));
                }
            };
            let pr = part.integration.mode == Mode::PullRequest;
            let finish_merge =
                before.merged && (previous.state != "merged" || previous.error.is_some());
            let complete =
                pr && finish_merge && (previous.published || previous.state == "started");
            if !before.merged && previous.state == "merged" {
                bail!(
                    "the target of {} no longer contains the merged change. Inspect the target before continuing",
                    part.project
                );
            }
            if (before.merged && !complete) || (!before.merged && previous.waiting()) {
                if finish_merge {
                    self.recover_contracts(part, &facts).with_context(|| {
                        format!(
                            "Cannot record contract checks for {}. Resolve the error and repeat changeset integrate {name}",
                            part.project
                        )
                    })?;
                }
                let status = previous.status(&before);
                if previous.state != status
                    || previous.commit.as_ref() != Some(&before.commit)
                    || previous.error.is_some()
                {
                    let row = self.start(name, &facts, previous.published)?;
                    self.finish(row, status, Some(&before.commit), previous.published, None)?;
                }
                if !before.merged {
                    return Ok(false);
                }
                continue;
            }
            let row = self.start(name, &facts, previous.published)?;
            if !before.merged && before.commit != facts.base.as_str() && !previous.published {
                let reason = moved(&part.project);
                self.finish(
                    row,
                    "not_merged",
                    Some(&before.commit),
                    false,
                    Some(&reason),
                )?;
                bail!("{reason}");
            }
            let reconcile = complete || (pr && previous.published);
            if !self.deliver_step(row, name, part, &facts, reconcile, publish)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // A push can succeed before the receipt or the contract check is durable.
    fn recover_contracts(&self, part: &Repository, facts: &Facts) -> Result<()> {
        if let Some(check) = crate::spaces::contracts::prepare(
            self.store,
            RunId::new(facts.run)?,
            facts.attempt,
            &part.root,
            &facts.revision,
        )? {
            check.record(self.store, "target")?;
        }
        Ok(())
    }

    fn deliver_step(
        &self,
        row: i64,
        name: &str,
        part: &Repository,
        facts: &Facts,
        reconcile: bool,
        publish: &Publish<'_>,
    ) -> Result<bool> {
        let pr = part.integration.mode == Mode::PullRequest;
        let permit = Delivery {
            name,
            run: RunId::new(facts.run)?,
            base: &facts.base,
            revision: &facts.revision,
            attempt: facts.attempt,
            reconcile,
        };
        let result = publish(&permit, &part.policy);
        let after = observe(self.store, part, facts);
        let published = result.is_ok() || self.receipt(facts).unwrap_or(false);
        let mut problem = result.as_ref().err().map(|e| format!("{e:#}"));
        let Ok(after) = after else {
            let message = problem
                .as_deref()
                .unwrap_or("cannot read the target after delivery");
            self.finish(row, "unknown", None, published, problem.as_deref())?;
            bail!("{} target unknown: {message}", part.project);
        };
        if pr
            && after.merged
            && let Ok(receipt) = &result
            && !receipt
                .pull_request
                .as_ref()
                .is_some_and(|item| matches!(item.state, PullRequestState::Merged))
        {
            problem = Some("target merged but pull request completion is unconfirmed".into());
        }
        if !after.merged && !published && after.commit != facts.base.as_str() {
            problem = Some(moved(&part.project));
        }
        let status = Step {
            published,
            ..Step::default()
        }
        .status(&after);
        self.finish(
            row,
            status,
            Some(&after.commit),
            published,
            problem.as_deref(),
        )?;
        if let Some(message) = problem {
            bail!("{}: {message}", part.project);
        }
        Ok(after.merged)
    }

    fn start(&self, name: &str, facts: &Facts, published: bool) -> Result<i64> {
        Ok(self.store.connection.query_row(
            "INSERT INTO change_set_steps(name,project,run_id,revision,published)
            VALUES(?1,?2,?3,?4,?5) RETURNING id",
            params![
                name,
                facts.project,
                facts.run,
                facts.revision.as_str(),
                published
            ],
            |r| r.get(0),
        )?)
    }

    fn finish(
        &self,
        row: i64,
        status: &str,
        commit: Option<&str>,
        published: bool,
        error: Option<&str>,
    ) -> Result<()> {
        self.store.connection.execute("UPDATE change_set_steps SET state=?2,target_commit=?3,published=?4,error=?5,finished_at=unixepoch() WHERE id=?1",
            params![row,status,commit,published,error])?;
        Ok(())
    }
}

pub(super) fn moved(name: &str) -> String {
    format!(
        "the target of {name} moved after the set was tested; start a new run for {name} from the current target, attach it, test and approve again"
    )
}

impl Delivery<'_> {
    #[must_use]
    pub fn id(&self) -> RunId {
        self.run
    }

    pub(crate) fn check_tip(&self, root: &Path, tip: &Revision) -> Result<()> {
        ensure!(
            self.reconcile || tip == self.base || git_steps::ancestor(root, self.revision, tip)?,
            "target moved after the set was tested. Start a new run"
        );
        Ok(())
    }
}

// Git compares the advertised old object ID at receive time, but a plain
// push can still fast-forward a target that was rewound before advertisement.
// Check that advertisement without enabling any form of forced update.
pub(crate) fn expected_tip(tip: &Revision) -> Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    let hooks = tempfile::tempdir()?;
    let hook = hooks.path().join("pre-push");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\nread -r local_ref local_id remote_ref old || exit 1\ntest \"$old\" = '{}'\n",
            tip.as_str()
        ),
    )?;
    fs::set_permissions(hook, fs::Permissions::from_mode(0o700))?;
    Ok(hooks)
}
