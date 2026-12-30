use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use metaphor_factory::{context, provider::Role};

#[test]
fn context_uses_scoped_committed_instructions_in_role_order() -> Result<()> {
    let repo = tempfile::tempdir()?;
    let root = repo.path();
    fs::create_dir(root.join("app"))?;
    fs::write(root.join("CLAUDE.md"), "Root project convention")?;
    fs::write(root.join("AGENTS.md"), "Root agent convention")?;
    fs::write(root.join("app/AGENTS.md"), "More specific app convention")?;
    fs::write(root.join(".env"), "synthetic-secret")?;
    let git = |args: &[&str]| -> Result<()> {
        ensure!(
            Command::new("git")
                .current_dir(root)
                .args(args)
                .status()?
                .success()
        );
        Ok(())
    };
    git(&["init", "-q"])?;
    git(&["add", "CLAUDE.md", "AGENTS.md", "app/AGENTS.md", ".env"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Add fixture",
    ])?;
    fs::write(root.join("app/AGENTS.md"), "Local uncommitted change")?;
    let scope = Path::new("app");
    let implementation = context::assemble(
        root,
        scope,
        Role::Implement,
        "task details",
        Some("Metaphor brief content"),
    )?;
    let review = context::assemble(root, scope, Role::Review, "review handoff", None)?;
    let paths: Vec<_> = implementation
        .snapshot
        .instructions
        .iter()
        .map(|entry| entry.path.as_path())
        .collect();
    assert_eq!(
        paths,
        [
            Path::new("CLAUDE.md"),
            Path::new("AGENTS.md"),
            Path::new("app/AGENTS.md")
        ]
    );
    assert!(
        implementation
            .prompt
            .contains("Implement only the authorized task")
    );
    assert!(
        implementation
            .prompt
            .contains("More specific app convention")
    );
    assert!(implementation.prompt.contains("Metaphor brief content"));
    assert!(!implementation.prompt.contains("Local uncommitted change"));
    assert!(!implementation.prompt.contains("synthetic-secret"));
    assert!(
        review
            .prompt
            .contains("Review the supplied tested revision")
    );
    assert!(!review.prompt.contains("task details"));
    assert_eq!(implementation.snapshot.revision, review.snapshot.revision);
    assert!(context::assemble(root, Path::new(".."), Role::Review, "", None).is_err());
    Ok(())
}
