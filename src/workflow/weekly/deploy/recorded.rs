use super::{BTreeMap, Path, Record, Result, Target, Value, ensure, hash, receipts};
impl Target {
    #[must_use]
    pub fn repository(&self) -> &str {
        &self.repository
    }
    #[must_use]
    pub fn environment_name(&self) -> &str {
        &self.environment
    }
}

fn order(row: &Record) -> (u64, bool, bool, bool, bool) {
    (
        row.duration_ms,
        row.settlement.is_some(),
        row.rollback.is_some(),
        !row.phase.pending(),
        row.update.is_some(),
    )
}

/// Return the final snapshot of each deployment, newest first.
///
/// # Errors
/// Rejects unsafe paths and changed receipts.
pub fn recorded(state: &Path, name: &str) -> Result<Vec<Value>> {
    let root = receipts::folder(name, state)?;
    if !root.try_exists()? {
        return Ok(Vec::new());
    }
    let mut latest = BTreeMap::new();
    receipts::snapshots(&root, name, None, |row| {
        if latest
            .get(&row.started_ms)
            .is_none_or(|old| order(old) < order(&row))
        {
            latest.insert(row.started_ms, row);
        }
        Ok(())
    })?;
    if let Some(current) = receipts::load(&root.join("current.json"), name)? {
        latest.insert(current.started_ms, current);
    }
    latest
        .into_values()
        .rev()
        .map(|row| {
            let mut value = serde_json::to_value(&row)?;
            value["receipt"] = row.view()?["digest"].clone();
            if let Some(id) = row.production_approval {
                ensure!(
                    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid approval id"
                );
                for prefix in ["used-approve-deployment-", "used-"] {
                    let file = root.join(format!("{prefix}{id}.json"));
                    if file.try_exists()? {
                        let proof = receipts::read(&file)?;
                        ensure!(hash(&proof["approval"])? == id, "changed approval");
                        value["approved_ms"] = proof["approval"]["at_ms"].clone();
                        break;
                    }
                }
            }
            Ok(value)
        })
        .collect()
}
