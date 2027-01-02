use super::{
    Path, Result, Settings, Store, Value, approved, checks, digest, ensure, extensions, fs, json,
    read, signing,
};
use crate::presence;

fn check_receipts(path: &Path, record: &Value) -> Result<()> {
    let notes = path.join("notes.md");
    ensure!(
        extensions::operator_file(&notes) && record["notes_sha256"] == digest(&fs::read(notes)?),
        "changed notes"
    );
    for step in ["checks", "build", "install", "upgrade"] {
        let file = path.join(format!("{step}.json"));
        ensure!(
            extensions::operator_file(&file)
                && record["receipts"][step] == digest(&fs::read(file)?),
            "changed receipt"
        );
    }
    Ok(())
}

impl Settings {
    /// Check recorded input bindings without asking Git for the current revision.
    #[must_use]
    pub fn inputs_match(&self, config: &Path, record: &Value) -> bool {
        let Some(parent) = config.parent() else {
            return false;
        };
        super::input_bytes(config)
            .is_ok_and(|bytes| record["inputs"]["configuration"] == digest(&bytes))
            && super::input_bytes(&parent.join(&self.checks.policy))
                .is_ok_and(|bytes| record["policy"] == digest(&bytes))
            && parent
                .join(self.checkout())
                .canonicalize()
                .is_ok_and(|path| path.is_dir() && path.to_str() == record["source"].as_str())
    }

    /// Read saved evidence without preparing a checkout or acquiring a lease.
    ///
    /// # Errors
    /// Rejects missing or inconsistent records and approvals.
    pub fn recorded(
        &self,
        root: &Path,
        name: &str,
        store: Option<&Store>,
        policy: Option<&presence::Settings>,
    ) -> Result<Value> {
        let selection = read(&root.join("latest.json"))?;
        let mut latest = Value::Null;
        let mut past = Vec::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path();
            let Some(folder) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if folder.len() != 64 || !folder.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let file = path.join("record.json");
            if !file.try_exists()? {
                continue;
            }
            ensure!(extensions::operator_file(&file), "unsafe record");
            let bytes = fs::read(&file)?;
            let id = digest(&bytes);
            let record: Value = serde_json::from_slice(&bytes)?;
            let current = selection["digest"] == id;
            let mut view = json!({"record":record,"digest":id});
            let signature = path.join("approval.json");
            if signature.try_exists()? {
                let approval = if current {
                    approved::evidence(root, &id)?.1
                } else {
                    read(&signature)?
                };
                ensure!(approval["at"].is_u64(), "missing approval time");
                // Reject a secret before the state-backed scanner can create its key.
                crate::secret_scan::Scanner::default().check(
                    "approval operator",
                    approval["operator"].as_str().unwrap_or_default().trim(),
                )?;
                let db = store.ok_or_else(|| anyhow::anyhow!("missing approval store"))?;
                signing::Subject::new(name, &self.artifacts, &view)?
                    .check(db, policy, &approval)?;
                view["approval"] = approval;
            }
            if current {
                ensure!(
                    record["commit"] == selection["commit"]
                        && (selection["version"].is_null()
                            || record["version"] == selection["version"])
                        && record["reason"] == selection["reason"]
                        && record["state"] == "prepared"
                        && record["checks"].is_object(),
                    "changed selection"
                );
                check_receipts(&path, &record)?;
                ensure!(
                    record["inputs"]["settings"] == digest(&serde_json::to_vec(self)?),
                    "changed settings"
                );
                checks::verify_saved(&mut view["record"]["checks"]);
                ensure!(
                    view["record"]["checks"]["status"] == "green"
                        && self.files(&path.join("files"))? == record["build"]["files"],
                    "changed evidence"
                );
                latest = view;
            } else {
                past.push(json!({"version":record["version"],"at":view["approval"]["at"]}));
            }
        }
        ensure!(!latest.is_null(), "missing prepared release");
        Ok(json!({"latest":latest,"past":past}))
    }
}
