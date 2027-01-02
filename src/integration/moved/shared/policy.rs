use std::path::Path;

use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use serde_json::Value;

use super::super::{Gate, Operation, TargetMoved};
use crate::{dependency_changes::locks, worktree};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Lockfile,
    Generated,
    ExportList,
    Migrations,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::integration::moved) struct Rule {
    pub(super) kind: Kind,
    pub(super) paths: Vec<String>,
    #[serde(
        default,
        deserialize_with = "rebuild",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) rebuild: Option<Rebuild>,
}

// Reject even explicitly supplied defaults. Gate normally serializes some of
// these defaults, so omit them here too when round-tripping a policy.
const FORBIDDEN: [&str; 5] = [
    "baseline",
    "inputs",
    "reuse",
    "reuse_on_resume",
    "allow_sensitive",
];
pub(super) struct Rebuild(pub(super) Gate);

impl<'de> Deserialize<'de> for Rebuild {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(input)?;
        for key in FORBIDDEN {
            if value.get(key).is_some() {
                return Err(D::Error::custom(format!("rebuild cannot use {key}")));
            }
        }
        serde_json::from_value(value)
            .map(Self)
            .map_err(D::Error::custom)
    }
}

fn rebuild<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Rebuild>, D::Error> {
    Rebuild::deserialize(input).map(Some)
}

impl Serialize for Rebuild {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut value = serde_json::to_value(&self.0).map_err(serde::ser::Error::custom)?;
        if let Some(fields) = value.as_object_mut() {
            for key in FORBIDDEN {
                fields.remove(key);
            }
        }
        value.serialize(s)
    }
}

impl TargetMoved {
    pub(crate) fn rebuilds(&self) -> impl Iterator<Item = &Gate> {
        self.shared
            .iter()
            .filter_map(|r| Some(&r.rebuild.as_ref()?.0))
    }

    pub(crate) fn reserve_builds(&mut self) {
        for rule in &mut self.shared {
            if let Some(program) = &mut rule.rebuild {
                program.0.reserve_build();
            }
        }
    }
}

impl Rule {
    pub(super) fn covers(&self, name: &str) -> bool {
        self.paths.iter().any(|p| match self.kind {
            Kind::Lockfile | Kind::ExportList => p == name,
            Kind::Generated | Kind::Migrations => Path::new(name).starts_with(p),
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.paths.is_empty(),
            "each shared rule needs at least one path"
        );
        for path in &self.paths {
            let file = Path::new(path);
            ensure!(
                !path.contains('\0')
                    && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
                    && worktree::approve_path(file, &[file.to_owned()]).is_ok(),
                "shared paths must be normal relative paths outside protected directories"
            );
            let name = file
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            match self.kind {
                Kind::Lockfile => ensure!(
                    self.paths.len() == 1 && locks::supported(name),
                    "lockfile needs exactly one supported lock file"
                ),
                Kind::ExportList => ensure!(
                    !locks::supported(name)
                        && !matches!(name, "Cargo.toml" | "package.json" | "composer.json"),
                    "export_list cannot include manifests or lock files"
                ),
                _ => {}
            }
        }
        if matches!(self.kind, Kind::Migrations | Kind::ExportList) {
            ensure!(
                self.rebuild.is_none(),
                "migrations and export_list refuse rebuild"
            );
            return Ok(());
        }
        let Some(Rebuild(gate)) = &self.rebuild else {
            anyhow::bail!("lockfile and generated require rebuild")
        };
        let Operation::Native { args, .. } = &gate.operation else {
            anyhow::bail!("rebuild requires a native operation")
        };
        let mut placeholder = false;
        for arg in args {
            if arg.contains("{packages}") {
                ensure!(
                    !placeholder
                        && arg == "{packages}"
                        && self.kind == Kind::Lockfile
                        && Path::new(&self.paths[0]).ends_with("composer.lock"),
                    "only composer.lock accepts one standalone {{packages}} argument"
                );
                placeholder = true;
            }
        }
        Ok(())
    }
}

pub(in crate::integration::moved) fn validate(rules: &[Rule]) -> Result<()> {
    let mut paths = Vec::<&Path>::new();
    for rule in rules {
        rule.validate()?;
        for path in &rule.paths {
            let file = Path::new(path);
            ensure!(
                !paths
                    .iter()
                    .any(|p| file.starts_with(p) || p.starts_with(file)),
                "overlapping shared path: {path}"
            );
        }
        paths.extend(rule.paths.iter().map(Path::new));
    }
    Ok(())
}
