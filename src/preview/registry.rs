//! Serialize reservations across CLI processes. Each supervisor holds its own
//! lease until cleanup, so an abandoned preview can be recovered independently.
use std::fs::{self, File, TryLockError};
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{Record, group};
use crate::{clean, run::RunId};
use anyhow::{Result, ensure};

fn directory(path: &Path) -> Result<File> {
    Ok(File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
        .open(path)?)
}

fn lock(root: &Path) -> Result<File> {
    let file = directory(root)?;
    file.lock()?;
    Ok(file)
}

pub(super) fn read(dir: &Path) -> Result<Record> {
    let record: Record =
        serde_json::from_slice(&clean::read_evidence(dir, &dir.join("record.json"))?)?;
    ensure!(
        record.folder == clean::identity(&dir.symlink_metadata()?)
            && dir.ends_with(record.run.to_string())
            && super::commands::health_path(&record.health_path)
            && record
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid preview record"
    );
    Ok(record)
}

pub(super) fn remove(dir: &Path, record: &Record) -> Result<()> {
    ensure!(
        record.folder == clean::identity(&dir.symlink_metadata()?),
        "preview directory replaced"
    );
    group::recover(dir)?;
    // Keep the recovery record through the potentially long tree deletion.
    for folder in ["app", "data"] {
        if let Err(error) = fs::remove_dir_all(dir.join(folder))
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

fn inspect(dir: &Path, stop: bool) -> Result<Option<Record>> {
    let lease = directory(dir)?;
    let record = read(dir)?;
    if stop {
        let flag = dir.join("stop");
        if let Err(error) = File::create_new(flag)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
    }
    let start = Instant::now();
    loop {
        match lease.try_lock() {
            Ok(()) => {
                if dir.try_exists()? {
                    remove(dir, &record)?;
                }
                return Ok(None);
            }
            Err(TryLockError::WouldBlock) if !stop => return Ok(Some(record)),
            Err(TryLockError::WouldBlock) => {
                ensure!(
                    start.elapsed() < Duration::from_secs(12),
                    "preview stop pending"
                );
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn scan(root: &Path, stop: bool) -> Result<Vec<Record>> {
    let mut active = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|s| s.parse::<RunId>().is_ok())
        {
            let dir = entry.path();
            match inspect(&dir, stop) {
                Ok(Some(record)) => active.push(record),
                Err(error) if dir.try_exists()? => return Err(error),
                Ok(None) | Err(_) => (),
            }
        }
    }
    active.sort_by_key(|r| r.run);
    Ok(active)
}

pub(super) fn records(state: &Path, stop: bool) -> Result<Vec<Record>> {
    let root = state.join("previews");
    if !root.try_exists()? {
        return Ok(Vec::new());
    }
    let _lock = lock(&root)?;
    scan(&root, stop)
}

pub(super) fn stop(state: &Path, id: RunId) -> Result<bool> {
    let root = state.join("previews");
    let dir = root.join(id.get().to_string());
    if !dir.try_exists()? {
        return Ok(false);
    }
    let _lock = lock(&root)?;
    if let Err(error) = inspect(&dir, true)
        && dir.try_exists()?
    {
        return Err(error);
    }
    Ok(true)
}

pub(super) struct Reservation {
    pub dir: PathBuf,
    pub record: Record,
    pub socket: TcpListener,
    pub _lease: File,
}

pub(super) fn reserve(state: &Path, mut record: Record, limit: u32) -> Result<Reservation> {
    let root = state.canonicalize()?.join("previews");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)?;
    let _lock = lock(&root)?;
    let active = scan(&root, false)?;
    ensure!(
        active.len() < usize::try_from(limit)?,
        "preview limit reached"
    );
    let dir = root.join(record.run.to_string());
    ensure!(!dir.try_exists()?, "this run already has a preview");
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    record.port = socket.local_addr()?.port();
    ensure!(
        !active.iter().any(|item| item.port == record.port),
        "preview port is reserved"
    );
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&root)?;
    let lease = lock(temp.path())?;
    record.folder = clean::identity(&lease.metadata()?);
    let file = File::create_new(temp.path().join("record.json"))?;
    serde_json::to_writer(&file, &record)?;
    file.sync_all()?;
    fs::rename(temp.path(), &dir)?;
    Ok(Reservation {
        dir,
        record,
        socket,
        _lease: lease,
    })
}
