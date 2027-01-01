use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Result, ensure};

pub fn dit_fixture(test: &str) -> Result<Option<PathBuf>> {
    const FIXTURE_ROOT: &str = "FACTORY_TEST_DIT_ROOT";
    if let Some(root) = env::var_os(FIXTURE_ROOT) {
        return Ok(Some(PathBuf::from(root)));
    }

    let fixture = tempfile::tempdir()?;
    let config = fixture.path().join("xdg");
    fs::create_dir(&config)?;
    // DIT commands started by the workflow inherit the test child's configuration.
    let child = Command::new(env::current_exe()?)
        .args(["--ignored", "--exact", test, "--nocapture"])
        .env(FIXTURE_ROOT, fixture.path())
        .env("XDG_CONFIG_HOME", &config)
        .output()?;
    ensure!(
        child.status.success(),
        "{test} failed in its fixture process ({})\n{}\n{}",
        child.status,
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    ensure!(
        config.read_dir()?.next().transpose()?.is_some(),
        "{test} did not write to its isolated DIT configuration directory"
    );
    Ok(None)
}
