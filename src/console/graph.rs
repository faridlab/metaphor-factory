//! Definition edges describe prerequisites. Execution edges come directly from
//! the compiled plan, including expanded gates and conditional steps.
use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, ensure};
use metaphor_factory::workflow::definition::{self, Catalogue, File};
use serde::Deserialize;
use serde_json::Value;

use super::{Config, html::Html, pages::factory};

mod draw;
mod progress;
pub(super) use progress::run;

pub(super) struct Inspection {
    candidate: Option<File>,
    plan: Option<Value>,
}

fn identity(summary: &Value) -> String {
    format!(
        "{} · version {}",
        summary["id"].as_str().unwrap_or("unknown"),
        summary["version"].as_str().unwrap_or("unknown")
    )
}

impl Inspection {
    // Only the operator can supply paths. HTTP requests select catalogue hashes.
    pub fn load(config: &Config, policy: Option<&Path>, path: Option<&Path>) -> Result<Self> {
        let candidate = path.map(File::candidate).transpose()?;
        let plan = if let Some(policy) = policy {
            let plan = definition::preview(
                &crate::read_input(policy)?,
                candidate.as_ref(),
                &config.workflows,
                &config.providers,
                &config.agents,
                config
                    .unattended_worker
                    .as_ref()
                    .map(metaphor_factory::isolation::WorkerConfig::limits),
                false,
            )?;
            ensure!(
                plan["steps"].is_array(),
                "invalid workflow: {}",
                plan["errors"]
            );
            Some(plan)
        } else {
            if let Some(file) = &candidate {
                file.check(None, &config.providers, &config.agents)?;
            }
            None
        };
        Ok(Self { candidate, plan })
    }

    pub fn page(&self, h: &mut Html, config: &Config, path: &Path, tail: &str) -> Result<()> {
        if tail == "plan" {
            let plan = self
                .plan
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("no preview"))?;
            h.heading("Execution plan");
            if let Some(workflow) = plan.get("workflow") {
                h.note(identity(workflow));
            }
            Diagram::read(plan)?.draw(h);
            return Ok(());
        }
        let catalogue = Catalogue::load(&config.workflows)?;
        let mut files = Vec::new();
        if let Some(file) = &self.candidate {
            files.push(("candidate".to_owned(), file));
        }
        for file in catalogue.files() {
            files.push((
                file.summary()["sha256"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                file,
            ));
        }
        let (key, compare) = tail
            .split_once('/')
            .map_or((tail, None), |(a, b)| (a, Some(b)));
        let find = |key: &str| -> Result<&File> {
            let file = files
                .iter()
                .find(|(token, _)| token == key)
                .map(|(_, file)| *file)
                .ok_or_else(|| anyhow::anyhow!("unknown workflow"))?;
            file.check(None, &config.providers, &config.agents)?;
            Ok(file)
        };
        if let Some(other) = compare {
            let before = find(key)?.show();
            let after = find(other)?.show();
            h.heading(&format!("{} → {}", identity(&before), identity(&after)));
            let mut diagram = Diagram::read(&after["definition"])?;
            diagram.compare(&Diagram::read(&before["definition"])?);
            diagram.draw(h);
            return Ok(());
        }
        if key.is_empty() {
            if self.plan.is_some() {
                h.link("/workflows/plan", "View compiled execution plan");
            } else {
                h.note("Use console serve --policy policy.json to see the execution order with checks and conditions resolved.");
            }
            h.heading("Definitions");
            h.note("Open a definition to inspect its source or compare versions.");
        } else {
            let file = find(key)?;
            self.detail(h, file, path, key)?;
        }
        h.markup("<ul>");
        let prefix = if key.is_empty() {
            String::new()
        } else {
            format!("{key}/")
        };
        for (token, file) in files {
            if token != key {
                h.markup("<li>");
                if token == "candidate" {
                    h.text("Draft · ");
                }
                h.link(
                    &format!("/workflows/{prefix}{token}"),
                    identity(&file.summary()),
                );
                h.markup("</li>");
            }
        }
        h.markup("</ul>");
        Ok(())
    }

    fn detail(&self, h: &mut Html, file: &File, path: &Path, key: &str) -> Result<()> {
        let info = file.show();
        h.heading(&identity(&info));
        let selected = self.plan.as_ref().filter(|plan| {
            if plan["workflow"].is_null() {
                info["id"] == definition::DEFAULT
            } else {
                plan["workflow"]["sha256"] == info["sha256"]
            }
        });
        if let Some(plan) = selected {
            h.note("Execution order from the selected policy.");
            Diagram::read(plan)?.draw(h);
        } else {
            h.note("Definition before policy selection. Arrows show prerequisites.");
            Diagram::read(&info["definition"])?.draw(h);
        }
        source(h, path, file, key);
        h.heading("Compare with");
        Ok(())
    }
}

fn source(h: &mut Html, path: &Path, file: &File, key: &str) {
    h.heading("Definition source");
    h.source(file.source());
    if key != "candidate" {
        let summary = file.summary();
        // The definition validator restricts IDs to shell-safe ASCII.
        if let Some(id) = summary["id"].as_str() {
            h.note("Copy the text or export the original bytes to a fresh draft. Edit in your checkout, check the diff and commit a new version for review.");
            factory(h, path, &format!("workflow show {id} --raw"));
            factory(
                h,
                path,
                &format!("workflow edit-check {id} draft.json --policy policy.json"),
            );
        }
    }
}

#[derive(Deserialize)]
struct Diagram {
    steps: Vec<Node>,
    #[serde(default)]
    limits: BTreeMap<String, Option<u64>>,
    #[serde(skip)]
    notes: Vec<String>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Node {
    id: String,
    kind: String,
    name: Option<String>,
    baseline: Option<String>,
    when: Option<String>,
    gate: Option<String>,
    agent: Option<String>,
    depends_on: Option<String>,
    #[serde(default)]
    after: Vec<String>,
    #[serde(skip)]
    previous: Option<Vec<String>>,
    #[serde(skip)]
    state: &'static str,
    #[serde(skip)]
    notes: Vec<String>,
}

impl Diagram {
    fn read(data: &Value) -> Result<Self> {
        let mut diagram = Self::deserialize(data)?;
        for node in &mut diagram.steps {
            node.after.extend(node.depends_on.take());
        }
        for (field, value) in [
            ("timeout_seconds", &data["timeout_seconds"]),
            ("attempts", &data["implementation_attempts"]),
            ("settle_calls", &data["remediation"]["settle_calls"]),
            ("review_rounds", &data["remediation"]["review_rounds"]),
            ("gate_attempts", &data["remediation"]["gate_attempts"]),
        ] {
            if let Some(n) = value.as_u64() {
                diagram.limits.insert(field.into(), Some(n));
            }
        }
        diagram.limits.retain(|_, limit| limit.is_some());
        Ok(diagram)
    }

    fn compare(&mut self, before: &Self) {
        let keys: std::collections::BTreeSet<_> =
            before.limits.keys().chain(self.limits.keys()).collect();
        for key in keys {
            let get = |d: &Self| d.limits.get(key).copied().flatten();
            self.notes.push(match (get(before), get(self)) {
                (Some(a), Some(b)) if a != b => format!("Changed limit {key} · {a} → {b}"),
                (None, Some(b)) => format!("Added limit {key} · {b}"),
                (Some(a), None) => format!("Removed limit {key} · {a}"),
                _ => continue,
            });
        }
        for step in &mut self.steps {
            let previous = before.steps.iter().find(|n| n.id == step.id);
            step.state = match previous {
                None => "Added",
                Some(old) if old.eq(step) => "",
                Some(_) => "Changed",
            };
            step.previous = Some(previous.map_or_else(Vec::new, |old| old.after.clone()));
            if let Some(old) = previous.filter(|_| step.state == "Changed") {
                if old.description() != step.description() {
                    step.notes.push(format!("Previously {}", old.description()));
                }
                for parent in &old.after {
                    if !step.after.contains(parent) {
                        step.notes
                            .push(format!("Removed transition {parent} → {}", step.id));
                    } else if old.when != step.when {
                        step.notes.push(format!(
                            "Changed transition {parent} → {} · {} → {}",
                            step.id,
                            old.when.as_deref().unwrap_or("always"),
                            step.when.as_deref().unwrap_or("always")
                        ));
                    }
                }
            }
            for parent in &step.after {
                if previous.is_none_or(|old| !old.after.contains(parent)) {
                    step.notes
                        .push(format!("Added transition {parent} → {}", step.id));
                }
            }
        }
        for old in &before.steps {
            if !self.steps.iter().any(|s| s.id == old.id) {
                let mut removed = old.clone();
                removed.state = "Removed";
                removed.previous = Some(std::mem::take(&mut removed.after));
                for parent in &old.after {
                    removed
                        .notes
                        .push(format!("Removed transition {parent} → {}", old.id));
                }
                self.steps.push(removed);
            }
        }
    }
}
