use std::{fs, io::Seek, os::unix::fs::DirBuilderExt, path::Path};

use anyhow::{Context, Result, bail, ensure};

use super::{ApprovedRun, IntegrationPolicy, Mode, Revision, RunId};
use crate::{
    git, safety,
    store::{LocalLease, StoreError},
    worktree,
};

pub(super) fn lock(repository: &Path) -> Result<LocalLease> {
    let key = worktree::common_directory(repository)?;
    match LocalLease::open(&key.join("metaphor-factory-integration.lock")) {
        Err(StoreError::Lock(_)) => bail!("another integration for this repository is running"),
        result => Ok(result?),
    }
}

fn resolve(root: &Path, reference: &str) -> Result<Revision> {
    Ok(git::text(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )?
    .trim()
    .to_owned()
    .try_into()?)
}

fn remote(
    account: &crate::spaces::Account,
    root: &Path,
    url: &str,
    reference: &str,
) -> Result<Revision> {
    let listing = account.remote_text(root, url, &["ls-remote", "--refs", "--", url, reference])?;
    let (hash, name) = listing
        .trim_end()
        .split_once('\t')
        .context("target branch is missing")?;
    ensure!(name == reference, "unexpected target branch");
    Ok(hash.to_owned().try_into()?)
}

pub(crate) fn target(
    root: &Path,
    policy: &IntegrationPolicy,
    run: RunId,
    account: &crate::spaces::Account,
) -> Result<Revision> {
    let reference = format!("refs/heads/{}", policy.target);
    if policy.mode == Mode::LocalBranch {
        return resolve(root, &reference).context("local target branch is missing");
    }
    remote_target(
        root,
        policy,
        run,
        policy.destination(root, account)?,
        account,
    )
}

pub(crate) fn remote_target(
    root: &Path,
    policy: &IntegrationPolicy,
    run: RunId,
    url: &str,
    account: &crate::spaces::Account,
) -> Result<Revision> {
    let reference = format!("refs/heads/{}", policy.target);
    let tip = remote(account, root, url, &reference)?;
    let private = format!("refs/factory/recheck/run-{}", run.get());
    // A previous fetch may have stopped here before the target was rewritten.
    git::output(root, &["update-ref", "--no-deref", "-d", &private])?;
    account.remote_text(
        root,
        url,
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--",
            url,
            &format!("{reference}:{private}"),
        ],
    )?;
    // All remaining steps use the commit ID. Delete only the ref we just read.
    let fetched = resolve(root, &private)?;
    git::output(
        root,
        &["update-ref", "--no-deref", "-d", &private, fetched.as_str()],
    )?;
    ensure!(
        fetched == tip,
        "the target moved again; repeat run integrate"
    );
    Ok(tip)
}

pub(crate) fn ancestor(root: &Path, base: &Revision, tip: &Revision) -> Result<bool> {
    let status = git::command(root)
        .args(["merge-base", "--is-ancestor", base.as_str(), tip.as_str()])
        .output()?
        .status;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("cannot verify target ancestry"),
    }
}

pub(crate) fn patch_id(root: &Path, base: &str, tip: &str) -> Result<Option<String>> {
    let mut input = tempfile::tempfile()?;
    let status = git::guarded(
        || git::command(root),
        &[
            "diff",
            "--binary",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--submodule=short",
            base,
            tip,
            "--",
        ],
    )?
    .stdout(input.try_clone()?)
    .output()?
    .status;
    ensure!(status.success(), "cannot read integration patch");
    if input.stream_position()? == 0 {
        return Ok(None);
    }
    input.rewind()?;
    let result = git::command(root)
        .args(["patch-id", "--verbatim"])
        .stdin(input)
        .output()?;
    ensure!(result.status.success(), "cannot compare integration patch");
    let text = String::from_utf8(result.stdout)?;
    let hash = text
        .split_ascii_whitespace()
        .next()
        .context("missing patch id")?;
    let valid = Revision::try_from(hash.to_owned())?;
    Ok(Some(valid.as_str().to_owned()))
}

pub(crate) fn commits(root: &Path, base: &Revision, tip: &Revision) -> Result<Vec<String>> {
    let range = format!("{}..{}", base.as_str(), tip.as_str());
    Ok(git::text(root, &["rev-list", &range])?
        .lines()
        .map(str::to_owned)
        .collect())
}

pub(super) fn files(root: &Path, args: &[&str]) -> Result<Vec<String>> {
    let bytes = git::output(root, args)?;
    Ok(bytes
        .split(|&byte| byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect())
}

pub(super) enum Replay {
    Head(Revision),
    Conflict(Vec<String>),
}

fn prepare(root: &Path, state: &Path, run: RunId) -> Result<std::path::PathBuf> {
    let parent = state.join("rechecks");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&parent)?;
    ensure!(parent.symlink_metadata()?.is_dir(), "unsafe recheck path");
    let path = parent.join(format!("run-{}", run.get()));
    if path.try_exists()? {
        ensure!(
            path.symlink_metadata()?.is_dir(),
            "unsafe recheck directory"
        );
        // Only touch a registered scratch checkout, never prune unrelated worktrees.
        for old in [path.join("checkout"), path.clone()] {
            if !old.symlink_metadata().is_ok_and(|meta| meta.is_dir())
                || !old
                    .join(".git")
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.is_file())
            {
                continue;
            }
            ensure!(
                worktree::common_directory(&old)? == worktree::common_directory(root)?,
                "wrong recheck repository"
            );
            let admin = git::text(&old, &["rev-parse", "--absolute-git-dir"])?;
            let back = fs::read_to_string(Path::new(admin.trim_end()).join("gitdir"))?;
            ensure!(
                Path::new(back.trim_end()) == old.canonicalize()?.join(".git"),
                "wrong recheck checkout"
            );
            let _ = git::output(&old, &["rebase", "--abort"]);
            git::output(&old, &["clean", "-fdx"])?;
            git::output(
                root,
                &[
                    "worktree",
                    "remove",
                    old.to_str().context("invalid checkout path")?,
                ],
            )?;
        }
        if path.try_exists()? {
            fs::remove_dir_all(&path)?;
        }
    }
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    Ok(path)
}

pub(super) fn rebase(
    approved: &ApprovedRun,
    base: &Revision,
    tip: &Revision,
    state: &Path,
    run: RunId,
) -> Result<Replay> {
    replay(
        &approved.worktree,
        &approved.revision,
        base,
        tip,
        state,
        run,
        false,
    )
}

pub(super) fn replay(
    root: &Path,
    revision: &Revision,
    base: &Revision,
    tip: &Revision,
    state: &Path,
    run: RunId,
    keep_empty: bool,
) -> Result<Replay> {
    let path = prepare(root, state, run)?;
    let checkout = path.join("checkout");
    let name = checkout.to_str().context("invalid recheck path")?;
    git::check_lfs(root, tip.as_str())?;
    git::output(
        root,
        &["worktree", "add", "--detach", name, revision.as_str()],
    )?;
    let mut args = vec!["rebase", "--onto", tip.as_str(), base.as_str()];
    if keep_empty {
        args.extend(["--keep-empty", "--empty=keep", "--reapply-cherry-picks"]);
    }
    let replay = git::guarded(
        || {
            let mut cmd = git::command(&checkout);
            cmd.args([
                "-c",
                "rebase.updateRefs=false",
                "-c",
                "rerere.enabled=false",
            ]);
            cmd
        },
        &args,
    )?
    .output()?;
    let result = if replay.status.success() {
        let head = resolve(&checkout, "HEAD")?;
        ensure!(
            ancestor(root, tip, &head)? && git::is_clean(&checkout, &[head.as_str()])?,
            "unexpected rebase result"
        );
        Replay::Head(head)
    } else {
        let paths = files(&checkout, &["diff", "--name-only", "--diff-filter=U", "-z"]);
        let aborted = git::output(&checkout, &["rebase", "--abort"]);
        let conflicts = paths?;
        if conflicts.is_empty() {
            let _ = git::output(root, &["worktree", "remove", name]);
            bail!("rebase failed; check Git identity and repository state");
        }
        aborted?;
        Replay::Conflict(conflicts)
    };
    git::output(root, &["worktree", "remove", name])?;
    Ok(result)
}

pub(super) fn push(
    root: &Path,
    account: &crate::spaces::Account,
    policy: &IntegrationPolicy,
    tip: &Revision,
    revision: &Revision,
    exact: bool,
    verify: impl FnOnce() -> Result<(), super::IntegrationError>,
) -> Result<()> {
    safety::check()?;
    let url = policy.destination(root, account)?;
    let reference = format!("refs/heads/{}", policy.target);
    let spec = format!("{}:{reference}", revision.as_str());
    let hooks = exact
        .then(|| crate::change_set::expected_tip(tip))
        .transpose()?;
    let mut command = git::guarded(
        || {
            let mut command = account.git_command(root, url);
            if let Some(dir) = &hooks {
                command
                    .arg("-c")
                    .arg(format!("core.hooksPath={}", dir.path().display()));
            }
            command
        },
        &[
            "push",
            "--porcelain",
            "--no-follow-tags",
            "--no-recurse-submodules",
            "--",
            url,
            &spec,
        ],
    )?;
    verify()?;
    let result = command.output()?;
    let output = String::from_utf8(result.stdout)?;
    let flag = output.lines().find_map(|line| {
        let mut fields = line.split('\t');
        let flag = fields.next()?;
        (fields.next()?.split_once(':')?.1 == reference).then_some(flag)
    });
    if flag == Some("!") && remote(account, root, url, &reference)? != *tip {
        bail!("the target moved again; repeat run integrate");
    }
    ensure!(
        result.status.success() && matches!(flag, Some(" " | "=")),
        "target push was not confirmed"
    );
    ensure!(
        remote(account, root, url, &reference)? == *revision,
        "target push could not be verified"
    );
    Ok(())
}
