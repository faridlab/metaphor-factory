//! Run reservations and short-lived gate permits share the Factory database.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{Inputs, MAX_INPUT_BYTES, Policy, WorkflowError};
use crate::{
    clean,
    gate_diagnostics::{GateCheck, StdoutKind},
    gate_environment::GateEnvironment,
    gates::{GateError, GateFailure, GateRecord},
    handoff::{GateOutcome, Revision},
    run::RunId,
    store::{Store, StoreError},
    supervisor::{self, ExecutionError},
};

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceLimits {
    counts: BTreeMap<String, u32>,
    min_free_disk_bytes: u64,
    pub(super) min_free_memory_bytes: u64,
}

impl super::PolicyDocument {
    pub(super) fn all_gates(&self) -> impl Iterator<Item = &crate::gates::Gate> {
        self.gates.iter().chain(
            self.integration
                .iter()
                .filter_map(|i| i.target_moved.as_ref())
                .flat_map(crate::integration::TargetMoved::rebuilds),
        )
    }
}

impl Policy {
    /// Apply operator limits without changing the approved policy bytes.
    ///
    /// # Errors
    /// Returns an error for missing or invalid resource counts.
    pub fn set_resource_limits(&mut self, limits: &ResourceLimits) -> Result<(), WorkflowError> {
        self.resource_limits = limits.clone();
        self.apply_parallel_counts();
        self.validate_resources()
    }

    pub(super) fn apply_parallel_counts(&mut self) {
        if self.document.parallel.enabled() {
            for name in self
                .document
                .all_gates()
                .flat_map(crate::gates::Gate::resources)
            {
                if name != "rust-build" {
                    self.resource_limits.counts.entry(name.clone()).or_insert(1);
                }
            }
        }
    }

    pub(super) fn validate_resources(&self) -> Result<(), WorkflowError> {
        for name in self
            .document
            .all_gates()
            .flat_map(crate::gates::Gate::resources)
        {
            if self.resource_limits.count(name) == 0 {
                return Err(WorkflowError::Resources(format!(
                    "missing positive count for {name} in resource_limits.counts"
                )));
            }
        }
        Ok(())
    }
}

pub(super) fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkflowError> {
    supervisor::check_cancel(cancel).map_err(|error| match error {
        ExecutionError::Cancelled => WorkflowError::Cancelled,
        other => StoreError::Execution(other).into(),
    })
}

#[derive(Default)]
struct Wait {
    since: Option<Instant>,
    previous: Option<String>,
}

impl Wait {
    fn pause(&mut self, store: &Store, run: RunId, reason: String) -> Result<(), StoreError> {
        self.since.get_or_insert_with(Instant::now);
        if self.previous.as_ref() != Some(&reason) {
            store.gate_event(run, "resource_wait", &reason)?;
            self.previous = Some(reason);
        }
        std::thread::sleep(Duration::from_millis(150));
        Ok(())
    }

    fn acquired(&self, store: &Store, run: RunId) -> Result<(), StoreError> {
        if let Some(since) = self.since {
            store.gate_checkpoint(
                run,
                "resource_acquired",
                "",
                crate::store::StepResult {
                    result: None,
                    duration_ms: i64::try_from(since.elapsed().as_millis()).ok(),
                },
                None,
            )?;
        }
        Ok(())
    }
}

impl ResourceLimits {
    pub(crate) fn check_disk(&self, root: &Path) -> Result<(), WorkflowError> {
        if free_disk(root)? < u128::from(self.min_free_disk_bytes) {
            return Err(WorkflowError::Resources(
                "minimum free disk space for gate worktrees".into(),
            ));
        }
        Ok(())
    }

    fn count(&self, name: &str) -> u32 {
        let configured = self.counts.get(name).copied();
        if name == "rust-build" {
            configured.unwrap_or(3).min(3)
        } else {
            configured.unwrap_or_default()
        }
    }

    pub(super) fn run<T>(
        &self,
        store: &Store,
        run: RunId,
        names: &[String],
        cancel: &AtomicBool,
        execute: impl FnOnce() -> Result<T, WorkflowError>,
    ) -> Result<T, WorkflowError> {
        let mut wait = Wait::default();
        loop {
            check_cancel(cancel)?;
            let Some(reason) = self.try_take(store, run, names)? else {
                break;
            };
            wait.pause(store, run, reason)?;
        }
        let result = wait
            .acquired(store, run)
            .map_err(WorkflowError::from)
            .and_then(|()| execute());
        if !names.is_empty() && !result.as_ref().is_err_and(WorkflowError::unconfirmed_stop) {
            release(store, run)
                .map_err(|error| StoreError::Resources(run.get(), error.to_string()))?;
        }
        result
    }

    fn try_take(
        &self,
        store: &Store,
        run: RunId,
        names: &[String],
    ) -> Result<Option<String>, WorkflowError> {
        if self.min_free_disk_bytes > 0 {
            let available = free_disk(store.state_dir()?)?;
            if available < u128::from(self.min_free_disk_bytes) {
                return Ok(Some("minimum free disk space".into()));
            }
        }
        if self.min_free_memory_bytes > 0
            && free_memory().is_some_and(|bytes| bytes < self.min_free_memory_bytes)
        {
            return Ok(Some("minimum free memory".into()));
        }
        if names.is_empty() {
            return Ok(None);
        }
        let tx = Transaction::new_unchecked(&store.connection, TransactionBehavior::Immediate)
            .map_err(StoreError::from)?;
        for name in names {
            let used: u32 = tx
                .query_row(
                    "SELECT count(*) FROM gate_resources WHERE name=?1",
                    [name],
                    |row| row.get(0),
                )
                .map_err(StoreError::from)?;
            if used >= self.count(name) {
                return Ok(Some(format!("shared resource {name} at capacity")));
            }
        }
        for name in names {
            tx.execute(
                "INSERT INTO gate_resources(name,run_id) VALUES (?1,?2)",
                (name, run.get()),
            )
            .map_err(StoreError::from)?;
        }
        tx.commit().map_err(StoreError::from)?;
        Ok(None)
    }
}

fn release(store: &Store, run: RunId) -> Result<usize, StoreError> {
    Ok(store
        .connection
        .execute("DELETE FROM gate_resources WHERE run_id=?1", [run.get()])?)
}

pub(crate) fn free_disk(path: &Path) -> io::Result<u128> {
    let disk = nix::sys::statvfs::statvfs(path).map_err(io::Error::from)?;
    Ok(u128::from(disk.blocks_available()) * u128::from(disk.fragment_size()))
}

#[cfg(target_os = "linux")]
pub(crate) fn free_memory() -> Option<u64> {
    fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(target_os = "macos")]
pub(crate) fn free_memory() -> Option<u64> {
    let _scope = crate::safety::install(None);
    let mut command = Command::new("/usr/bin/vm_stat");
    command.env_clear();
    let output =
        supervisor::capture(command, Duration::from_secs(2), &AtomicBool::new(false)).ok()?;
    let text = std::str::from_utf8(&output.stdout).ok()?;
    let page = text
        .split_once("page size of ")?
        .1
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    let pages = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key))?
            .trim()
            .trim_end_matches('.')
            .parse::<u64>()
            .ok()
    };
    page.checked_mul(pages("Pages free:")?.checked_add(pages("Pages inactive:")?)?)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn free_memory() -> Option<u64> {
    None
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pool {
    first_port: u16,
    ports_per_slot: u16,
    count: u16,
    prepare: Option<Hook>,
    remove: Option<Hook>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hook {
    program: PathBuf,
    args: Vec<String>,
    environment_variables: GateEnvironment,
}

const VARIABLES: [&str; 6] = [
    "FACTORY_PORT_START",
    "FACTORY_PORT_END",
    "FACTORY_DB_PREFIX",
    "FACTORY_CACHE_DIR",
    "FACTORY_TEMP_DIR",
    "FACTORY_COMPOSE_PROJECT",
];

#[derive(Serialize)]
pub(crate) struct SlotPlan<'a> {
    first_port: u16,
    ports_per_slot: u16,
    count: u16,
    prepare: Option<&'a [String]>,
    remove: Option<&'a [String]>,
}

pub(super) fn port_free(port: u16) -> bool {
    // A wildcard listener can coexist with a loopback bind on macOS.
    // Drop each probe before testing the next address on the same port.
    [
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ]
    .into_iter()
    .all(|address| match TcpListener::bind((address, port)) {
        Ok(_) => true,
        Err(error) => {
            address.is_ipv6()
                && matches!(
                    error.raw_os_error(),
                    Some(nix::libc::EAFNOSUPPORT | nix::libc::EADDRNOTAVAIL)
                )
        }
    })
}

impl Pool {
    pub(crate) fn plan(&self) -> SlotPlan<'_> {
        SlotPlan {
            first_port: self.first_port,
            ports_per_slot: self.ports_per_slot,
            count: self.count,
            prepare: self
                .prepare
                .as_ref()
                .map(|hook| hook.environment_variables.names()),
            remove: self
                .remove
                .as_ref()
                .map(|hook| hook.environment_variables.names()),
        }
    }

    pub(super) fn needs_policy(&self) -> bool {
        self.remove.is_some()
    }

    pub(super) fn validate(&self) -> Result<(), WorkflowError> {
        let size = u32::from(self.count) * u32::from(self.ports_per_slot);
        if self.first_port == 0 || size == 0 || u32::from(self.first_port) + size > 65536 {
            return Err(WorkflowError::Resources("invalid slot port range".into()));
        }
        for hook in self.prepare.iter().chain(&self.remove) {
            let names = hook.environment_variables.names();
            if !hook.program.is_absolute()
                || hook.program.as_os_str().as_encoded_bytes().contains(&0)
                || hook.args.iter().any(|arg| arg.contains('\0'))
                || !hook.environment_variables.valid()
                || names.iter().any(|name| !VARIABLES.contains(&name.as_str()))
                || !names.iter().any(|name| {
                    matches!(
                        name.as_str(),
                        "FACTORY_DB_PREFIX" | "FACTORY_COMPOSE_PROJECT"
                    )
                })
            {
                return Err(WorkflowError::Resources("slot commands need an absolute program and named slot variables including the database or Compose mark".into()));
            }
        }
        Ok(())
    }

    fn available(
        &self,
        tx: &Transaction<'_>,
        cancel: &AtomicBool,
    ) -> Result<Option<(u16, u16)>, WorkflowError> {
        let mut overlaps = tx
            .prepare(
                "SELECT EXISTS(SELECT 1 FROM run_slots WHERE first_port <= ?2 AND last_port >= ?1)",
            )
            .map_err(StoreError::from)?;
        'ranges: for index in 0..self.count {
            check_cancel(cancel)?;
            let first = self.first_port + index * self.ports_per_slot;
            let last = first + (self.ports_per_slot - 1);
            if overlaps
                .query_row((first, last), |row| row.get::<_, bool>(0))
                .map_err(StoreError::from)?
            {
                continue;
            }
            for port in first..=last {
                check_cancel(cancel)?;
                if !port_free(port) {
                    continue 'ranges;
                }
            }
            return Ok(Some((first, last)));
        }
        Ok(None)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Slot {
    mark: String,
    first: u16,
    last: u16,
    cache: PathBuf,
    temp: PathBuf,
    identities: [Option<String>; 2],
    base: Revision,
    environment: String,
    policy: String,
    removal_policy: Option<PathBuf>,
}

pub(super) fn mark(store: &Store, run: RunId) -> Result<String, StoreError> {
    let nonce: String = store.connection.query_row(
        "SELECT nonce FROM slot_store WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    if nonce.len() != 24
        || !nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(StoreError::Resources(
            run.get(),
            "invalid store identity".into(),
        ));
    }
    Ok(format!("mf{nonce}_{}", run.get()))
}

impl Slot {
    pub(super) fn port(&self) -> u16 {
        self.first
    }
    pub(crate) fn variables(&self) -> impl Iterator<Item = (&'static str, OsString)> {
        let values = [
            OsString::from(self.first.to_string()),
            OsString::from(self.last.to_string()),
            OsString::from(format!("{}_", self.mark)),
            self.cache.clone().into_os_string(),
            self.temp.clone().into_os_string(),
            OsString::from(self.mark.as_str()),
        ];
        VARIABLES.into_iter().zip(values)
    }

    fn acquire(
        store: &Store,
        run: RunId,
        policy: &Policy,
        base: &Revision,
        environment: &str,
        cancel: &AtomicBool,
    ) -> Result<Self, WorkflowError> {
        let pool = policy.document.slot.as_ref().ok_or(WorkflowError::Policy)?;
        if pool.needs_policy() && policy.origin.is_none() {
            return Err(WorkflowError::Resources(
                "bind the policy path before reserving a slot".into(),
            ));
        }
        let root = state(store)?;
        let mark = mark(store, run)?;
        let mut wait = Wait::default();
        let mut slot = loop {
            check_cancel(cancel)?;
            let tx = Transaction::new_unchecked(&store.connection, TransactionBehavior::Immediate)
                .map_err(StoreError::from)?;
            if let Some((first, last)) = pool.available(&tx, cancel)? {
                let slot = Self {
                    cache: root.join(format!("{mark}-cache")),
                    temp: root.join(format!("{mark}-temp")),
                    mark,
                    first,
                    last,
                    identities: [None, None],
                    base: base.clone(),
                    environment: environment.to_owned(),
                    policy: policy.digest.clone(),
                    removal_policy: None,
                };
                tx.execute(
                    "INSERT INTO run_slots VALUES (?1,?2,?3,?4)",
                    params![run.get(), first, last, serde_json::to_string(&slot)?],
                )
                .map_err(StoreError::from)?;
                tx.commit().map_err(StoreError::from)?;
                break slot;
            }
            drop(tx);
            wait.pause(store, run, "no free slot port range".into())?;
        };
        wait.acquired(store, run)?;
        for (index, path) in [&slot.cache, &slot.temp].into_iter().enumerate() {
            DirBuilder::new().mode(0o700).create(path)?;
            slot.identities[index] = Some(clean::identity(&fs::symlink_metadata(path)?));
            slot.save(store, run)?;
        }
        // Arm removal before starting any command that could create external data.
        if pool.needs_policy() {
            slot.removal_policy.clone_from(&policy.origin);
            slot.save(store, run)?;
        }
        if let Some(hook) = &pool.prepare {
            slot.invoke(hook, "slot-prepare", &root, run, policy, cancel)?;
        }
        Ok(slot)
    }

    fn save(&self, store: &Store, run: RunId) -> Result<(), WorkflowError> {
        store
            .connection
            .execute(
                "UPDATE run_slots SET record=?2 WHERE run_id=?1",
                (run.get(), serde_json::to_string(self)?),
            )
            .map_err(StoreError::from)?;
        Ok(())
    }

    fn invoke(
        &self,
        hook: &Hook,
        name: &str,
        root: &Path,
        run: RunId,
        policy: &Policy,
        cancel: &AtomicBool,
    ) -> Result<(), WorkflowError> {
        let artifacts = root.join(format!("artifacts/run-{}", run.get()));
        for directory in [root.join("artifacts"), artifacts.clone()] {
            if !fs::symlink_metadata(directory)?.is_dir() {
                return Err(GateError::ArtifactPath.into());
            }
        }
        let scanner = policy.scanner(root);
        scanner.check("slot environment", &self.environment)?;
        scanner.check("slot command", &hook.program.to_string_lossy())?;
        for arg in &hook.args {
            scanner.check("slot command", arg)?;
        }
        let mut command = Command::new(&hook.program);
        command.current_dir("/").args(&hook.args);
        let names = hook.environment_variables.apply_slot(&mut command, self);
        let check = GateCheck::run(
            command,
            StdoutKind::Diagnostic,
            Duration::from_secs(policy.document.timeout_seconds),
            cancel,
            scanner,
        );
        let (outcome, reason) = match &check.status {
            Ok(status) if status.success() => (GateOutcome::Passed, None),
            Ok(_) => (GateOutcome::Failed, Some(GateFailure::ExitNonzero)),
            Err(error) => (GateOutcome::Unavailable, Some(GateFailure::from(error))),
        };
        if let Err(error @ ExecutionError::Cleanup { .. }) = check.status {
            return Err(GateError::Execution(error).into());
        }
        let mut receipt = GateRecord::from_check(
            name.to_owned(),
            self.base.clone(),
            &self.environment,
            outcome,
            None,
            reason,
            check,
        )?
        .with_environment_variables(names);
        receipt.bind_policy(&self.policy);
        receipt.persist(&artifacts.join(format!("{name}.json")))?;
        if receipt.cancelled() {
            return Err(WorkflowError::Cancelled);
        }
        if outcome != GateOutcome::Passed {
            return Err(WorkflowError::GateHeld(name.into()));
        }
        Ok(())
    }
}

pub(super) fn with_slot<T>(
    store: &Store,
    input: &Inputs<'_>,
    cancel: &AtomicBool,
    execute: impl FnOnce(Option<&Slot>) -> Result<T, WorkflowError>,
) -> Result<T, WorkflowError> {
    if input.policy.document.slot.is_none() {
        return execute(None);
    }
    store.ensure_resources_released(input.run)?;
    let result = Slot::acquire(
        store,
        input.run,
        input.policy,
        input.expected_base,
        input.environment,
        cancel,
    )
    .and_then(|slot| execute(Some(&slot)));
    // A process group that could still be running keeps its full reservation.
    if !result.as_ref().is_err_and(WorkflowError::unconfirmed_stop)
        && let Err(error) = cleanup(store, input.run, Some(input.policy))
    {
        // Report cleanup independently so neither the review nor the original
        // failure is lost, even if writing the progress event also fails.
        let message = format!("Slot cleanup pending. {error}");
        let _ = store.gate_event(input.run, "slot_cleanup_pending", &message);
        crate::commands::diagnostic(message);
    }
    result
}

pub(super) fn state(store: &Store) -> Result<PathBuf, WorkflowError> {
    let root = store.state_dir()?;
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(WorkflowError::Resources("unsafe state directory".into()));
    }
    Ok(root.canonicalize()?)
}

impl Store {
    pub(crate) fn ensure_resources_released(&self, run: RunId) -> Result<(), StoreError> {
        let version = crate::store::schema_version(&self.connection)?;
        if version >= crate::store::MIGRATIONS_VERSION
            && self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM migration_databases WHERE run_id=?1)",
                [run.get()],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(StoreError::Resources(
                run.get(),
                "migration database cleanup pending".into(),
            ));
        }
        if version >= crate::store::SLOT_VERSION
            && self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM run_slots WHERE run_id=?1)
             OR EXISTS(SELECT 1 FROM gate_resources WHERE run_id=?1)",
                [run.get()],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(StoreError::Resources(run.get(), "cleanup pending".into()));
        }
        Ok(())
    }
}

pub(crate) fn cleanup(
    store: &Store,
    run: RunId,
    policy: Option<&Policy>,
) -> Result<bool, StoreError> {
    let database = super::migrations::cleanup(store, run, policy)?;
    let released = release(store, run)?;
    let Some((first, last, record)) = store
        .connection
        .query_row(
            "SELECT first_port,last_port,record FROM run_slots WHERE run_id=?1",
            [run.get()],
            |row| {
                Ok((
                    row.get::<_, u16>(0)?,
                    row.get::<_, u16>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(database || released != 0);
    };
    let remove = || -> Result<(), WorkflowError> {
        let mut slot: Slot = serde_json::from_str(&record)?;
        let root = state(store)?;
        let expected = mark(store, run)?;
        if slot.mark != expected || slot.first != first || slot.last != last {
            return Err(WorkflowError::Resources(
                "slot does not match this run".into(),
            ));
        }
        for (path, suffix) in [(&slot.cache, "cache"), (&slot.temp, "temp")] {
            if *path != root.join(format!("{expected}-{suffix}")) {
                return Err(WorkflowError::SlotFolder(
                    path.clone(),
                    io::Error::other("path does not match this run"),
                ));
            }
        }
        slot.remove(store, run, &root, policy)
    };
    remove().map_err(|error| StoreError::Resources(run.get(), error.to_string()))?;
    store
        .connection
        .execute("DELETE FROM run_slots WHERE run_id=?1", [run.get()])?;
    Ok(true)
}

impl Slot {
    fn remove(
        &mut self,
        store: &Store,
        run: RunId,
        root: &Path,
        policy: Option<&Policy>,
    ) -> Result<(), WorkflowError> {
        self.verify_folders()?;
        self.remove_external(store, run, root, policy)?;
        self.verify_folders()?;
        for (path, identity) in [&self.cache, &self.temp].into_iter().zip(&self.identities) {
            // A crash between mkdir and saving the identity can leave an unused
            // directory. Never recurse without the saved device and inode.
            let removed = if identity.is_some() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_dir(path)
            };
            if let Err(error) = removed
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(WorkflowError::SlotFolder(path.clone(), error));
            }
        }
        Ok(())
    }

    fn verify_folders(&self) -> Result<(), WorkflowError> {
        for (path, expected) in [&self.cache, &self.temp].into_iter().zip(&self.identities) {
            let meta = match fs::symlink_metadata(path) {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(WorkflowError::SlotFolder(path.clone(), error)),
            };
            let recognized = match expected {
                Some(identity) => clean::identity(&meta) == *identity,
                None => meta.uid() == nix::unistd::geteuid().as_raw(),
            };
            if !meta.is_dir() || !recognized {
                return Err(WorkflowError::SlotFolder(
                    path.clone(),
                    io::Error::other("unexpected directory type, identity or owner"),
                ));
            }
        }
        Ok(())
    }

    fn remove_external(
        &mut self,
        store: &Store,
        run: RunId,
        root: &Path,
        policy: Option<&Policy>,
    ) -> Result<(), WorkflowError> {
        if let Some(path) = &self.removal_policy {
            crate::safety::check()?;
            // Recovery reads the approved policy again. Never run a command from a cleanup record.
            let restored;
            let policy = if let Some(policy) = policy {
                policy
            } else {
                restored = recovery_policy(path, store, run)?;
                &restored
            };
            if policy.digest != self.policy {
                return Err(WorkflowError::Resources(
                    "restore the original removal policy".into(),
                ));
            }
            let hook = policy
                .document
                .slot
                .as_ref()
                .and_then(|pool| pool.remove.as_ref())
                .ok_or(WorkflowError::Policy)?;
            self.invoke(
                hook,
                "slot-remove",
                root,
                run,
                policy,
                &AtomicBool::new(false),
            )?;
            self.removal_policy = None;
            self.save(store, run)?;
        }
        Ok(())
    }
}

pub(super) fn recovery_policy(
    path: &Path,
    store: &Store,
    run: RunId,
) -> Result<Policy, WorkflowError> {
    let mut bytes = Vec::new();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(WorkflowError::Policy);
    }
    file.take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    Policy::for_cleanup(&bytes, store, run)
}

// Keep the reservation for recovery if process cleanup could not be confirmed.
const LOCAL_MODEL: &str = "local-model";

pub(crate) struct ModelPermit<'a> {
    store: &'a Store,
    run: RunId,
    pub(crate) retain: bool,
}

impl Drop for ModelPermit<'_> {
    fn drop(&mut self) {
        if !self.retain {
            let _ = self.store.connection.execute(
                "DELETE FROM gate_resources WHERE name=?1 AND run_id=?2",
                (LOCAL_MODEL, self.run.get()),
            );
        }
    }
}

pub(crate) fn local_permit(store: &Store, run: RunId) -> Result<ModelPermit<'_>, StoreError> {
    let mut limits = ResourceLimits::default();
    limits.counts.insert(LOCAL_MODEL.to_owned(), 1);
    let busy = limits
        .try_take(store, run, &[LOCAL_MODEL.to_owned()])
        .map_err(|error| StoreError::Resources(run.get(), error.to_string()))?;
    if busy.is_some() {
        return Err(
            ExecutionError::Protocol(crate::provider::ProviderError::InvalidField(
                "local model slot busy",
            ))
            .into(),
        );
    }
    Ok(ModelPermit {
        store,
        run,
        retain: false,
    })
}

// Standalone compatibility checks have no run ID. Serialize them with real
// attempts in the same state directory as well.
pub(crate) fn lock_model(
    state: Option<&Path>,
) -> Result<crate::store::LocalLease, crate::provider::ProviderError> {
    let directory = state.map_or_else(std::env::temp_dir, Path::to_path_buf);
    let unavailable = crate::provider::ProviderError::InvalidField("local model slot unavailable");
    fs::create_dir_all(&directory)
        .map_err(|_| crate::provider::ProviderError::InvalidField("local model state directory"))?;
    let name = format!("factory-local-model-{}.lock", nix::unistd::geteuid());
    crate::store::LocalLease::open(&directory.join(name)).map_err(|_| unavailable)
}

#[cfg(test)]
#[path = "slots_tests.rs"]
mod tests;
