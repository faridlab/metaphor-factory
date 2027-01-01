//! An operator can use the CLI itself as an ordinary native parity gate.
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::atomic::AtomicBool,
    time::Duration,
};

use super::{Gate, Scanner, digest};
use anyhow::{Result, ensure};

/// Replay one pinned UTF-8 input without printing input or either output.
///
/// # Errors
/// Rejects unsafe inputs, incomplete execution and differences in exit code or either stream.
pub fn compare_fixture(
    root: &Path,
    old: &str,
    new: &str,
    fixture: &Path,
    sha256: &str,
) -> Result<()> {
    ensure!(
        fixture.is_absolute() && !fixture.canonicalize()?.starts_with(root.canonicalize()?),
        "supply an absolute fixture outside the checkout"
    );
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(fixture)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "expected a regular operator fixture"
    );
    let mut input = String::new();
    file.take(65_537).read_to_string(&mut input)?;
    ensure!(
        input.len() <= 65_536 && !input.contains('\0') && digest(input.as_bytes()) == sha256,
        "fixture is oversized, binary or changed"
    );
    Scanner::default().check("comparison fixture", &input)?;
    let run = |program: &str| {
        Gate::scenario(program).run_private(
            root,
            &input,
            None,
            Duration::from_secs(30),
            &AtomicBool::new(false),
        )
    };
    let before = run(old)?;
    ensure!(
        before.failure.is_none() && before.code.is_some(),
        "old command did not complete"
    );
    let after = run(new)?;
    ensure!(
        after.failure.is_none() && after.code.is_some(),
        "new command did not complete"
    );
    ensure!(before.code == after.code, "exit code differs");
    ensure!(
        before.stdout.complete() == after.stdout.complete(),
        "stdout differs"
    );
    ensure!(
        before.stderr.complete() == after.stderr.complete(),
        "stderr differs"
    );
    Ok(())
}
