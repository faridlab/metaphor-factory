//! Resolve references only. Credential contents belong to the provider CLI.
use super::checkout::overlap;
use super::{
    Connection, Context, Path, PathBuf, Result, Serialize, Store, ensure, json, overview,
    schema_version,
};
use crate::{run::RunId, store::SIGN_INS_VERSION};
use std::{collections::BTreeMap, os::unix::fs::MetadataExt, sync::Arc};

#[derive(Default, Clone)]
pub struct Account(Option<Arc<Folder>>);

struct Folder {
    path: PathBuf,
    database: PathBuf,
    space: String,
    codex: String,
    claude: String,
}

#[derive(Serialize)]
pub struct SignIn {
    pub source: &'static str,
    pub space: Option<String>,
    pub folder: Option<PathBuf>,
    pub message: String,
    pub also_used_by: Vec<String>,
}

struct Setting {
    root: PathBuf,
    identity: String,
    reference: Option<String>,
    shared: Option<String>,
}

/// A snapshot of the sign-in references for all registered spaces.
pub struct Registry {
    database: PathBuf,
    rows: BTreeMap<String, Setting>,
}

fn workspace(key: &str) -> &str {
    key.split('/').next().unwrap_or_default()
}

impl Registry {
    /// # Errors
    /// Refuses unreadable state or multiple sign-in sources for one space.
    pub fn load(store: &Store) -> Result<Self> {
        let db = &store.connection;
        let version = schema_version(db)?;
        let mut rows = BTreeMap::new();
        if version >= super::SPACES_VERSION {
            let fields = if version >= SIGN_INS_VERSION {
                "s.sign_in,c.used_space FROM spaces s
                 LEFT JOIN space_connections c ON c.workspace=s.workspace
                 AND c.user_space=s.name AND c.share_sign_in=1"
            } else {
                "NULL,NULL FROM spaces s"
            };
            let mut query = db.prepare(&format!(
                "SELECT s.workspace,s.name,s.root,s.identity,{fields}"
            ))?;
            let mut cursor = query.query([])?;
            while let Some(row) = cursor.next()? {
                let group: String = row.get(0)?;
                let key = format!("{group}/{}", row.get::<_, String>(1)?);
                let setting = Setting {
                    root: PathBuf::from(row.get::<_, String>(2)?),
                    identity: row.get(3)?,
                    reference: row.get(4)?,
                    shared: row
                        .get::<_, Option<String>>(5)?
                        .map(|name| format!("{group}/{name}")),
                };
                ensure!(
                    rows.insert(key, setting).is_none(),
                    "multiple sign-in sharing connections"
                );
            }
        }
        Ok(Self {
            database: store.path.clone(),
            rows,
        })
    }

    pub(super) fn separated(&self) -> bool {
        self.rows
            .keys()
            .next()
            .zip(self.rows.keys().next_back())
            .is_some_and(|(a, b)| workspace(a) != workspace(b))
            || self
                .rows
                .values()
                .any(|s| s.reference.is_some() || s.shared.is_some())
    }

    // Use the registered path even when the folder is missing or has unsafe permissions.
    fn selected_folder(&self, key: &str) -> Option<&Path> {
        let row = self.rows.get(key)?;
        let owner = row.shared.as_deref().unwrap_or(key);
        self.rows
            .get(owner)?
            .reference
            .as_deref()
            .filter(|p| *p != "machine")
            .map(Path::new)
    }

    /// Every registered run needs confinement if any two spaces differ on either boundary.
    #[must_use]
    pub fn requires_confinement(&self) -> bool {
        let mut keys = self.rows.keys();
        let Some(first) = keys.next() else {
            return false;
        };
        let folder = self.selected_folder(first);
        keys.any(|key| workspace(key) != workspace(first) || self.selected_folder(key) != folder)
    }

    pub fn folders(&self) -> impl Iterator<Item = &Path> {
        self.rows
            .values()
            .filter_map(|s| s.reference.as_deref())
            .filter(|p| *p != "machine")
            .map(Path::new)
    }

    fn check_machine(&self, key: &str) -> Result<()> {
        ensure!(
            !self
                .rows
                .iter()
                .any(|(other, row)| workspace(other) != workspace(key)
                    && row.reference.as_deref() == Some("machine")),
            "Only one workspace may use the machine sign-in. Set a private folder for {key}."
        );
        Ok(())
    }

    fn validate(&self, key: &str, path: &Path) -> Result<()> {
        for (other, s) in &self.rows {
            ensure!(!overlap(&s.root, path), "sign-in and checkout overlap");
            if other != key
                && let Some(folder) = s.reference.as_deref().filter(|r| *r != "machine")
            {
                ensure!(!overlap(Path::new(folder), path), "sign-in folders overlap");
            }
        }
        validate(
            path,
            self.database.parent().context("missing state folder")?,
        )
    }

    fn resolve(&self, key: &str) -> Result<Account> {
        let row = self.rows.get(key).context("unknown space")?;
        let owner = row.shared.as_deref().unwrap_or(key);
        let reference = if row.shared.is_some() {
            let target = self.rows.get(owner).context("missing sign-in source")?;
            ensure!(
                row.reference.is_none() && target.shared.is_none() && target.reference.is_some(),
                "{key} needs {owner} to have its own sign-in or --machine"
            );
            target.reference.as_deref()
        } else {
            row.reference.as_deref()
        };
        match reference {
            Some("machine") => {
                self.check_machine(key)?;
                Ok(Account::default())
            }
            None => {
                ensure!(
                    !self.separated(),
                    "No sign-in for {key}. Use space sign-in {key} FOLDER or \
                     space sign-in {key} --machine (only one workspace)."
                );
                Ok(Account::default())
            }
            Some(text) => {
                let path = Path::new(text);
                self.validate(owner, path)?;
                Ok(Account(Some(Arc::new(Folder {
                    path: path.to_owned(),
                    database: self.database.clone(),
                    space: key.to_owned(),
                    codex: account_key("codex", text),
                    claude: account_key("claude", text),
                }))))
            }
        }
    }

    /// Each space, as "workspace/space", whose own or borrowed sign-in was
    /// recorded, with how it resolves now. A space left at the default is not listed.
    pub fn recorded(&self) -> impl Iterator<Item = (&str, SignIn)> {
        self.rows
            .iter()
            .filter(|(_, row)| row.reference.is_some() || row.shared.is_some())
            .map(|(key, _)| (key.as_str(), self.describe(key)))
    }

    pub(super) fn descriptions(&self) -> BTreeMap<String, SignIn> {
        let mut users: BTreeMap<Option<PathBuf>, Vec<String>> = BTreeMap::new();
        let mut result = BTreeMap::new();
        for key in self.rows.keys() {
            let info = self.describe(key);
            if info.source != "refused" {
                users
                    .entry(info.folder.clone())
                    .or_default()
                    .push(key.clone());
            }
            result.insert(key.clone(), info);
        }
        for names in users.values() {
            for key in names {
                if let Some(info) = result.get_mut(key) {
                    info.also_used_by = names
                        .iter()
                        .filter(|other| *other != key)
                        .cloned()
                        .collect();
                }
            }
        }
        result
    }

    fn describe(&self, key: &str) -> SignIn {
        let shared = self.rows.get(key).and_then(|s| s.shared.clone());
        let owner = shared.as_deref().unwrap_or(key);
        let folder = self.selected_folder(key).map(Path::to_owned);
        let (source, message) = match self.resolve(key) {
            Err(error) => ("refused", error.to_string()),
            Ok(_) if shared.is_some() => ("shared", format!("Uses the sign-in of {owner}.")),
            Ok(_) if folder.is_some() => ("own", "Uses a private sign-in folder.".into()),
            Ok(_) => ("machine", "Uses the machine sign-in.".into()),
        };
        SignIn {
            source,
            space: Some(owner.to_owned()),
            folder,
            message,
            also_used_by: Vec::new(),
        }
    }
}

fn account_key(provider: &str, folder: &str) -> String {
    format!(
        "{provider}@{}",
        &crate::prompts::digest(folder.as_bytes())[..12]
    )
}

impl Account {
    /// # Errors
    /// Refuses unknown spaces and unsafe or ambiguous references.
    pub fn for_space(store: &Store, key: &str) -> Result<Self> {
        Registry::load(store)?.resolve(key)
    }

    /// # Errors
    /// Refuses a registered checkout without a usable sign-in.
    pub fn for_root(store: &Store, root: &Path) -> Result<Self> {
        let registry = Registry::load(store)?;
        registry
            .rows
            .iter()
            .find(|(_, s)| s.root == root)
            .map_or_else(|| Ok(Self::default()), |(key, _)| registry.resolve(key))
    }

    /// # Errors
    /// Refuses conflicting evidence about the run's checkout.
    pub fn for_run(store: &Store, id: RunId) -> Result<Self> {
        let registry = Registry::load(store)?;
        if registry.rows.is_empty() {
            return Ok(Self::default());
        }
        let run = overview::assignments(&store.connection)?
            .into_iter()
            .find(|r| r.id.get() == id.get())
            .context("unknown run")?;
        ensure!(
            !run.conflict,
            "contradictory checkout evidence for run {}",
            id.get()
        );
        registry
            .rows
            .iter()
            .find(|(_, s)| Some(&s.identity) == run.identity.as_ref())
            .map_or_else(|| Ok(Self::default()), |(key, _)| registry.resolve(key))
    }

    pub(crate) fn from_key(store: &Store, key: &str) -> Result<Self> {
        let Some((provider, _)) = key.split_once('@') else {
            return Ok(Self::default());
        };
        let registry = Registry::load(store)?;
        for (name, s) in &registry.rows {
            if let Some(text) = s.reference.as_deref().filter(|r| *r != "machine")
                && account_key(provider, text) == key
            {
                return registry.resolve(name);
            }
        }
        anyhow::bail!("sign-in no longer registered")
    }

    #[must_use]
    pub fn folder(&self) -> Option<&Path> {
        self.0.as_ref().map(|f| f.path.as_path())
    }

    pub(crate) fn key<'a>(&'a self, provider: &'a str) -> &'a str {
        match (&self.0, provider) {
            (Some(f), "codex") => &f.codex,
            (Some(f), "claude") => &f.claude,
            _ => provider,
        }
    }

    pub(super) fn current_folder(&self) -> Result<&Path> {
        let folder = self.0.as_ref().context("expected a private sign-in")?;
        let store = Store::open_for_read(&folder.database)?;
        let current = Self::for_space(&store, &folder.space)?;
        ensure!(
            current.folder() == self.folder(),
            "The sign-in changed. Repeat the command."
        );
        Ok(&folder.path)
    }

    pub(crate) fn directory(&self, name: &str) -> Result<PathBuf> {
        let path = self.current_folder()?.join(name);
        private(&path, false)?;
        Ok(path)
    }

    pub(crate) fn label(&self) -> &str {
        self.0.as_ref().map_or("machine", |f| &f.space)
    }
}

pub(super) fn private(path: &Path, file: bool) -> Result<()> {
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("Missing private path {}", path.display()))?;
    ensure!(
        (if file { meta.is_file() } else { meta.is_dir() })
            && meta.uid() == nix::unistd::geteuid().as_raw()
            && meta.mode().trailing_zeros() >= 6,
        "Expected a private {} owned by this user at {}",
        if file { "file" } else { "directory" },
        path.display()
    );
    Ok(())
}

fn homes() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        paths
            .extend([".codex", ".claude", ".config/anthropic", ".config/gh"].map(|p| home.join(p)));
    }
    for key in [
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "ANTHROPIC_CONFIG_DIR",
        "GH_CONFIG_DIR",
    ] {
        if let Some(path) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            paths.push(PathBuf::from(path));
        }
    }
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
        paths.extend([config.join("gh"), config.join("anthropic")]);
    }
    paths
}

fn location(path: &Path, state: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Use an absolute sign-in folder");
    private(path, false)?;
    ensure!(
        path.canonicalize()?.as_os_str() == path.as_os_str(),
        "Use the exact canonical folder without symlinks"
    );
    ensure!(
        !path.starts_with("/tmp")
            && !path.starts_with(Path::new("/tmp").canonicalize()?)
            && !overlap(path, &state.canonicalize()?),
        "Keep sign-ins outside /tmp and Factory state"
    );
    for ancestor in path.ancestors() {
        ensure!(
            !exists(&ancestor.join(".git"))?,
            "Keep sign-ins outside Git checkouts"
        );
    }
    Ok(())
}

fn validate(path: &Path, state: &Path) -> Result<()> {
    location(path, state)?;
    for home in homes() {
        let absolute = std::path::absolute(home)?;
        let mut resolved = absolute.as_path();
        while !resolved.try_exists()? {
            resolved = resolved.parent().context("invalid machine home")?;
        }
        let real = resolved
            .canonicalize()?
            .join(absolute.strip_prefix(resolved)?);
        ensure!(
            !overlap(path, &absolute) && !overlap(path, &real),
            "Folder overlaps a machine sign-in"
        );
    }
    Ok(())
}

pub(super) fn exists(path: &Path) -> std::io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(crate) fn probe_folders(state: &Path) -> Result<Vec<PathBuf>> {
    let Some(store) = super::read(&state.join("factory.sqlite3"))? else {
        return Ok(Vec::new());
    };
    let registry = Registry::load(&store)?;
    let mut paths = Vec::new();
    let mut any = false;
    for root in registry.folders() {
        location(root, state)?;
        any = true;
        for name in ["codex", "claude", "anthropic", "gh"] {
            let path = root.join(name);
            if exists(&path)? {
                private(&path, false)?;
                paths.push(path);
            }
        }
    }
    if any {
        for path in homes() {
            if path.try_exists()? && path.is_dir() {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

pub(super) fn check_checkout(store: &Store, root: &Path) -> Result<()> {
    ensure!(
        !Registry::load(store)?
            .folders()
            .any(|folder| overlap(root, folder)),
        "checkout and sign-in folders overlap"
    );
    Ok(())
}

fn inactive(store: &Store, registry: &Registry, key: &str, dependents: bool) -> Result<()> {
    for run in overview::assignments(&store.connection)? {
        if registry.rows.iter().any(|(name, s)| {
            (name == key || (dependents && s.shared.as_deref() == Some(key)))
                && run.identity.as_ref() == Some(&s.identity)
        }) {
            ensure!(
                !store.active_run(run.id)?,
                "Cannot change the sign-in during active run {}",
                run.id.get()
            );
        }
    }
    Ok(())
}

pub(super) fn before_removal(store: &Store, key: &str) -> Result<(Option<String>, bool)> {
    let mut registry = Registry::load(store)?;
    let borrowers = registry
        .rows
        .iter()
        .filter(|(_, row)| row.shared.as_deref() == Some(key))
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    ensure!(
        borrowers.is_empty(),
        "Cannot remove {key}. These spaces borrow its sign-in: {}. Please disconnect them first.",
        borrowers.join(", ")
    );
    let row = registry.rows.remove(key).context("unknown space")?;
    Ok((row.reference, row.shared.is_some()))
}

pub(super) fn check_connection(store: &Store, from: &str, to: &str, share: bool) -> Result<()> {
    let registry = Registry::load(store)?;
    inactive(store, &registry, from, false)?;
    if share {
        let row = registry.rows.get(from).context("unknown space")?;
        ensure!(
            row.reference.is_none()
                && row.shared.as_deref().is_none_or(|s| s == to)
                && !registry
                    .rows
                    .values()
                    .any(|s| s.shared.as_deref() == Some(from)),
            "conflicting sign-in sharing connection"
        );
        let source = registry.rows.get(to).context("unknown space")?;
        ensure!(
            source.reference.is_some() && source.shared.is_none(),
            "source needs its own folder or --machine"
        );
        registry.resolve(to)?;
    }
    Ok(())
}

pub(super) fn release(db: &Connection, previous: Option<&str>) -> Result<Option<String>> {
    let Some(path) = previous.filter(|s| *s != "machine") else {
        return Ok(None);
    };
    if !db
        .prepare("SELECT 1 FROM spaces WHERE sign_in=?1")?
        .exists([path])?
    {
        for provider in ["codex", "claude"] {
            let key = account_key(provider, path);
            db.execute(
                "UPDATE provider_waits SET ended_at=unixepoch(),granted=0,last_outcome='removed'
                 WHERE provider=?1 AND ended_at IS NULL",
                [&key],
            )?;
            db.execute("DELETE FROM provider_pauses WHERE provider=?1", [&key])?;
        }
    }
    Ok(Some(format!(
        "The folder {path} and its sign-ins are still there."
    )))
}

/// Change only the reference and record the decision in protected history.
///
/// # Errors
/// Rejects active spaces, unsafe paths and conflicting sharing arrangements.
pub fn set_sign_in(
    store: &Store,
    key: &str,
    value: Option<&str>,
    operator: &str,
) -> Result<serde_json::Value> {
    let tx = crate::history::immediate(&store.connection)?;
    let registry = Registry::load(store)?;
    inactive(store, &registry, key, true)?;
    let row = registry.rows.get(key).context("unknown space")?;
    let previous = row.reference.as_deref();
    let mut result = json!({"space":key,"sign_in":value});
    ensure!(
        row.shared.is_none(),
        "Disconnect the sharing connection first"
    );
    if let Some(text) = value {
        if text == "machine" {
            registry.check_machine(key)?;
        } else {
            super::check_text(text)?;
            registry.validate(key, Path::new(text))?;
        }
        instructions(&mut result, text);
    }
    tx.execute(
        "UPDATE spaces SET sign_in=?1 WHERE workspace||'/'||name=?2",
        (value, key),
    )?;
    if previous != value {
        result["retained"] = json!(release(&tx, previous)?);
    }
    if value.is_none() {
        let current = Registry::load(store)?.describe(key);
        result["source"] = current.source.into();
        result["message"] = current.message.into();
    }
    super::record(
        tx,
        "space-sign-in",
        operator,
        json!({"space":key,"previous":previous,"sign_in":value}),
    )?;
    Ok(result)
}

fn instructions(result: &mut serde_json::Value, text: &str) {
    if text == "machine" {
        result["commands"] = json!([
            "codex login",
            "claude auth login",
            "gh auth login --hostname github.com"
        ]);
    } else {
        result["commands"] = json!([
            login(text, "codex"),
            login(text, "claude"),
            login(text, "gh")
        ]);
        result["warning"] = concat!(
            "gh --insecure-storage keeps the token as a readable text file in this folder. ",
            "This protects it less than the system keychain. ",
            "Factory cannot verify that a keychain token belongs to this folder."
        )
        .into();
    }
}

impl SignIn {
    /// Show the owner how to sign in at the selected source of a new connection.
    #[must_use]
    pub fn setup(&self) -> serde_json::Value {
        let mut result = json!({"space":self.space});
        if self.source == "shared" {
            instructions(
                &mut result,
                self.folder
                    .as_deref()
                    .and_then(Path::to_str)
                    .unwrap_or("machine"),
            );
        }
        result
    }
}

pub(crate) fn login(path: &str, name: &str) -> String {
    let p = path.replace('\'', "'\"'\"'");
    match name {
        "codex" => format!(
            "mkdir -p -m 700 '{p}/codex' && \
             env -u OPENAI_API_KEY -u CODEX_API_KEY CODEX_HOME='{p}/codex' \
             codex -c 'cli_auth_credentials_store=\"file\"' login"
        ),
        "claude" => format!(
            "mkdir -p -m 700 '{p}/claude' '{p}/anthropic' && \
             env -u ANTHROPIC_API_KEY -u ANTHROPIC_AUTH_TOKEN -u CLAUDE_CODE_OAUTH_TOKEN \
             CLAUDE_CONFIG_DIR='{p}/claude' ANTHROPIC_CONFIG_DIR='{p}/anthropic' \
             claude auth login"
        ),
        _ => format!(
            "mkdir -p -m 700 '{p}/gh' && \
             env -u GH_TOKEN -u GITHUB_TOKEN -u GH_ENTERPRISE_TOKEN -u GITHUB_ENTERPRISE_TOKEN \
             -u GH_HOST HOME='{p}/gh' GH_CONFIG_DIR='{p}/gh' \
             gh auth login --hostname github.com --git-protocol https --insecure-storage"
        ),
    }
}

impl Account {
    #[must_use]
    pub fn valid_key(key: &str) -> bool {
        let Some((provider, suffix)) = key.split_once('@') else {
            return matches!(key, "codex" | "claude" | "generic");
        };
        matches!(provider, "codex" | "claude")
            && suffix.len() == 12
            && suffix
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }

    /// The spaces whose sign-in belongs to this stored account key.
    /// # Errors
    /// Refuses unreadable registrations.
    pub fn users(store: &Store, key: &str) -> Result<Vec<String>> {
        let registry = Registry::load(store)?;
        let provider = key.split('@').next().unwrap_or_default();
        Ok(registry
            .rows
            .keys()
            .filter(|space| {
                registry
                    .resolve(space)
                    .is_ok_and(|a| a.key(provider) == key)
            })
            .cloned()
            .collect())
    }

    /// Verify both selected CLIs before a worker or model can start.
    /// # Errors
    /// Refuses missing sign-ins and host programs with unknown credential sources.
    pub fn check_pair(
        &self,
        pair: [&crate::registry::Entry; 2],
        offline: bool,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<()> {
        use crate::{model_policy::Provider, provider::Adapter};
        let Some(folder) = self.folder() else {
            return Ok(());
        };
        for entry in pair {
            if entry.adapter == Provider::Generic {
                ensure!(
                    offline && !entry.unknown_isolation(),
                    "{} cannot isolate a generic host CLI. Use an offline worker.",
                    self.label()
                );
                continue;
            }
            let name = entry.adapter.as_str();
            entry
                .install(self)
                .probe_with_limits(std::time::Duration::from_secs(30), cancel)
                .with_context(|| {
                    format!(
                        "{} requires a {name} sign-in. Run {}",
                        self.label(),
                        login(&folder.to_string_lossy(), name)
                    )
                })?;
        }
        Ok(())
    }
}
