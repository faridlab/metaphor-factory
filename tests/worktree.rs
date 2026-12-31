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
