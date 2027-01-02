//! Walk by descriptor. `File::metadata` uses `fstat`, including on the anchor.
use std::{
    ffi::OsStr,
    fs::File,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

use anyhow::{Result, anyhow, ensure};
use nix::{
    errno::Errno,
    fcntl::{OFlag, open, openat},
    sys::stat::Mode,
};

use super::Source;

fn opened(path: &Path, error: Errno, folder: bool) -> anyhow::Error {
    let reason = match error {
        Errno::ENOTDIR => "is a symbolic link or not a folder. Use a real folder",
        Errno::ELOOP => "is a symbolic link. Install a regular file",
        _ if folder => "cannot be opened as a folder. Check access permissions",
        _ => "cannot be read. Check access permissions",
    };
    anyhow!("{} {reason} ({error})", path.display())
}

fn metadata(file: &File, path: &Path, owner: u32) -> Result<std::fs::Metadata> {
    let info = file
        .metadata()
        .map_err(|error| anyhow!("cannot check {} ({error})", path.display()))?;
    ensure!(
        info.uid() == owner,
        "{} is owned by uid {}, must belong to root",
        path.display(),
        info.uid()
    );
    ensure!(
        info.mode() & 0o022 == 0,
        "{}: group or others can write. Remove write permission",
        path.display()
    );
    Ok(info)
}

fn contents(file: &File, path: &Path, owner: u32, limit: u64) -> Result<Vec<u8>> {
    let info = metadata(file, path, owner)?;
    let name = path.display();
    ensure!(info.is_file(), "{name} must be a regular file");
    ensure!(info.nlink() == 1, "{name} must have exactly one hard link");
    ensure!(info.len() <= limit, "{name} exceeds {limit} bytes");
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| anyhow!("{name} cannot be read ({error})"))?;
    ensure!(bytes.len() as u64 <= limit, "{name} exceeds {limit} bytes");
    Ok(bytes)
}

impl Source {
    fn components<'a>(&self, path: &'a Path) -> Result<impl Iterator<Item = &'a OsStr>> {
        // Path::components would quietly discard interior dots and repeated slashes.
        let raw = path.as_os_str().as_bytes();
        let anchor = self.anchor.as_os_str().as_bytes();
        let relative = raw
            .strip_prefix(anchor)
            .and_then(|tail| {
                if anchor == b"/" {
                    Some(tail)
                } else {
                    tail.strip_prefix(b"/")
                }
            })
            .ok_or_else(|| {
                anyhow!(
                    "{} must be an absolute path below {}",
                    path.display(),
                    self.anchor.display()
                )
            })?;
        let valid = |part: &[u8]| !matches!(part, b"" | b"." | b"..") && !part.contains(&0);
        ensure!(
            path.is_absolute() && relative.split(|b| *b == b'/').all(valid),
            "{} must be an absolute path with normal components",
            path.display()
        );
        Ok(relative.split(|b| *b == b'/').map(OsStr::from_bytes))
    }

    pub(super) fn read(&self, path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
        self.walk::<true>(path, limit)
    }

    pub(super) fn walk<const CHECK_ACL: bool>(
        &self,
        path: &Path,
        limit: u64,
    ) -> Result<Option<Vec<u8>>> {
        let mut parts = self.components(path)?.peekable();
        let common = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let directory = common | OFlag::O_DIRECTORY;
        let anchor = match open(&self.anchor, directory, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::ENOENT) => return Ok(None),
            Err(error) => return Err(opened(&self.anchor, error, true)),
        };
        // Without the file there is no requirement, whoever owns the folders.
        let mut unsafe_folder = metadata(&anchor, &self.anchor, self.owner).err();
        let mut current = self.anchor.clone();
        let mut parent = anchor;
        #[cfg(target_os = "macos")]
        let mut folders = Vec::new();
        while let Some(part) = parts.next() {
            let folder = parts.peek().is_some();
            let flags = if folder {
                directory
            } else {
                common | OFlag::O_NONBLOCK
            };
            #[cfg(target_os = "macos")]
            let previous = CHECK_ACL.then(|| current.clone());
            current.push(part);
            let file = match openat(&parent, part, flags, Mode::empty()) {
                Ok(fd) => File::from(fd),
                Err(Errno::ENOENT) => return Ok(None),
                Err(error) => return Err(opened(&current, error, folder)),
            };
            #[cfg(target_os = "macos")]
            if let Some(previous) = previous {
                folders.push((previous, parent));
            }
            if !folder {
                if let Some(error) = unsafe_folder {
                    return Err(error);
                }
                let bytes = contents(&file, path, self.owner, limit)?;
                #[cfg(target_os = "macos")]
                if CHECK_ACL {
                    folders.push((current, file));
                    super::acl::check(&folders)?;
                }
                return Ok(Some(bytes));
            }
            if let Err(error) = metadata(&file, &current, self.owner) {
                unsafe_folder.get_or_insert(error);
            }
            parent = file;
        }
        anyhow::bail!("{} needs a file name", path.display())
    }
}
