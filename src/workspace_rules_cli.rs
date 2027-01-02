use std::{io::Write, path::Path};

use anyhow::{Context, Result};
use metaphor_factory::{
    run::RunId,
    spaces::Registration,
    store::Store,
    workspace_rules::{Bound, Checkpoint},
};
use serde_json::{Value, json};

use crate::{Config, write_json};

pub(super) fn context_rules(path: &Path, root: &Path) -> Result<Option<Bound>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    // A context preview without a policy has never required a full configuration.
    let bytes = std::fs::read(path)?;
    if !serde_json::from_slice::<Value>(&bytes)
        .is_ok_and(|value| value.get("workspace_rules").is_some())
    {
        return Ok(None);
    }
    Config::preview_rules(Some(&Config::load(path)?), root)
}

impl Config {
    pub(crate) fn preview_rules(config: Option<&Self>, root: &Path) -> Result<Option<Bound>> {
        let Some(cfg) = config.filter(|c| !c.workspace_rules.is_empty()) else {
            return Ok(None);
        };
        cfg.read_limit_store()?
            .project_rules(root, &cfg.workspace_rules, &cfg.source_path)
    }

    pub(crate) fn write_run_audit(&self, store: &Store, id: RunId, out: impl Write) -> Result<()> {
        let audit = self.audit(store, id)?;
        let rules = match store.checkpoint_rules(id)? {
            Checkpoint::Started(saved) => saved,
            Checkpoint::New if audit.report.is_some() => store.report_rules(id)?,
            Checkpoint::New => None,
        };
        let Some(saved) = rules else {
            return write_json(out, &audit);
        };
        let mut summary = saved.summary();
        summary["current"] = saved
            .current(&self.workspace_rules, &self.source_path)
            .into();
        let mut result = serde_json::to_value(audit)?;
        result["workspace_rules"] = summary;
        write_json(out, &result)
    }

    pub(crate) fn rules_summary(&self, name: &str) -> Option<Value> {
        let entry = self.workspace_rules.get(name)?;
        let mut summary = match entry.resolve(name, &self.source_path) {
            Ok(rules) => rules.summary(),
            Err(error) => json!({"problem":error.to_string()}),
        };
        if let Some(file) = &entry.guidance {
            summary["guidance_file"] = json!(file);
        }
        Some(summary)
    }

    pub(crate) fn show_space_rules(&self, key: &str, out: impl Write) -> Result<()> {
        let store = metaphor_factory::spaces::read(&self.database_path())?;
        let space = metaphor_factory::spaces::registrations(store.as_ref())?
            .into_iter()
            .find(|space| space.key() == key)
            .context("unknown space")?;
        write_json(out, &self.space_rules(&space))
    }

    fn space_rules(&self, space: &Registration) -> Value {
        let name = &space.workspace;
        let mut result = json!({"space":space.key(),"workspace":name,"digest":null,
            "precedence":["factory safety rules","owner task","workspace guidance","repository guidance","folder guidance"],
            "local_override":"Style and process only. Prohibitions and safety rules always apply."});
        let mut rows = Vec::new();
        if let Some(budget) = self.workspace_limits.get(name) {
            rows.push(safety_row(&format!("workspace_limits.{name}"), budget));
        }
        if let Some(entry) = self.workspace_rules.get(name) {
            match entry.resolve(name, &self.source_path) {
                Ok(rules) => {
                    result["digest"] = json!(rules.digest);
                    let safety = &rules.safety;
                    let prefix = format!("workspace_rules.{name}");
                    if !safety.protected_paths.is_empty() {
                        rows.push(safety_row(
                            &format!("{prefix}.protected_paths"),
                            &safety.protected_paths,
                        ));
                    }
                    if let Some(level) = safety.blocking_severity {
                        rows.push(safety_row(&format!("{prefix}.blocking_severity"), &level));
                    }
                    if safety.dependency_review {
                        rows.push(safety_row(&format!("{prefix}.dependency_review"), &true));
                    }
                    if let Some(text) = rules.guidance {
                        rows.push(json!({"kind":"guidance","value":text,"source":entry.guidance,"enforced_by":"prompt"}));
                    }
                }
                Err(error) => result["problem"] = error.to_string().into(),
            }
        }
        match metaphor_factory::workspace_rules::repository_rules(space) {
            Ok(files) => {
                for (source, text) in files {
                    rows.push(json!({"kind":"guidance","value":text,"source":source,"enforced_by":"prompt"}));
                }
            }
            Err(error) if result.get("problem").is_none() => {
                result["problem"] = error.to_string().into();
            }
            Err(_) => (),
        }
        result["rules"] = json!(rows);
        result
    }
}

fn safety_row(key: &str, value: &impl serde::Serialize) -> Value {
    json!({"kind":"safety","value":value,"source":key,"enforced_by":"factory"})
}
