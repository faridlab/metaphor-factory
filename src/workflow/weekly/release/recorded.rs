use super::{
    Path, Result, Settings, Store, Value, approved, checks, database, digest, ensure, extensions,
    fs, json, read, signing,
};
use crate::presence;

fn check_receipts(path: &Path, record: &Value) -> Result<()> {
    let mut plan = record.clone();
    let fields = plan
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("invalid release record"))?;
    // The folder name binds the plan before preparation adds these fields.
    for key in [
        "state",
        "directory",
        "notes_sha256",
        "receipts",
        "checks",
        "build",
        "install",
        "upgrade",
        "database",
    ] {
        fields.remove(key);
    }
    ensure!(
        path.file_name().and_then(|s| s.to_str())
            == Some(digest(&serde_json::to_vec(&plan)?).as_str()),
        "changed plan"
    );
    let notes = path.join("notes.md");
    ensure!(
        extensions::operator_file(&notes) && record["notes_sha256"] == digest(&fs::read(notes)?),
        "changed notes"
    );
    for step in ["checks", "build", "install", "upgrade"] {
        let file = path.join(format!("{step}.json"));
        ensure!(extensions::operator_file(&file), "unsafe receipt");
        let bytes = fs::read(file)?;
        ensure!(
            record["receipts"][step] == digest(&bytes)
                && serde_json::from_slice::<Value>(&bytes)? == record[step],
            "changed receipt"
        );
    }
    let fact = record.get("database");
    let hash = record["receipts"].get("database");
    match database::receipt(path)? {
        Some((value, id)) => ensure!(
            fact == Some(&value) && hash.and_then(Value::as_str) == Some(id.as_str()),
            "changed migration comparison"
        ),
        None => ensure!(
            fact.is_none() && hash.is_none(),
            "missing migration comparison"
        ),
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
        serde_json::to_vec(self).is_ok_and(|bytes| record["inputs"]["settings"] == digest(&bytes))
            && super::input_bytes(config)
                .is_ok_and(|bytes| record["inputs"]["configuration"] == digest(&bytes))
            && super::input_bytes(&parent.join(&self.checks.policy))
                .is_ok_and(|bytes| record["policy"] == digest(&bytes))
            && parent
                .join(self.checkout())
                .canonicalize()
                .is_ok_and(|path| path.is_dir() && path.to_str() == record["source"].as_str())
    }

    fn approval(
        &self,
        file: &Path,
        name: &str,
        view: &Value,
        store: Option<&Store>,
        policy: Option<&presence::Settings>,
    ) -> Result<Value> {
        if !file.try_exists()? {
            return Ok(Value::Null);
        }
        let approval = read(file)?;
        ensure!(approval["at"].is_u64(), "missing approval time");
        // Reject a secret before the state-backed scanner can create its key.
        crate::secret_scan::Scanner::default().check(
            "approval operator",
            approval["operator"].as_str().unwrap_or_default().trim(),
        )?;
        let db = store.ok_or_else(|| anyhow::anyhow!("missing approval store"))?;
        signing::Subject::new(name, &self.artifacts, view)?.check(db, policy, &approval)?;
        Ok(approval)
    }

    // Only the selected release can still be approved or deployed. Hashing the
    // packages of each older one would make the answer slower with each release.
    fn checked_record(
        &self,
        path: &Path,
        record: &mut Value,
        id: &str,
        current: bool,
    ) -> Result<()> {
        check_receipts(path, record)?;
        ensure!(
            digest(&serde_json::to_vec_pretty(record)?) == id
                && record["state"] == "prepared"
                && record["checks"].is_object(),
            "changed evidence"
        );
        if !current {
            return Ok(());
        }
        ensure!(
            checks::verify_saved(&mut record["checks"])
                && record["checks"]["status"] == "green"
                && self.files(&path.join("files"))? == record["build"]["files"],
            "changed evidence"
        );
        Ok(())
    }

    /// Check each preparation independently, without taking the release lock.
    ///
    /// # Errors
    /// Returns an error if the history directory cannot be listed.
    pub fn recorded(
        &self,
        root: &Path,
        name: &str,
        store: Option<&Store>,
        policy: Option<&presence::Settings>,
    ) -> Result<Value> {
        let file = root.join("latest.json");
        let selection = if matches!(file.try_exists(), Ok(false)) {
            Value::Null
        } else {
            read(&file).unwrap_or_else(|_| json!({"digest":""}))
        };
        let mut latest = Value::Null;
        let mut past = Vec::new();
        let mut damaged = 0_usize;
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
            // The record is written last. Without it the preparation did not finish.
            if matches!(path.join("record.json").try_exists(), Ok(false))
                && matches!(path.join("approval.json").try_exists(), Ok(false))
            {
                continue;
            }
            let Ok((mut record, id)) = approved::record(&path) else {
                damaged += 1;
                continue;
            };
            let current = selection["digest"] == id;
            if self
                .checked_record(&path, &mut record, &id, current)
                .is_err()
            {
                if current {
                    latest = json!({"damaged":true});
                } else {
                    damaged += 1;
                }
                continue;
            }
            let mut view = json!({"record":record,"digest":id});
            match self.approval(&path.join("approval.json"), name, &view, store, policy) {
                Ok(approval) => view["approval"] = approval,
                Err(_) => view["invalid"] = json!(true),
            }
            if current {
                latest = if record["commit"] == selection["commit"]
                    && (selection["version"].is_null() || record["version"] == selection["version"])
                    && record["reason"] == selection["reason"]
                {
                    view
                } else {
                    json!({"damaged":true})
                };
            } else {
                past.push(json!({"version":record["version"],"digest":id,
                    "at":view["approval"]["at"],"invalid":view["invalid"]}));
            }
        }
        // A broken record cannot match its original digest. Count the missing
        // selection once, in prepared, and keep every other damaged row.
        if latest.is_null() && selection["digest"].is_string() {
            damaged = damaged.saturating_sub(1);
        }
        if selection["digest"].is_null() {
            latest = json!({"unfinished":true});
        }
        past.extend((0..damaged).map(|_| json!({"damaged":true})));
        Ok(json!({"latest":latest,"past":past}))
    }
}
