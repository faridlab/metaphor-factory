//! Only the owner names one of these files for queue intake.
use crate::{
    Config, ExecutionSpec, Target, console::data, input_bytes, intake, queue_cli::identify_issue,
    write_json,
};
use anyhow::{Result, ensure};
use metaphor_factory::{
    history::{McpDraft, Refused},
    run::TaskRef,
    safety,
    store::Store,
};
use nix::{
    fcntl::{AtFlags, OFlag, openat},
    sys::stat::Mode,
    unistd::{UnlinkatFlags, linkat, unlinkat},
};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_DRAFTS: usize = 20;
const INVALID: &str = "The task or policy is not valid for this target. Run queue draft in a terminal to see the reason.";
const FULL: &str = "There are 20 waiting drafts. The owner must import or delete some.";

fn directory(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY)
        .open(path)
}

fn open(folder: &File, name: &OsStr, directory: bool) -> Result<File> {
    let mut flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
    if directory {
        flags |= OFlag::O_DIRECTORY;
    }
    let file = File::from(openat(folder, name, flags, Mode::empty())?);
    ensure!(
        directory || file.metadata()?.is_file(),
        "expected a regular file"
    );
    Ok(file)
}

// The catalog writer resolves links. Walk that resolved path by descriptor
// so replacing a directory with a link cannot redirect either read.
fn input(path: &Path, root: &Path, parent: &Path, state: &Path) -> Result<Vec<u8>> {
    ensure!(
        (path.starts_with(root) || path.starts_with(parent))
            && !path.starts_with(state)
            && !path
                .iter()
                .any(|part| part.as_encoded_bytes().eq_ignore_ascii_case(b".git")),
        "invalid input location"
    );
    let mut folder = directory(Path::new("/"))?;
    let mut parts = path.components();
    ensure!(
        parts.next() == Some(Component::RootDir),
        "expected an absolute path"
    );
    let Some(Component::Normal(file)) = parts.next_back() else {
        anyhow::bail!("missing file")
    };
    for part in parts {
        let Component::Normal(name) = part else {
            anyhow::bail!("invalid folder")
        };
        folder = open(&folder, name, true)?;
    }
    input_bytes(open(&folder, file, false)?)
}

fn check(config: &Config, stop: &AtomicBool) -> Result<()> {
    ensure!(
        !stop.load(Ordering::Acquire),
        Refused::Evidence("Cancelled.")
    );
    ensure!(
        safety::check().is_ok() && safety::reason(config.state_dir()).is_none(),
        Refused::Evidence("The Factory is stopped.")
    );
    Ok(())
}

pub(super) fn prepare(
    config: &Config,
    path: &Path,
    args: &Value,
    stop: &AtomicBool,
    history: &mut McpDraft<'_>,
) -> Result<Value> {
    check(config, stop)?;
    let (workspace, project) = super::tools::target(args).ok_or(Refused::Evidence(INVALID))?;
    ensure!(
        config.includes_project(Some(&(workspace.clone(), project.clone()))),
        Refused::Evidence(super::tools::UNKNOWN)
    );
    let text = |key: &str| args[key].as_str().unwrap_or_default().to_owned();
    let issue = serde_json::from_value(args["issue"].clone())
        .map_err(|_| Refused::Evidence("Expected a positive issue number."))?;
    let task = TaskRef::new(text("tracker"), issue)
        .map_err(|_| Refused::Evidence("Invalid tracker name."))?;
    let spec = ExecutionSpec {
        target: Target {
            workspace,
            project: project.clone(),
            environment: text("environment"),
        },
        base: text("base"),
        scope: PathBuf::from(args["scope"].as_str().unwrap_or(".")),
        task: text("task").into(),
        policy: text("policy").into(),
        with_metaphor_brief: false,
        full: false,
    };
    let selection = spec
        .target
        .resolve(config)
        .map_err(|_| Refused::Evidence(super::tools::UNKNOWN))?;
    let (_, identity) = identify_issue(&task)
        .map_err(|_| Refused::Evidence("Check the tracker name and issue number."))?;
    let store = data::read(config)?.ok_or_else(|| anyhow::anyhow!("missing history"))?;
    let ensure_new = || -> Result<()> {
        ensure!(
            store.known_intake_run(&task, &identity)?.is_none(),
            Refused::Evidence("This issue already has a run.")
        );
        Ok(())
    };
    ensure_new()?;
    check(config, stop)?;
    let file = path.canonicalize()?;
    let parent = file.parent().ok_or(Refused::Evidence(INVALID))?;
    let state = config.state_dir().canonicalize()?;
    let mut bytes = Vec::new();
    intake::write_draft(
        &task,
        identity.clone(),
        spec,
        config,
        |path| input(path, &selection.workspace_root, parent, &state),
        &mut bytes,
    )
    .map_err(|_| Refused::Evidence(INVALID))?;
    check(config, stop)?;
    let name = save(&state.join("drafts"), &bytes, &store, history, || {
        ensure_new()?;
        check(config, stop)
    })?;
    Ok(
        json!({"name":name,"project":project,"issue":issue,"started":false,
        "note":"Nothing has started. The owner must read the file and import it."}),
    )
}

fn files(path: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in path.read_dir()? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn existing(folder: &File, path: &Path) -> Result<Vec<u8>> {
    let file = open(
        folder,
        path.file_name()
            .ok_or_else(|| anyhow::anyhow!("missing name"))?,
        false,
    )?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.mode() & 0o777 == 0o600 && metadata.nlink() == 1,
        "not a private draft"
    );
    input_bytes(file)
}

fn save(
    path: &Path,
    bytes: &[u8],
    store: &Store,
    history: &mut McpDraft<'_>,
    check: impl Fn() -> Result<()>,
) -> Result<String> {
    if let Err(error) = fs::DirBuilder::new().mode(0o700).create(path)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error.into());
    }
    let folder = directory(path)?;
    folder.lock()?;
    ensure!(
        folder.metadata()?.mode() & 0o777 == 0o700,
        "draft folder must be private"
    );
    check()?;
    let mut waiting = 0;
    for candidate in files(path)? {
        if let Ok(content) = existing(&folder, &candidate) {
            if content == bytes
                && let Some(name) = candidate.file_name().and_then(OsStr::to_str)
            {
                return Ok(name.into());
            }
            if intake::describe(&content, Some(store)).is_ok_and(|row| row["has_run"] == true) {
                continue;
            }
        }
        waiting += 1;
    }
    ensure!(waiting < MAX_DRAFTS, Refused::Evidence(FULL));
    check()?;
    let nonce = getrandom::u64().map_err(io::Error::other)?;
    history.create(|| publish(&folder, bytes, nonce, check))
}

// O_EXCL gives create_new semantics. linkat publishes the synced file
// without replacing any name. Both names stay relative to the locked folder.
fn publish(
    folder: &File,
    bytes: &[u8],
    nonce: u64,
    check: impl Fn() -> Result<()>,
) -> Result<String> {
    let name = format!("draft-{nonce:016x}.json");
    let temp = format!(".draft-{nonce:016x}.tmp");
    let flags =
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut file = File::from(openat(
        folder,
        temp.as_str(),
        flags,
        Mode::S_IRUSR | Mode::S_IWUSR,
    )?);
    let result = (|| -> Result<()> {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        check()?;
        linkat(
            folder,
            temp.as_str(),
            folder,
            name.as_str(),
            AtFlags::empty(),
        )?;
        Ok(())
    })();
    unlinkat(folder, temp.as_str(), UnlinkatFlags::NoRemoveDir)?;
    result?;
    folder.sync_all()?;
    Ok(name)
}

pub(crate) fn list(config: &Config, mut stdout: impl Write) -> Result<()> {
    let path = config.state_dir().join("drafts");
    let folder = match directory(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let store = data::read(config)?;
    for file in files(&path)? {
        let mut row = existing(&folder, &file)
            .and_then(|bytes| intake::describe(&bytes, store.as_ref()))
            .unwrap_or_else(|_| json!({"unreadable":true}));
        row["name"] = json!(file.file_name().unwrap_or_default().to_string_lossy());
        row["path"] = json!(file.to_string_lossy());
        write_json(&mut stdout, &row)?;
    }
    Ok(())
}
