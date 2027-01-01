#![cfg(unix)]

use anyhow::{Result, ensure};
use std::fs;
use std::process::Command;

#[test]
fn local_preview_scans_before_writing_any_prompt_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("policy.json"),
        r#"{"version":1,"attempts":1,"timeout_seconds":5,
        "write_paths":["src"],"gates":[{"name":"check","operation":{"kind":"native","program":"unused","args":[]}}]}"#,
    )?;
    let task = root.join("task.md");
    fs::write(&task, "Keep {{revision}} literal")?;
    let preview = |role: &str| {
        Command::new(env!("CARGO_BIN_EXE_metaphor-factory"))
            .current_dir(root)
            .args([
                "prompt",
                "preview",
                "--role",
                role,
                "--policy",
                "policy.json",
                "--task",
                "task.md",
                "--root",
                env!("CARGO_MANIFEST_DIR"),
                "--revision",
                "HEAD",
            ])
            .output()
    };
    for (role, expected) in [
        ("implement", "Implement only"),
        ("review", "Review the supplied"),
    ] {
        let result = preview(role)?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let prompt = String::from_utf8(result.stdout)?;
        assert!(prompt.starts_with(expected));
        assert!(prompt.contains("Keep {{revision}} literal"));
    }
    let secret = format!("ghp_{}", "A7".repeat(16));
    fs::write(task, &secret)?;
    for role in ["implement", "review"] {
        let result = preview(role)?;
        assert!(!result.status.success());
        assert_eq!(result.stdout.len(), 0);
        let error = String::from_utf8(result.stderr)?;
        assert!(error.contains("secret found"));
        assert!(!error.contains(&secret));
    }
    assert_eq!(fs::read_dir(root)?.count(), 2);
    Ok(())
}
