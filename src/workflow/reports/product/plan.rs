use std::fmt::Write as _;
use std::path::Path;

use super::{
    BTreeMap, BTreeSet, Deserialize, InvalidReport, Policy, Serialize, Session, Value,
    WorkflowError, json, paths,
};
use crate::worktree::approve_path;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Evidence {
    UserReport { detail: String },
    ErrorGroup { detail: String },
    OwnerDecision { detail: String },
    None,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    purpose: String,
    users: Vec<String>,
    rules: Vec<String>,
    out_of_scope: Vec<String>,
    assumptions: Vec<String>,
    evidence: Evidence,
    pub tasks: Vec<Task>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Task {
    pub id: String,
    pub title: String,
    description: String,
    pub keywords: Vec<String>,
    criteria: Vec<String>,
    pub dependencies: Vec<String>,
    write_paths: Vec<String>,
    gates: Vec<String>,
    estimated_lines: u32,
    evidence: Evidence,
}

fn unique(items: &[String]) -> bool {
    items
        .iter()
        .map(|s| s.trim())
        .collect::<BTreeSet<_>>()
        .len()
        == items.len()
}

impl Plan {
    pub fn document(&self) -> Result<String, WorkflowError> {
        let mut text = format!(
            "# Requirement\n\n{}\n\n## Evidence\n\n{}\n",
            self.purpose,
            serde_json::to_string(&self.evidence)?
        );
        for (heading, items) in [
            ("Users", &self.users),
            ("Rules", &self.rules),
            ("Out of scope", &self.out_of_scope),
            ("Assumptions", &self.assumptions),
        ] {
            let _ = writeln!(text, "\n## {heading}\n");
            for item in items {
                let _ = writeln!(text, "- {item}");
            }
        }
        Ok(text)
    }

    // With at most ten tasks, removing a ready task at a time also detects
    // unknown prerequisites and cycles without depending on provider order.
    pub fn validate(&mut self, session: &Session<'_>) -> Result<(), WorkflowError> {
        if self.users.is_empty() || !(3..=10).contains(&self.tasks.len()) {
            return Err(InvalidReport);
        }
        let mut ids = BTreeSet::new();
        let mut titles = BTreeSet::new();
        for task in &self.tasks {
            if !ids.insert(task.id.to_ascii_lowercase())
                || !titles.insert(task.title.trim().to_lowercase())
            {
                return Err(InvalidReport);
            }
            task.validate(session)?;
        }
        let mut pending = std::mem::take(&mut self.tasks);
        while !pending.is_empty() {
            let next = pending
                .iter()
                .position(|task| {
                    task.dependencies
                        .iter()
                        .all(|id| self.tasks.iter().any(|ready| ready.id == *id))
                })
                .ok_or(InvalidReport)?;
            self.tasks.push(pending.remove(next));
        }
        Ok(())
    }

    pub fn policies(&self, policy: &Policy) -> Result<BTreeMap<&str, Value>, WorkflowError> {
        let mut policies = BTreeMap::new();
        let doc = &policy.document;
        for task in &self.tasks {
            let gates: Vec<_> = doc
                .gates
                .iter()
                .filter(|g| task.gates.iter().any(|name| name == g.name()))
                .collect();
            if gates.len() != task.gates.len() {
                return Err(InvalidReport);
            }
            let value = json!({"version":1,"attempts":1,"timeout_seconds":doc.timeout_seconds,
                "write_paths":task.write_paths,"gate_isolation":doc.gate_isolation,
                "gates":gates,"review":{"require_criteria":true}});
            Policy::decode(&serde_json::to_vec_pretty(&value)?)?;
            policies.insert(task.id.as_str(), value);
        }
        Ok(policies)
    }
}

impl Task {
    fn validate(&self, session: &Session<'_>) -> Result<(), WorkflowError> {
        if !crate::model_policy::valid_id(&self.id)
            || self.id.eq_ignore_ascii_case("requirement")
            || self.title.len() > 200
            || self.title.trim_start().starts_with('-')
            || !(1..=5).contains(&self.keywords.len())
            || !unique(&self.keywords)
            || self.criteria.is_empty()
            || !unique(&self.criteria)
            || !unique(&self.dependencies)
            || !paths(&self.write_paths)
            || self.gates.is_empty()
            || !unique(&self.gates)
            || self.estimated_lines == 0
        {
            return Err(InvalidReport);
        }
        let product = session
            .policy
            .document
            .product
            .as_ref()
            .ok_or(InvalidReport)?;
        for name in &self.write_paths {
            let path = Path::new(name);
            if name.contains(['*', '?', '[', ']'])
                || approve_path(path, &product.allowed_paths).is_err()
            {
                return Err(InvalidReport);
            }
            let mut current = session.source.to_path_buf();
            for part in path {
                current.push(part);
                match current.symlink_metadata() {
                    Ok(meta) if meta.is_symlink() => return Err(InvalidReport),
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    pub fn evidenced(&self) -> bool {
        !matches!(self.evidence, Evidence::None)
    }

    pub fn body(&self, run: i64, hash: &str) -> Result<String, WorkflowError> {
        let mut text = format!(
            "# {}\n\nDescription — {}\n\nNeed — {}\n\n## Acceptance criteria\n",
            self.title,
            self.description,
            serde_json::to_string(&self.evidence)?
        );
        for criterion in &self.criteria {
            let _ = writeln!(text, "- [ ] {criterion}");
        }
        let _ = write!(
            text,
            "\n## Delivery\n\nWrite paths — {}\n\nGates — {}\n\nEstimated lines — {}\n\nPrerequisites — {}\n\nLocal plan {hash} · metaphor-factory run report show {run}\n",
            self.write_paths.join(", "),
            self.gates.join(", "),
            self.estimated_lines,
            if self.dependencies.is_empty() {
                "none".into()
            } else {
                self.dependencies.join(", ")
            }
        );
        if crate::acceptance::extract(&text, &[]) != crate::acceptance::extract("", &self.criteria)
        {
            return Err(InvalidReport);
        }
        Ok(text)
    }
}
