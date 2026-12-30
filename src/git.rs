use std::path::Path;
use std::process::{Command, ExitStatus};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum GitError {
    #[error("could not run Git: {0}")]
    Execute(#[from] std::io::Error),
    #[error("Git {command} failed: {status}")]
    Failed { command: String, status: ExitStatus },
    #[error("Git returned non-UTF-8 data where text was required: {0}")]
    Encoding(#[from] std::string::FromUtf8Error),
}

pub(crate) fn output(root: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let output = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .arg("--literal-pathspecs")
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(GitError::Failed {
            command: args.first().copied().unwrap_or_default().to_owned(),
            status: output.status,
        });
    }
    Ok(output.stdout)
}

pub(crate) fn text(root: &Path, args: &[&str]) -> Result<String, GitError> {
    Ok(String::from_utf8(output(root, args)?)?)
}
