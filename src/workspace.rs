use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceConfig {
    pub(crate) root: PathBuf,
    pub(crate) source: ProjectSource,
    #[serde(default)]
    require_provider_isolation: bool,
    environments: BTreeMap<String, EnvironmentConfig>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProjectSource {
    Metaphor,
    Git,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentConfig {
    orcargo: Option<OrcargoTarget>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OrcargoTarget {
    config: PathBuf,
    environment: String,
}

#[derive(Deserialize)]
struct ProjectResponse {
    version: u32,
    data: ProjectData,
}

#[derive(Deserialize)]
struct ProjectData {
    projects: Vec<MetaphorProject>,
}

#[derive(Deserialize)]
pub(crate) struct MetaphorProject {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
}

#[derive(Serialize)]
pub(crate) struct Selection {
    pub(crate) workspace_root: PathBuf,
    pub(crate) project_root: PathBuf,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) require_provider_isolation: bool,
    environment: String,
    orcargo: OrcargoCapability,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum OrcargoCapability {
    Configured {
        config: PathBuf,
        environment: String,
    },
    Unsupported,
}

impl Selection {
    #[cfg(unix)]
    pub(crate) fn orcargo_target(&self) -> Option<(&Path, &str)> {
        match &self.orcargo {
            OrcargoCapability::Configured {
                config,
                environment,
            } => Some((config, environment)),
            OrcargoCapability::Unsupported => None,
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum WorkspaceError {
    #[error("unknown workspace: {0}")]
    UnknownWorkspace(String),
    #[error("unknown environment: {0}")]
    UnknownEnvironment(String),
    #[error("project {0} is absent from the Metaphor manifest")]
    UnknownProject(String),
    #[error("project {0} is ambiguous in the Metaphor manifest")]
    AmbiguousProject(String),
    #[error("could not resolve {}: {source}", .path.display())]
    Path {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("path is outside the workspace root: {}", .0.display())]
    OutsideWorkspace(PathBuf),
    #[error("expected a Git checkout root at {}", .0.display())]
    NotCheckout(PathBuf),
    #[error("expected a Metaphor manifest at {}", .0.display())]
    MissingManifest(PathBuf),
    #[error("expected an Orcargo configuration file at {}", .0.display())]
    MissingOrcargoConfig(PathBuf),
    #[error("Orcargo environment must be explicitly named")]
    UnnamedOrcargoEnvironment,
    #[error("could not execute {tool}: {source}")]
    Execute {
        tool: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{tool} failed: {status}")]
    ToolFailed {
        tool: &'static str,
        status: ExitStatus,
    },
    #[error("Git returned a non-UTF-8 repository path: {0}")]
    GitPath(#[from] std::string::FromUtf8Error),
    #[error("invalid Metaphor project metadata: {0}")]
    Metadata(#[from] serde_json::Error),
    #[error("unsupported Metaphor metadata version {0}")]
    MetadataVersion(u32),
}

impl WorkspaceConfig {
    #[cfg(unix)]
    pub(crate) fn environment_names(&self) -> impl Iterator<Item = &String> {
        self.environments.keys()
    }

    #[cfg(unix)]
    pub(crate) fn orcargo_environment(&self, name: &str) -> Option<&str> {
        Some(&self.environments.get(name)?.orcargo.as_ref()?.environment)
    }

    pub(crate) fn select(
        &self,
        project: &str,
        environment: &str,
    ) -> Result<Selection, WorkspaceError> {
        self.select_project(project, environment, true)
    }

    pub(crate) fn select_project(
        &self,
        project: &str,
        environment: &str,
        configured: bool,
    ) -> Result<Selection, WorkspaceError> {
        let target = self
            .environments
            .get(environment)
            .ok_or_else(|| WorkspaceError::UnknownEnvironment(environment.to_owned()))?;
        let root = canonical(&self.root)?;
        // An automatically discovered manifest can live above the Git checkout.
        if configured {
            check_git_root(&root)?;
        }
        let project_root = match self.source {
            ProjectSource::Metaphor => metaphor_project(&root, project)?,
            ProjectSource::Git => within_workspace(&root, Path::new(project))?,
        };
        check_git_root(&project_root)?;
        let orcargo = match &target.orcargo {
            None => OrcargoCapability::Unsupported,
            Some(config) => {
                if config.environment.trim().is_empty() {
                    return Err(WorkspaceError::UnnamedOrcargoEnvironment);
                }
                let path = within_workspace(&root, &config.config)?;
                if !path.is_file() {
                    return Err(WorkspaceError::MissingOrcargoConfig(path));
                }
                OrcargoCapability::Configured {
                    config: path,
                    environment: config.environment.clone(),
                }
            }
        };
        Ok(Selection {
            workspace_root: root,
            require_provider_isolation: self.require_provider_isolation,
            project_root,
            environment: environment.to_owned(),
            orcargo,
        })
    }
}

pub(crate) fn projects(root: &Path) -> Result<Vec<MetaphorProject>, WorkspaceError> {
    let manifest = root.join("metaphor.yaml");
    if !manifest.is_file() {
        return Err(WorkspaceError::MissingManifest(manifest));
    }
    let output = execute(
        "metaphor",
        Command::new("metaphor")
            .args(["show", "projects", "--json"])
            .current_dir(root),
    )?;
    let response: ProjectResponse = serde_json::from_slice(&output.stdout)?;
    if response.version != 1 {
        return Err(WorkspaceError::MetadataVersion(response.version));
    }
    Ok(response.data.projects)
}

fn metaphor_project(root: &Path, name: &str) -> Result<PathBuf, WorkspaceError> {
    let projects = projects(root)?;
    let mut candidates = projects.iter().filter(|project| project.name == name);
    let project = candidates
        .next()
        .ok_or_else(|| WorkspaceError::UnknownProject(name.to_owned()))?;
    if candidates.next().is_some() {
        return Err(WorkspaceError::AmbiguousProject(name.to_owned()));
    }
    within_workspace(root, &project.path)
}

pub(crate) fn check_git_root(path: &Path) -> Result<(), WorkspaceError> {
    let output = execute(
        "git",
        Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(path),
    )?;
    let actual = String::from_utf8(output.stdout)?;
    if Path::new(actual.trim_end_matches(['\r', '\n'])) != path {
        return Err(WorkspaceError::NotCheckout(path.to_path_buf()));
    }
    Ok(())
}

fn within_workspace(root: &Path, path: &Path) -> Result<PathBuf, WorkspaceError> {
    let resolved = canonical(&root.join(path))?;
    if !resolved.starts_with(root) {
        return Err(WorkspaceError::OutsideWorkspace(resolved));
    }
    Ok(resolved)
}

fn canonical(path: &Path) -> Result<PathBuf, WorkspaceError> {
    path.canonicalize().map_err(|source| WorkspaceError::Path {
        path: path.to_path_buf(),
        source,
    })
}

fn execute(tool: &'static str, command: &mut Command) -> Result<Output, WorkspaceError> {
    let output = command
        .output()
        .map_err(|source| WorkspaceError::Execute { tool, source })?;
    if !output.status.success() {
        return Err(WorkspaceError::ToolFailed {
            tool,
            status: output.status,
        });
    }
    Ok(output)
}

#[cfg(unix)]
#[derive(Deserialize)]
struct GraphResponse {
    version: u32,
    data: metaphor_factory::change_set::Graph,
}

#[cfg(unix)]
impl WorkspaceConfig {
    pub(crate) fn graph(&self) -> anyhow::Result<Option<metaphor_factory::change_set::Graph>> {
        if matches!(self.source, ProjectSource::Git) {
            return Ok(None);
        }
        let output = Command::new("metaphor")
            .args(["graph", "--json"])
            .current_dir(&self.root)
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "metaphor graph failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response: GraphResponse = serde_json::from_slice(&output.stdout)?;
        anyhow::ensure!(
            response.version == 1,
            "unsupported graph version {}",
            response.version
        );
        Ok(Some(response.data))
    }
}
