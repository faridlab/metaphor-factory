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

fn process(pid: i32) -> io::Result<Option<String>> {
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
        || fields.next().and_then(|s| s.parse::<i32>().ok()).is_none()
        || fields.next().is_none()
    {
        return Ok(None);
    }
    Ok(Some(line))
}

pub(crate) fn identity(pid: i32) -> io::Result<Option<String>> {
    Ok(process(pid)?.filter(|line| group(line) == Some(pid)))
}

fn group(record: &str) -> Option<i32> {
    record.split_whitespace().nth(1)?.parse().ok()
}

pub(crate) fn runner() -> Option<String> {
    process(i32::try_from(std::process::id()).ok()?).ok()?
}

pub(crate) fn tracking_run() -> bool {
    super::current().is_some_and(|c| c.run.is_some())
}

// Reserve a marker before spawn. A crash before ps can identify the child
// leaves an empty marker and requires an operator to check that group.
pub(crate) fn reserve() -> io::Result<Option<NamedTempFile>> {
    let Some(control) = super::current() else {
        return Ok(None);
    };
    let directory = control.state.join("groups");
    fs::create_dir_all(&directory)?;
    if !fs::symlink_metadata(&directory)?.is_dir() {
        return Err(io::Error::other("invalid Factory group directory"));
    }
    let prefix = control.run.map_or_else(
        || "group-".to_owned(),
        |id| format!("group-run-{}-", id.get()),
    );
    Ok(Some(
        tempfile::Builder::new()
            .prefix(&prefix)
            .tempfile_in(directory)?,
    ))
}

pub(crate) fn identify(file: &mut Option<NamedTempFile>, pid: u32) -> io::Result<()> {
    if let Some(file) = file
        && let Some(identity) = identity(i32::try_from(pid).map_err(io::Error::other)?)?
    {
        file.write_all(identity.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn record(pid: u32) -> io::Result<Option<NamedTempFile>> {
    let mut file = reserve()?;
    identify(&mut file, pid)?;
    Ok(file)
}

fn stopped(saved: &str, child: bool) -> Option<bool> {
    let pid = saved.split_whitespace().next()?.parse::<i32>().ok()?;
    let group_id = group(saved)?;
    if pid <= 1 || group_id <= 0 || child && group_id != pid || saved.split_whitespace().count() < 7
    {
        return None;
    }
    let live = process(pid).ok()?;
    if let Some(record) = &live {
        if record.split_whitespace().eq(saved.split_whitespace()) {
            return Some(false);
        }
        // Moving to another group does not terminate the original process.
        if group(record) != Some(group_id)
            && record
                .split_whitespace()
                .skip(2)
                .eq(saved.split_whitespace().skip(2))
        {
            return Some(false);
        }
    }
    // A missing leader alone says nothing about surviving descendants.
    let absent = nix::sys::signal::kill(Pid::from_raw(pid), None) == Err(Errno::ESRCH);
    if child && killpg(Pid::from_raw(group_id), None) != Err(Errno::ESRCH) {
        return if absent { Some(false) } else { None };
    }
    (absent || live.is_some()).then_some(true)
}

pub(crate) fn check_stopped(
    state: &Path,
    run: RunId,
    runner: Option<&str>,
    confirmed: bool,
) -> io::Result<()> {
    check_process("runner", runner, false, confirmed)?;
    check_groups(state, run, confirmed)
}

fn check_process(label: &str, saved: Option<&str>, child: bool, confirmed: bool) -> io::Result<()> {
    match saved.and_then(|s| stopped(s, child)) {
        Some(true) => Ok(()),
        Some(false) => Err(io::Error::other(format!("earlier {label} is still alive"))),
        None if confirmed => Ok(()),
        None => Err(io::Error::other(format!(
            "cannot verify {label} PID, start time and group. Check processes and retry with --confirmed-stopped"
        ))),
    }
}

pub(crate) fn check_groups(state: &Path, run: RunId, confirmed: bool) -> io::Result<()> {
    let groups = state.join("groups");
    if !groups.try_exists()? {
        return Ok(());
    }
    if !fs::symlink_metadata(&groups)?.is_dir() {
        return Err(io::Error::other("invalid Factory group directory"));
    }
    let prefix = format!("group-run-{}-", run.get());
    let mut ended = Vec::new();
    for entry in fs::read_dir(groups)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            if !entry.file_type()?.is_file() {
                return Err(io::Error::other("invalid process group marker"));
            }
            let saved = fs::read_to_string(entry.path())?;
            check_process("process group", Some(&saved), true, confirmed)?;
            ended.push(entry.path());
        }
    }
    for path in ended {
        fs::remove_file(path)?;
    }
    Ok(())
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
    if let Err(error) = crate::preview::stop_all(state) {
        failures.push(error.to_string());
    }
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
