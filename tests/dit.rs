use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, ensure};
use metaphor_factory::dit::{Disposition, DitError, Tracker};

mod support;

fn dit(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("dit")
        .env_remove("DIT_WORKSPACE")
        .current_dir(root)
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
#[ignore = "requires the local DIT CLI"]
fn blocked_or_held_tasks_cannot_start_and_failed_attempts_remain_open() -> Result<()> {
    let test = "blocked_or_held_tasks_cannot_start_and_failed_attempts_remain_open";
    let Some(fixture) = support::dit_fixture(test)? else {
        return Ok(());
    };
    let issues = fixture.join("issues");
    fs::create_dir(&issues)?;
    let root = issues.as_path();
    dit(root, &["init"])?;
    dit(root, &["issue", "new", "Blocking issue"])?;
    dit(root, &["issue", "new", "Pilot issue"])?;
    dit(root, &["issue", "set", "#2", "blocked_by=#1"])?;
    dit(
        root,
        &["issue", "new", "--status", "backlog", "Unreleased task"],
    )?;
    let adapter = Tracker::Checkout(root);
    assert!(matches!(
        adapter.begin(3.try_into()?),
        Err(DitError::NotReady(_))
    ));
    let issue = 2.try_into()?;
    assert!(matches!(adapter.begin(issue), Err(DitError::NotReady(_))));
    dit(root, &["issue", "set", "#1", "status=done"])?;
    let claim = adapter.begin(issue)?;
    assert!(matches!(adapter.begin(issue), Err(DitError::NotReady(_))));
    adapter.record(
        &claim,
        "42".parse()?,
        Disposition::Failed {
            code: "provider",
            reason: "The provider failed.",
            next_step: "Check the provider configuration.",
        },
    )?;
    let issue_text = dit(root, &["issue", "show", "#2"])?;
    assert!(issue_text.contains("status: todo"));
    assert!(issue_text.contains("Factory run 42 did not pass"));

    assert!(issue_text.contains("[provider] The provider failed."));
    assert!(issue_text.contains("Check the provider configuration."));
    let retry = adapter.begin(issue)?;
    adapter.record(&retry, "43".parse()?, Disposition::ReadyForReview)?;
    assert!(dit(root, &["issue", "show", "#2"])?.contains("status: review"));
    Ok(())
}
