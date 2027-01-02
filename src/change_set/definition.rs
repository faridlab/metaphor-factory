use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::{
    extensions, git,
    integration::IntegrationPolicy,
    model_policy,
    prompts::digest,
    store::Store,
    workflow::{MAX_INPUT_BYTES, Policy, definition::Import, weekly::release},
    worktree,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    version: u32,
    name: String,
    pub workspace: String,
    pub environment: String,
    issue: String,
    parts: Vec<Part>,
    #[serde(skip)]
    file: PathBuf,
    #[serde(skip)]
    hash: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Part {
    pub project: String,
    pub policy: PathBuf,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    pub checks: Vec<Check>,
    #[serde(skip)]
    pub root: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    pub name: String,
    pub command: Vec<String>,
    pub proof: Vec<String>,
    pub seconds: u32,
}

#[derive(Default, Deserialize)]
pub struct Graph {
    nodes: Vec<String>,
    edges: Vec<Edge>,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct Edge {
    from: String,
    pub(super) to: String,
    #[serde(default)]
    origin: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Plan {
    pub name: String,
    pub file: PathBuf,
    pub definition: String,
    pub workspace: String,
    pub issue: String,
    pub parts: Vec<Repository>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Repository {
    pub project: String,
    pub root: PathBuf,
    pub policy: PathBuf,
    pub integration: IntegrationPolicy,
    pub checks: Vec<Check>,
    pub edges: Vec<Edge>,
    pub producers: BTreeSet<String>,
}

pub(super) fn read(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(u64::try_from(MAX_INPUT_BYTES)? + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_INPUT_BYTES,
        "change set input exceeds the size limit"
    );
    Ok(bytes)
}

pub(super) fn policy(path: &Path, imports: &[Import]) -> Result<Policy> {
    let document = Policy::decode_with_workflows(&read(path)?, imports)?;
    ensure!(document.integration().is_some(), "policy needs integration");
    ensure!(
        !document.requires_container(),
        "container gates required, but change set checks run on the host"
    );
    Ok(document)
}

impl Definition {
    /// # Errors
    /// Rejects unsafe operator files, unknown fields and ambiguous names.
    pub fn read(path: &Path) -> Result<Self> {
        ensure!(
            extensions::operator_file(path),
            "expected a change set operator file outside Git"
        );
        let bytes = read(path)?;
        let mut definition: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            definition.version == 1 && (2..=8).contains(&definition.parts.len()),
            "expected version 1 and two to eight projects"
        );
        ensure!(
            model_policy::valid_id(&definition.name) && !definition.issue.trim().is_empty(),
            "invalid change set name or issue"
        );
        definition.file = path.canonicalize()?;
        definition.hash = digest(&bytes);
        let mut names = BTreeSet::new();
        for part in &definition.parts {
            ensure!(
                names.insert(&part.project),
                "duplicate project {}",
                part.project
            );
        }
        Ok(definition)
    }

    /// # Errors
    /// Resolves all repositories and checks the full graph before writing any rows.
    pub fn define(
        mut self,
        database: &Path,
        imports: &[Import],
        graph: Option<Graph>,
        resolve: impl Fn(&str) -> Result<PathBuf>,
    ) -> Result<String> {
        let mut destinations = BTreeMap::new();
        let mut directories = BTreeMap::new();
        let mut policies = BTreeMap::new();
        let parent = self.file.parent().context("missing definition directory")?;
        for part in &mut self.parts {
            let name = &part.project;
            part.root = resolve(name).with_context(|| format!("cannot select {name}"))?;
            ensure!(model_policy::valid_id(name), "invalid project {name}");
            ensure!(
                graph.as_ref().is_none_or(|g| g.nodes.contains(name)),
                "unknown project {name} in graph"
            );
            ensure!(
                part.policy.is_relative(),
                "{name} policy must be relative to the definition"
            );
            part.policy = parent.join(&part.policy);
            let document =
                policy(&part.policy, imports).with_context(|| format!("policy for {name}"))?;
            let (integration, _) = document.integration().context("missing integration")?;
            let common = worktree::common_directory(&part.root)?;
            if let Some(other) = directories.insert(common, name.clone()) {
                bail!("{name} and {other} share a Git common directory");
            }
            for url in addresses(&part.root, integration)
                .with_context(|| format!("push addresses for {name}"))?
            {
                if let Some(other) = destinations.insert(url, name.clone()) {
                    bail!("{name} and {other} share a push address");
                }
            }
            policies.insert(name.clone(), serde_json::to_value(integration)?);
        }
        let edges = dependencies(&self.parts, &graph.unwrap_or_default())?;
        let ordered = order(self.parts, &edges, policies)?;
        let plan = Plan {
            name: self.name,
            file: self.file,
            definition: self.hash,
            workspace: self.workspace,
            issue: self.issue,
            parts: ordered,
        };
        let store = Store::open_for_write(database)?;
        let tx = crate::history::immediate(&store.connection)?;
        ensure!(
            tx.execute(
                "INSERT INTO change_sets(name,plan) VALUES(?1,?2) ON CONFLICT(name) DO NOTHING",
                params![plan.name, serde_json::to_string(&plan)?]
            )? == 1,
            "change set {} already exists",
            plan.name
        );
        for project in &plan.parts {
            tx.execute(
                "INSERT INTO change_set_parts(name,project) VALUES(?1,?2)",
                params![plan.name, project.project],
            )?;
        }
        tx.commit()?;
        Ok(plan.name)
    }
}

fn order(
    mut parts: Vec<Part>,
    edges: &BTreeMap<String, Vec<Edge>>,
    mut policies: BTreeMap<String, serde_json::Value>,
) -> Result<Vec<Repository>> {
    let mut ordered: Vec<Repository> = Vec::new();
    let mut done = BTreeSet::new();
    while !parts.is_empty() {
        let index = parts
            .iter()
            .position(|part| edges[&part.project].iter().all(|e| done.contains(&e.to)))
            .with_context(|| {
                format!(
                    "dependency cycle involving {}",
                    parts
                        .iter()
                        .map(|p| p.project.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
        let part = parts.remove(index);
        let direct = edges[&part.project].clone();
        let mut producers = BTreeSet::new();
        for edge in &direct {
            producers.insert(edge.to.clone());
            for producer in &ordered {
                if producer.project == edge.to {
                    producers.extend(producer.producers.iter().cloned());
                }
            }
        }
        validate_checks(&part, &direct, &producers)
            .with_context(|| format!("checks for {}", part.project))?;
        done.insert(part.project.clone());
        ordered.push(Repository {
            integration: serde_json::from_value(
                policies.remove(&part.project).context("missing policy")?,
            )?,
            project: part.project,
            root: part.root,
            policy: part.policy,
            checks: part.checks,
            edges: direct,
            producers,
        });
    }
    Ok(ordered)
}

fn addresses(root: &Path, policy: &IntegrationPolicy) -> Result<BTreeSet<String>> {
    let mut urls: BTreeSet<_> = policy.approved_push_url.iter().map(|u| place(u)).collect();
    for remote in git::text(root, &["remote"])?.lines() {
        urls.extend(
            git::text(
                root,
                &["remote", "get-url", "--push", "--all", "--", remote],
            )?
            .lines()
            .map(place),
        );
    }
    Ok(urls)
}

// HTTPS and SSH addresses can name the same hosted repository.
fn place(url: &str) -> String {
    let text = url.trim_end_matches('/');
    let text = text.strip_suffix(".git").unwrap_or(text);
    if text.starts_with(['/', '.']) {
        return text.to_owned();
    }
    let (rest, scheme) = text
        .split_once("://")
        .map_or((text, false), |(_, rest)| (rest, true));
    let rest = rest.split_once('@').map_or(rest, |(_, host)| host);
    let rest = if scheme {
        rest.to_owned()
    } else {
        rest.replacen(':', "/", 1)
    };
    rest.to_lowercase()
}

// Stop at the first member on each path. A path through another member
// becomes two edges, so topological sorting also detects mixed cycles.
fn dependencies(parts: &[Part], graph: &Graph) -> Result<BTreeMap<String, Vec<Edge>>> {
    let names: BTreeSet<_> = parts.iter().map(|p| p.project.as_str()).collect();
    let mut adjacent = BTreeMap::<_, Vec<_>>::new();
    for edge in &graph.edges {
        ensure!(
            graph.nodes.contains(&edge.from) && graph.nodes.contains(&edge.to),
            "unknown project on edge {} to {}",
            edge.from,
            edge.to
        );
        adjacent
            .entry(edge.from.as_str())
            .or_default()
            .push(edge.to.as_str());
    }
    let mut related = BTreeSet::new();
    let mut result = BTreeMap::new();
    for part in parts {
        let from = &part.project;
        let mut todo = adjacent.get(from.as_str()).cloned().unwrap_or_default();
        let mut seen = BTreeSet::new();
        let mut edges = Vec::new();
        while let Some(to) = todo.pop() {
            if !seen.insert(to) {
                continue;
            }
            ensure!(
                from.as_str() != to,
                "dependency cycle through {from} and {seen:?}"
            );
            if names.contains(to) {
                edges.push(Edge {
                    from: from.clone(),
                    to: to.into(),
                    origin: "graph".into(),
                });
            } else if let Some(next) = adjacent.get(to) {
                todo.extend(next);
            }
        }
        for to in &part.depends_on {
            ensure!(
                to != from && names.contains(to.as_str()),
                "{from} can only depend on another part, found {to}"
            );
            edges.push(Edge {
                from: from.clone(),
                to: to.clone(),
                origin: "definition".into(),
            });
        }
        for edge in &edges {
            related.insert(edge.from.clone());
            related.insert(edge.to.clone());
        }
        result.insert(from.clone(), edges);
    }
    for name in names {
        ensure!(
            related.contains(name),
            "{name} has no relation to another part"
        );
    }
    Ok(result)
}

fn validate_checks(part: &Part, direct: &[Edge], producers: &BTreeSet<String>) -> Result<()> {
    ensure!(
        direct.is_empty() == part.checks.is_empty(),
        "each consumer needs a check and each check needs a producer"
    );
    let mut labels = BTreeSet::new();
    for check in &part.checks {
        ensure!(
            !check.name.trim().is_empty() && labels.insert(&check.name) && check.seconds > 0,
            "invalid or duplicate check {}",
            check.name
        );
        for args in [&check.command, &check.proof] {
            let program = args.first().context("empty argument list")?;
            release::reject_shell(Path::new(program)).context("a check cannot use a shell")?;
            if let Some(script) = program.strip_prefix("./") {
                ensure!(
                    !script.is_empty()
                        && Path::new(script)
                            .components()
                            .all(|c| matches!(c, Component::Normal(_))),
                    "invalid committed script"
                );
            } else {
                release::executable(Path::new(program))?;
            }
            ensure!(!program.contains(['{', '}']), "placeholder in program name");
            for edge in direct {
                let placeholder = format!("{{producer:{}}}", edge.to);
                ensure!(
                    args.iter().any(|s| s.contains(&placeholder)),
                    "{} needs {placeholder}",
                    check.name
                );
            }
            for arg in args {
                let mut rest = arg.clone();
                for name in producers {
                    rest = rest.replace(&format!("{{producer:{name}}}"), "");
                }
                ensure!(
                    !rest.contains(['{', '}', '\0']),
                    "unknown placeholder in {}",
                    check.name
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn address_forms_of_one_repository_match() {
    for url in [
        "https://example.com/Team/library",
        "https://user@example.com/team/library.git",
        "git@example.com:team/library.git",
        "ssh://git@example.com/team/library/",
    ] {
        assert_eq!(place(url), "example.com/team/library");
    }
    assert_eq!(place("/srv/Library.git"), "/srv/Library");
}
