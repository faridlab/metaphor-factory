//! Hold the child behind a pipe until a crash can no longer lose its identity.
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use nix::errno::Errno;
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;

use crate::{
    clean::read_evidence, gate_diagnostics::Redactor, safety::processes::identity, supervisor,
};

fn log(stream: &mut UnixStream) -> String {
    let mut bytes = Vec::new();
    let _ = Read::by_ref(stream).take(2049).read_to_end(&mut bytes);
    let _ = io::copy(stream, &mut io::sink());
    if bytes.len() > 2048 {
        return "[long output omitted]".into();
    }
    let mut text = Redactor::for_process().text(&String::from_utf8_lossy(&bytes));
    text.retain(|ch| ch.is_ascii_graphic() || ch == ' ');
    text
}

pub(super) fn run<T>(
    dir: &Path,
    marker: &str,
    mut command: Command,
    action: impl FnOnce(&mut Child) -> Result<T>,
) -> Result<T> {
    let (mut reader, writer) = UnixStream::pair()?;
    let (send, output) = mpsc::sync_channel(1);
    let _drain = thread::Builder::new().spawn(move || {
        let _ = send.send(log(&mut reader));
    })?;
    let mut child = command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(OwnedFd::from(writer.try_clone()?)))
        .stderr(Stdio::from(OwnedFd::from(writer)))
        .spawn()?;
    drop(command);
    let group = Pid::from_raw(child.id().try_into()?);
    let path = dir.join(marker);
    let result = (|| {
        let saved = identity(group.as_raw())?.context("missing preview group leader")?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(saved.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&path)?;
        child
            .stdin
            .take()
            .context("missing start pipe")?
            .write_all(b"ready\n")?;
        action(&mut child)
    })();
    // Never signal a replacement leader if the action already reaped ours.
    let exited = child.try_wait()?.is_some();
    supervisor::stop_group(&mut child, group, || {
        if exited && kill(group, None) != Err(Errno::ESRCH) {
            return Err(Errno::ESRCH);
        }
        killpg(group, Signal::SIGKILL)
    })?;
    if path.try_exists()? {
        fs::remove_file(path)?;
    }
    result.map_err(|error| {
        let details = output
            .recv_timeout(Duration::from_millis(500))
            .unwrap_or_default();
        anyhow::anyhow!("{error}: {details}")
    })
}

pub(super) fn live(dir: &Path, marker: &str) -> Result<Option<u32>> {
    let path = dir.join(marker);
    if !path.try_exists()? {
        return Ok(None);
    }
    let saved = String::from_utf8(read_evidence(dir, &path)?)?;
    let pid: i32 = saved
        .split_whitespace()
        .next()
        .context("missing preview PID")?
        .parse()?;
    ensure!(pid > 1, "invalid preview PID");
    if identity(pid)?.as_deref() == Some(saved.as_str()) {
        return Ok(Some(pid.try_into()?));
    }
    ensure!(
        killpg(Pid::from_raw(pid), None) == Err(Errno::ESRCH),
        "cannot verify preview process group, refusing to signal it"
    );
    Ok(None)
}

// Even a valid identity copied from a different job must not authorize a signal.
#[cfg(target_os = "linux")]
fn owns_copy(pid: u32, app: &Path) -> Result<bool> {
    Ok(fs::read_link(format!("/proc/{pid}/cwd"))? == app)
}

#[cfg(target_os = "macos")]
fn owns_copy(pid: u32, app: &Path) -> Result<bool> {
    let output = Command::new("/usr/sbin/lsof")
        .env_clear()
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .output()?;
    Ok(output.status.success()
        && std::str::from_utf8(&output.stdout)?
            .lines()
            .filter_map(|s| s.strip_prefix('n'))
            .any(|s| Path::new(s) == app))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn owns_copy(_: u32, _: &Path) -> Result<bool> {
    anyhow::bail!("unsupported preview recovery platform")
}

pub(super) fn recover(dir: &Path) -> Result<()> {
    for marker in ["service", "hook"] {
        if let Some(pid) = live(dir, marker)? {
            let app = dir.join("app");
            ensure!(
                app.symlink_metadata()?.is_dir()
                    && owns_copy(pid, &app.canonicalize()?)?
                    && live(dir, marker)? == Some(pid),
                "cannot verify preview ownership"
            );
            let group = Pid::from_raw(pid.try_into()?);
            match killpg(group, Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => (),
                Err(error) => return Err(error.into()),
            }
            let start = Instant::now();
            while killpg(group, None) != Err(Errno::ESRCH) {
                ensure!(
                    start.elapsed() < Duration::from_secs(3),
                    "preview cleanup unconfirmed"
                );
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_foreign_group_with_a_real_identity_is_not_signalled() -> Result<()> {
        let temp = tempfile::tempdir()?;
        fs::create_dir(temp.path().join("app"))?;
        let mut child = Command::new("/bin/sleep")
            .arg("10")
            .process_group(0)
            .spawn()?;
        let saved = identity(child.id().try_into()?)?.context("missing test leader")?;
        fs::write(temp.path().join("service"), saved)?;
        let result = recover(temp.path());
        let alive = child.try_wait()?.is_none();
        let _ = child.kill();
        child.wait()?;
        assert!(result.is_err());
        assert!(alive);
        Ok(())
    }
}
