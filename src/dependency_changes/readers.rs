//! Extract only declared dependencies, lock entries and visible script signals.
//! Missing required fields or unfamiliar shapes must lead to an owner check.
use serde_json::Value;

use super::{Package, Snapshot};

pub(super) fn parse(name: &str, value: &Value) -> Option<Snapshot> {
    value.as_object()?;
    let mut snapshot = Snapshot::default();
    match name {
        "package.json" => {
            declarations(
                &mut snapshot,
                value,
                &[
                    "dependencies",
                    "devDependencies",
                    "optionalDependencies",
                    "peerDependencies",
                ],
            )?;
            controls(
                &mut snapshot,
                value,
                &[
                    "overrides",
                    "resolutions",
                    "pnpm",
                    "workspaces",
                    "publishConfig",
                ],
            )?;
        }
        "composer.json" => {
            declarations(&mut snapshot, value, &["require", "require-dev"])?;
            controls(&mut snapshot, value, &["repositories", "config", "type"])?;
        }
        "package-lock.json" | "npm-shrinkwrap.json" => npm_lock(&mut snapshot, value)?,
        "composer.lock" => composer_lock(&mut snapshot, value)?,
        "Cargo.toml" => cargo_manifest(&mut snapshot, value)?,
        "Cargo.lock" => cargo_lock(&mut snapshot, value)?,
        "pnpm-lock.yaml" => pnpm_lock(&mut snapshot, value)?,
        _ => return None,
    }
    Some(snapshot)
}

fn controls(snapshot: &mut Snapshot, value: &Value, keys: &[&str]) -> Option<()> {
    if let Some(scripts) = value.get("scripts") {
        for (key, script) in scripts.as_object()? {
            snapshot
                .controls
                .insert(format!("script {key}"), script.clone());
        }
    }
    for &key in keys {
        if let Some(setting) = value.get(key) {
            let label = if key == "repositories" {
                "source repositories"
            } else {
                key
            };
            snapshot.controls.insert(label.into(), setting.clone());
        }
    }
    Some(())
}

fn declarations(snapshot: &mut Snapshot, value: &Value, keys: &[&str]) -> Option<()> {
    for &key in keys {
        if let Some(section) = value.get(key) {
            for (name, spec) in section.as_object()? {
                let version = spec.as_str()?;
                let source = if version.contains(':')
                    || version.starts_with(['/', '.'])
                    || version.contains('/')
                {
                    version.to_owned()
                } else {
                    String::new()
                };
                snapshot.insert(
                    name,
                    Package {
                        version: version.into(),
                        source,
                        options: key.into(),
                        ..Package::default()
                    },
                )?;
            }
        }
    }
    Some(())
}

fn script_flags(entry: &Value) -> Option<String> {
    let mut flags = Vec::new();
    for key in ["hasInstallScript", "requiresBuild"] {
        if let Some(flag) = entry.get(key)
            && flag.as_bool()?
        {
            flags.push(key);
        }
    }
    Some(flags.join(", "))
}

fn metadata(entry: &Value) -> String {
    let mut fields = Vec::new();
    for (key, label) in [
        ("license", "licence"),
        ("time", "release time"),
        ("maintainers", "maintainers"),
        ("abandoned", "abandoned"),
        ("advisories", "known faults"),
    ] {
        if let Some(value) = entry.get(key) {
            fields.push(format!("{label} {value}"));
        }
    }
    fields.join(", ")
}

fn npm_lock(snapshot: &mut Snapshot, value: &Value) -> Option<()> {
    if !matches!(value["lockfileVersion"].as_u64()?, 2 | 3) {
        return None;
    }
    for (path, entry) in value["packages"].as_object()? {
        entry.as_object()?;
        if path.is_empty() {
            for key in ["hasInstallScript", "requiresBuild"] {
                if let Some(flag) = entry.get(key) {
                    snapshot.controls.insert(key.into(), flag.clone());
                }
            }
            continue;
        }
        let installed = path
            .rsplit_once("node_modules/")
            .map_or(path.as_str(), |(_, name)| name);
        let name = entry["name"].as_str().unwrap_or(installed);
        let link = entry["link"] == true;
        let version = if link {
            "link"
        } else {
            entry["version"].as_str()?
        };
        let resolved = match entry.get("resolved") {
            Some(url) => url.as_str()?,
            None if link => return None,
            None => "",
        };
        let source = if link {
            format!("path:{resolved}")
        } else {
            resolved.to_owned()
        };
        snapshot.insert(
            name,
            Package {
                version: version.into(),
                source,
                checksum: entry["integrity"].as_str().map(str::to_owned),
                scripts: script_flags(entry)?,
                metadata: metadata(entry),
                options: entry.clone(),
            },
        )?;
    }
    Some(())
}

fn composer_lock(snapshot: &mut Snapshot, value: &Value) -> Option<()> {
    if value.get("lockfileVersion").is_some() {
        return None;
    }
    value.get("packages")?;
    for key in ["packages", "packages-dev"] {
        let Some(packages) = value.get(key) else {
            continue;
        };
        for entry in packages.as_array()? {
            let mut scripts = Vec::new();
            if entry["type"] == "composer-plugin" {
                scripts.push("composer-plugin");
            }
            if let Some(commands) = entry.get("scripts") {
                scripts.extend(commands.as_object()?.keys().map(String::as_str));
            }
            let mut sources = Vec::new();
            for field in ["source", "dist"] {
                if let Some(source) = entry.get(field) {
                    sources.push(format!(
                        "{}:{}",
                        source["type"].as_str()?,
                        source["url"].as_str()?
                    ));
                }
            }
            snapshot.insert(
                entry["name"].as_str()?,
                Package {
                    version: entry["version"].as_str()?.into(),
                    source: sources.join(", "),
                    checksum: entry["dist"]["shasum"].as_str().map(str::to_owned),
                    scripts: scripts.join(", "),
                    metadata: metadata(entry),
                    options: entry.clone(),
                },
            )?;
        }
    }
    Some(())
}

fn cargo_manifest(snapshot: &mut Snapshot, value: &Value) -> Option<()> {
    cargo_sections(snapshot, value, "")?;
    if let Some(workspace) = value.get("workspace") {
        cargo_sections(snapshot, workspace, "workspace")?;
    }
    if let Some(targets) = value.get("target") {
        for (target, section) in targets.as_object()? {
            cargo_sections(snapshot, section, target)?;
        }
    }
    if let Some(build) = value["package"].get("build") {
        snapshot
            .controls
            .insert("Cargo build script".into(), build.clone());
    }
    controls(snapshot, value, &["patch", "replace"])
}

fn cargo_sections(snapshot: &mut Snapshot, table: &Value, scope: &str) -> Option<()> {
    table.as_object()?;
    for key in [
        "dependencies",
        "dev-dependencies",
        "build-dependencies",
        "dev_dependencies",
        "build_dependencies",
    ] {
        let Some(section) = table.get(key) else {
            continue;
        };
        for (alias, spec) in section.as_object()? {
            let name = spec["package"].as_str().unwrap_or(alias);
            let mut source = String::new();
            for key in ["git", "path", "registry", "registry-index"] {
                if let Some(value) = spec.get(key) {
                    source = format!("{key}:{}", value.as_str()?);
                    break;
                }
            }
            let version = spec
                .as_str()
                .or_else(|| spec["version"].as_str())
                .or_else(|| (spec["workspace"] == true).then_some("workspace"))
                .or_else(|| (!source.is_empty()).then_some("unknown"))?;
            snapshot.insert(
                name,
                Package {
                    version: version.into(),
                    source,
                    options: serde_json::json!([scope, key, alias, spec]),
                    ..Package::default()
                },
            )?;
        }
    }
    Some(())
}

fn cargo_lock(snapshot: &mut Snapshot, value: &Value) -> Option<()> {
    if let Some(version) = value.get("version")
        && !matches!(version.as_u64()?, 1..=4)
    {
        return None;
    }
    for entry in value["package"].as_array()? {
        snapshot.insert(
            entry["name"].as_str()?,
            Package {
                version: entry["version"].as_str()?.into(),
                source: entry["source"].as_str().unwrap_or("path:local").to_owned(),
                checksum: entry["checksum"].as_str().map(str::to_owned),
                ..Package::default()
            },
        )?;
    }
    Some(())
}

fn pnpm_lock(snapshot: &mut Snapshot, value: &Value) -> Option<()> {
    if value["lockfileVersion"] != "9.0" {
        return None;
    }
    for key in value.as_object()?.keys() {
        if !matches!(
            key.as_str(),
            "lockfileVersion"
                | "settings"
                | "importers"
                | "packages"
                | "snapshots"
                | "overrides"
                | "patchedDependencies"
                | "catalogs"
        ) {
            return None;
        }
    }
    controls(
        snapshot,
        value,
        &["settings", "overrides", "patchedDependencies", "catalogs"],
    )?;
    for key in ["settings", "importers", "snapshots"] {
        if let Some(section) = value.get(key) {
            section.as_object()?;
        }
    }
    // pnpm omits both package maps before the first install.
    if value.get("packages").is_none()
        && value.get("snapshots").is_none()
        && value["importers"]
            .as_object()?
            .values()
            .all(|entry| entry.as_object().is_some_and(serde_json::Map::is_empty))
    {
        return Some(());
    }
    let packages = value["packages"].as_object()?;
    let mut builds = std::collections::BTreeMap::new();
    if let Some(entries) = value.get("snapshots") {
        for (id, entry) in entries.as_object()? {
            entry.as_object()?;
            let flags = script_flags(entry)?;
            if !flags.is_empty() {
                let package = id.split('(').next()?;
                packages.get(package)?;
                builds.insert(package, flags);
            }
        }
    }
    for (id, entry) in packages {
        entry.as_object()?;
        let (name, version) = id.rsplit_once('@')?;
        if name.is_empty() || version.is_empty() || name.contains('(') {
            return None;
        }
        if let Some(resolution) = entry.get("resolution") {
            resolution.as_object()?;
        }
        let resolution = &entry["resolution"];
        let source = if let Some(url) = resolution.get("tarball") {
            url.as_str()?.to_owned()
        } else if let Some(directory) = resolution.get("directory") {
            format!("path:{}", directory.as_str()?)
        } else if let Some(repo) = resolution.get("repo") {
            format!("git:{}", repo.as_str()?)
        } else if let Some(registry) = resolution.get("registry") {
            format!("registry:{}", registry.as_str()?)
        } else if version.starts_with("file:") || version.starts_with("link:") {
            version.to_owned()
        } else {
            String::new()
        };
        snapshot.insert(
            name,
            Package {
                version: version.into(),
                source,
                checksum: resolution["integrity"].as_str().map(str::to_owned),
                scripts: [
                    script_flags(entry)?,
                    builds.remove(id.as_str()).unwrap_or_default(),
                ]
                .into_iter()
                .filter(|flags| !flags.is_empty())
                .collect::<Vec<_>>()
                .join(", "),
                metadata: metadata(entry),
                options: entry.clone(),
            },
        )?;
    }
    Some(())
}
