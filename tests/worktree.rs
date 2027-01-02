use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use metaphor_factory::worktree::{Worktree, WorktreeError};

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn writer_lease_and_capture_are_bound_to_a_detached_worktree() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let original = fixture.path().join("original");
    let detached = fixture.path().join("worktrees");
    fs::create_dir(&original)?;
    git(&original, &["init", "-q", "-b", "main"])?;
    fs::write(original.join("answer.txt"), "base\n")?;
    git(&original, &["add", "."])?;
    git(&original, &["commit", "-qm", "Create fixture"])?;
    let base = git(&original, &["rev-parse", "HEAD"])?;

    assert!(matches!(
        Worktree::allocate(&original, &original.join("invalid"), "1".parse()?),
        Err(WorktreeError::InsideSource)
    ));
    let checkout = Worktree::allocate(&original, &detached, "1".parse()?)?;
    assert!(matches!(
        Worktree::allocate(&original, &detached, "2".parse()?),
        Err(WorktreeError::Writer(_))
    ));
    fs::write(checkout.path().join("answer.txt"), "changed\n")?;
    assert!(matches!(checkout.capture(), Err(WorktreeError::Dirty)));
    git(checkout.path(), &["add", "answer.txt"])?;
    git(checkout.path(), &["commit", "-qm", "Change fixture"])?;
    assert!(matches!(
        checkout.commit(&["answer.txt".into()]),
        Err(WorktreeError::UnexpectedHead)
    ));
    let actual = checkout.capture()?;
    assert_eq!(actual.base.as_str(), base.trim());
    assert_ne!(actual.tested.as_str(), base.trim());
    assert_eq!(actual.files, [Path::new("answer.txt")]);
    assert_eq!(git(&original, &["rev-parse", "HEAD"])?, base);
    assert_eq!(fs::read_to_string(original.join("answer.txt"))?, "base\n");
    assert_eq!(git(&original, &["status", "--porcelain"])?, "");
    drop(checkout);
    let next = Worktree::allocate(&original, &detached, "2".parse()?)?;
    assert_eq!(next.capture()?.files.len(), 0);
    git(next.path(), &["switch", "-qc", "fixture-branch"])?;
    fs::write(next.path().join("answer.txt"), "next\n")?;
    assert!(matches!(
        next.commit(&["answer.txt".into()]),
        Err(WorktreeError::UnexpectedHead)
    ));
    git(next.path(), &["switch", "-q", "--detach"])?;
    let changes = next.commit(&["answer.txt".into()])?;
    assert_eq!(changes.files, [Path::new("answer.txt")]);
    assert_eq!(changes.base.as_str(), base.trim());
    Ok(())
}

#[test]
fn a_repository_created_inside_the_checkout_is_refused() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let original = fixture.path().join("original");
    fs::create_dir(&original)?;
    git(&original, &["init", "-q"])?;
    git(
        &original,
        &["commit", "--allow-empty", "-qm", "Create fixture"],
    )?;
    let worktrees = fixture.path().join("worktrees");
    let checkout = Worktree::allocate(&original, &worktrees, "1".parse()?)?;
    let nested = checkout.path().join("src/nested");
    fs::create_dir_all(&nested)?;
    git(&nested, &["init", "-q"])?;
    git(
        &nested,
        &["commit", "--allow-empty", "-qm", "Create nested fixture"],
    )?;
    assert!(matches!(
        checkout.commit(&["src".into()]),
        Err(WorktreeError::NestedRepository(path)) if path == Path::new("src/nested")
    ));
    assert_eq!(
        git(checkout.path(), &["diff", "--cached", "--name-only"])?,
        ""
    );
    Ok(())
}

fn stage_link(root: &Path, commit: &str) -> Result<()> {
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            commit,
            "src/sub",
        ],
    )?;
    Ok(())
}

fn link_fixture(root: &Path, linked: bool) -> Result<Worktree> {
    let original = root.join("original");
    fs::create_dir(&original)?;
    git(&original, &["init", "-q"])?;
    git(&original, &["config", "user.name", "Fixture"])?;
    git(
        &original,
        &["config", "user.email", "fixture@example.invalid"],
    )?;
    fs::write(original.join("answer.txt"), "base\n")?;
    git(&original, &["add", "."])?;
    git(&original, &["commit", "-qm", "Create fixture"])?;
    if linked {
        stage_link(&original, git(&original, &["rev-parse", "HEAD"])?.trim())?;
        git(&original, &["commit", "-qm", "Record Git link"])?;
    }
    Ok(Worktree::allocate(
        &original,
        &root.join("worktrees"),
        "1".parse()?,
    )?)
}

fn assert_link_refused(checkout: &Worktree, scope: &str) -> Result<()> {
    fs::write(checkout.path().join("answer.txt"), "changed\n")?;
    assert!(matches!(
        checkout.commit(&[scope.into(), "answer.txt".into()]),
        Err(WorktreeError::GitLink(path)) if path == Path::new("src/sub")
    ));
    assert_eq!(
        git(checkout.path(), &["rev-parse", "HEAD"])?.trim(),
        checkout.base().as_str()
    );
    Ok(())
}

#[test]
fn an_empty_base_link_is_allowed_only_outside_write_paths() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let checkout = link_fixture(fixture.path(), true)?;
    assert_link_refused(&checkout, "src")?;
    let changes = checkout.commit(&["answer.txt".into()])?;
    assert_eq!(changes.files, [Path::new("answer.txt")]);
    Ok(())
}

#[test]
fn a_populated_link_is_refused_at_the_same_or_a_different_commit() -> Result<()> {
    for moved in [false, true] {
        let fixture = tempfile::tempdir()?;
        let checkout = link_fixture(fixture.path(), true)?;
        let root = checkout.path();
        // Prepare the repository separately. Only the outer checkout is inspected after the move.
        let other = fixture.path().join("other");
        git(fixture.path(), &["clone", "-q", "original", "other"])?;
        if !moved {
            git(&other, &["checkout", "-q", "HEAD^"])?;
            fs::write(other.join("answer.txt"), "uncommitted\n")?;
        }
        fs::remove_dir(root.join("src/sub"))?;
        fs::rename(other, root.join("src/sub"))?;
        assert!(matches!(checkout.capture(), Err(WorktreeError::GitLink(_))));
        assert_link_refused(&checkout, if moved { "src" } else { "elsewhere" })?;
    }
    Ok(())
}

#[test]
fn staged_and_committed_link_changes_are_refused_even_when_empty() -> Result<()> {
    for existing in [false, true] {
        let fixture = tempfile::tempdir()?;
        let checkout = link_fixture(fixture.path(), existing)?;
        let root = checkout.path();
        fs::create_dir_all(root.join("src/sub"))?;
        stage_link(root, checkout.base().as_str())?;
        git(root, &["config", "diff.ignoreSubmodules", "all"])?;
        assert_link_refused(&checkout, if existing { "elsewhere" } else { "src" })?;
        git(root, &["add", "answer.txt"])?;
        git(root, &["commit", "-qm", "Change Git link"])?;
        assert!(matches!(checkout.capture(), Err(WorktreeError::GitLink(_))));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_gate_cannot_start_or_pass_with_a_populated_git_link() -> Result<()> {
    use metaphor_factory::gates::{Gate, GateError, GateFailure};
    use metaphor_factory::handoff::GateOutcome;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    let fixture = tempfile::tempdir()?;
    let checkout = link_fixture(fixture.path(), true)?;
    fs::write(checkout.path().join("answer.txt"), "changed\n")?;
    let changes = checkout.commit(&["answer.txt".into()])?;
    let gate: Gate = serde_json::from_value(serde_json::json!({
        "name": "writes into link",
        "operation": {"kind": "native", "program": "/bin/sh", "args": ["-c", "echo extra > src/sub/extra"]}
    }))?;
    let run = || {
        gate.run(
            checkout.path(),
            &changes.tested,
            "fixture",
            Duration::from_secs(120),
            &AtomicBool::new(false),
        )
    };
    let record = run()?;
    assert!(record.outcome == GateOutcome::Unavailable);
    assert!(
        record
            .diagnostics
            .and_then(|details| details.failure_reason)
            == Some(GateFailure::StaleRevision)
    );
    assert!(matches!(run(), Err(GateError::StaleRevision)));
    Ok(())
}

#[cfg(unix)]
#[test]
fn checkout_and_diff_do_not_run_configured_drivers() -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let original = fixture.path().join("original");
    fs::create_dir(&original)?;
    git(&original, &["init", "-q"])?;
    git(&original, &["config", "user.name", "Fixture"])?;
    git(
        &original,
        &["config", "user.email", "fixture@example.invalid"],
    )?;
    fs::write(
        original.join(".gitattributes"),
        "one filter=example.One diff=fixture\ntwo filter=two\n",
    )?;
    fs::write(original.join("one"), "before\n")?;
    fs::write(original.join("two"), "before\n")?;
    git(&original, &["add", "."])?;
    git(&original, &["commit", "-qm", "Add attributes"])?;
    for key in [
        "filter.example.One.smudge",
        "filter.two.process",
        "diff.fixture.textconv",
        "diff.fixture.command",
        "diff.external",
    ] {
        git(&original, &["config", key, "touch ../driver-ran && exit 1"])?;
    }
    git(&original, &["config", "filter.two.required", "true"])?;
    let detached = fixture.path().join("worktrees");
    let checkout = Worktree::allocate(&original, &detached, "1".parse()?)?;
    fs::write(checkout.path().join("one"), "after\n")?;
    let changes = checkout.commit(&["one".into()])?;
    assert!(checkout.patch(&changes.tested)?.contains("+after"));
    assert!(!detached.join("driver-ran").exists());
    Ok(())
}
