use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{Job, changes::blob};

pub(super) fn inventory(job: &Job<'_>) -> Result<Value> {
    let mut report = json!({});
    for name in ["Cargo.lock", "package-lock.json", "pnpm-lock.yaml"] {
        let Some(bytes) = blob(job, name)? else {
            continue;
        };
        report[name] = match name {
            "Cargo.lock" => cargo(&bytes),
            "package-lock.json" => npm(&bytes),
            _ => Ok(json!({"missing":"pnpm component list requires a YAML reader"})),
        }
        .unwrap_or_else(|_| json!({"missing":"unreadable component list"}));
    }
    if report == json!({}) {
        report["missing"] = json!("no supported root lock files");
    }
    Ok(report)
}

fn cargo(bytes: &[u8]) -> Result<Value> {
    let doc: Value = toml::from_str(std::str::from_utf8(bytes)?)?;
    let mut items = Vec::new();
    for package in doc["package"].as_array().context("missing packages")? {
        items.push(component(package, "")?);
    }
    Ok(json!(items))
}

fn component(package: &Value, fallback: &str) -> Result<Value> {
    let name = package["name"].as_str().unwrap_or(fallback);
    let version = package["version"]
        .as_str()
        .context("missing package version")?;
    anyhow::ensure!(!name.is_empty(), "missing package name");
    Ok(json!({"name":name,"version":version}))
}

fn npm(bytes: &[u8]) -> Result<Value> {
    let doc: Value = serde_json::from_slice(bytes)?;
    let mut items = Vec::new();
    if let Some(packages) = doc["packages"].as_object() {
        for (path, package) in packages {
            if !path.is_empty() && package["link"] != true {
                items.push(component(
                    package,
                    path.rsplit("node_modules/").next().unwrap_or(path),
                )?);
            }
        }
    } else {
        let mut pending = vec![
            doc["dependencies"]
                .as_object()
                .context("missing dependencies")?,
        ];
        while let Some(packages) = pending.pop() {
            for (name, package) in packages {
                items.push(component(package, name)?);
                if let Some(nested) = package["dependencies"].as_object() {
                    pending.push(nested);
                }
            }
        }
    }
    Ok(json!(items))
}
