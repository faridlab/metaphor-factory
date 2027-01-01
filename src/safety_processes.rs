//! Live supervisors own their child handles. A private record also lets an
//! operator reach a group left behind when its supervisor died.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tempfile::NamedTempFile;

use crate::isolation::{Worker, WorkerConfig};
use crate::run::RunId;

fn identity(pid: i32) -> io::Result<Option<String>> {
    if pid <= 1 {
        return Ok(None);
    }
    let output = Command::new("/bin/ps")
        .env_clear()
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args([
            "-p",
            &pid.to_string(),
            "-o",
            "pid=",
            "-o",
            "pgid=",
            "-o",
            "lstart=",
        ])
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    let line = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let mut fields = line.split_whitespace();
    let id = pid.to_string();
    if fields.next() != Some(id.as_str())
        || fields.next() != Some(id.as_str())
        || fields.next().is_none()
    {
        return Ok(None);
    }
    Ok(Some(line))
}

pub(crate) fn record(pid: u32) -> io::Result<Option<NamedTempFile>> {
    let Some(control) = super::current() else {
        return Ok(None);
    };
    let Some(identity) = identity(i32::try_from(pid).map_err(io::Error::other)?)? else {
        return Ok(None);
    };
    let directory = control.state.join("groups");
    fs::create_dir_all(&directory)?;
    if !fs::symlink_metadata(&directory)?.is_dir() {
        return Err(io::Error::other("invalid Factory group directory"));
    }
    let mut file = tempfile::Builder::new()
        .prefix("group-")
        .tempfile_in(directory)?;
    file.write_all(identity.as_bytes())?;
    Ok(Some(file))
}

fn stop_group(path: &Path) -> anyhow::Result<()> {
    let record = match fs::read_to_string(path) {
        Ok(record) => record,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let Some(pid) = record
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<i32>().ok())
    else {
        return Ok(());
    };
    let started = Instant::now();
    while identity(pid)?.as_deref() == Some(record.as_str()) {
        match killpg(Pid::from_raw(pid), Signal::SIGKILL) {
            Ok(()) | Err(Errno::ESRCH) => return Ok(()),
            // macOS refuses the signal while an exited group waits for its own
            // supervisor to collect it. Report only a refusal that lasts.
            Err(Errno::EPERM) if started.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Stop recorded groups and worker containers without contacting the tracker.
///
/// # Errors
/// Reports failures after attempting cleanup for every recorded worker.
pub fn stop_workers(state: &Path, config: Option<&WorkerConfig>) -> anyhow::Result<()> {
    anyhow::ensure!(super::reason(state).is_some(), "Factory is not stopped");
    let mut failures = Vec::new();
    let groups = state.join("groups");
    if groups.try_exists()? && fs::symlink_metadata(&groups)?.is_dir() {
        for entry in fs::read_dir(groups)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with("group-")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
                && let Err(error) = stop_group(&entry.path())
            {
                failures.push(error.to_string());
            }
        }
    }
    let artifacts = state.join("artifacts");
    if artifacts.try_exists()? && fs::symlink_metadata(&artifacts)?.is_dir() {
        std::thread::scope(|scope| -> io::Result<()> {
            let mut cleanups = Vec::new();
            for entry in fs::read_dir(artifacts)? {
                let entry = entry?;
                if entry.file_type().is_ok_and(|kind| kind.is_file())
                    && let Some(run) = entry
                        .file_name()
                        .to_str()
                        .and_then(|s| s.strip_prefix("run-"))
                        .and_then(|s| s.strip_suffix(".worker.json"))
                        .and_then(|s| s.parse::<RunId>().ok())
                {
                    cleanups.push(scope.spawn(move || Worker::recover(state, run, config)));
                }
            }
            for job in cleanups {
                match job.join() {
                    Ok(Ok(_)) => (),
                    Ok(Err(error)) => failures.push(error.to_string()),
                    Err(_) => failures.push("worker cleanup interrupted".into()),
                }
            }
            Ok(())
        })?;
    }
    anyhow::ensure!(
        failures.is_empty(),
        "Factory stopped, cleanup unconfirmed: {}",
        failures.join(", ")
    );
    Ok(())
}
