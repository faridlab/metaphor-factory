use super::git_steps::patch_id;
use crate::git;

#[test]
fn patch_id_preserves_trailing_whitespace() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    git::output(root, &["init", "-q"])?;
    let commit = |line: &str| -> anyhow::Result<String> {
        std::fs::write(root.join("file"), line)?;
        git::output(root, &["add", "file"])?;
        git::command(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "Change",
            ])
            .output()?
            .status
            .success()
            .then_some(())
            .ok_or_else(|| anyhow::anyhow!("commit failed"))?;
        Ok(git::text(root, &["rev-parse", "HEAD"])?.trim().to_owned())
    };
    let base = commit("base\n")?;
    let first = commit("text\n")?;
    let second = commit("text \n")?;
    assert_ne!(
        patch_id(root, &base, &first)?,
        patch_id(root, &base, &second)?
    );
    Ok(())
}

#[test]
fn public_details_are_bounded_and_strip_control_characters() {
    let name = format!("one\ntwo\t{}", "€".repeat(100));
    let names = super::safe_names(&vec![name; 51], crate::secret_scan::Scanner::default());
    assert_eq!(names.len(), 50);
    assert_eq!(names[0], format!("onetwo{}", "€".repeat(64)));
}
