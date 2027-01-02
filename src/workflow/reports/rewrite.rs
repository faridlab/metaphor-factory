//! The original revision and both readings form one immutable specification.
use super::{
    Adapter, BTreeSet, Deserialize, Files, InvalidReport, RunId, Scanner, Serialize, Session,
    Store, Value, WorkflowError, check_strings, json, location_error, product,
};
use crate::{acceptance::criterion_id, prompts};
use anyhow::{Result, ensure};

mod progress;
mod slice;
pub(in crate::workflow) use slice::Slice;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::workflow) struct Scope {
    pub(super) files: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    items: Vec<Item>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    description: String,
    file: String,
    line: i64,
    importance: String,
    proposal: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    replacement: Option<String>,
}

impl Item {
    fn statement(&self) -> &str {
        self.replacement
            .as_deref()
            .unwrap_or(&self.description)
            .trim()
    }

    fn criterion(&self) -> String {
        criterion_id(self.statement())
    }
}

fn merge(
    items: &mut Vec<Value>,
    reading: Reading,
    files: &Files,
    origin: &str,
) -> Result<(), WorkflowError> {
    for item in reading.items {
        let criterion = item.criterion();
        if !crate::model_policy::valid_id(&item.id)
            || !matches!(item.importance.as_str(), "low" | "medium" | "high")
            || !matches!(item.proposal.as_str(), "keep" | "change" | "drop")
            || (item.proposal == "change") != item.replacement.is_some()
            || location_error(files, &item.file, item.line).is_some()
            || items.iter().any(|row| {
                row["id"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&item.id))
                    || row["criterion"] == criterion
            })
        {
            return Err(InvalidReport);
        }
        let mut row = serde_json::to_value(&item)?;
        row["origin"] = json!(origin);
        row["criterion"] = json!(criterion);
        items.push(row);
    }
    Ok(())
}

pub(super) fn start(
    session: &Session<'_>,
    files: &Files,
    task: &str,
    author: &mut impl Adapter,
    critic: &mut impl Adapter,
) -> Result<(Value, Option<String>), WorkflowError> {
    let mut data = json!({"task":task,"files":files});
    let (first, _) = session.ask(author, super::PRODUCT_PAIR[0], prompts::INVENTORY, &data)?;
    let mut items = Vec::new();
    merge(&mut items, first, files, "author")?;
    data["items"] = json!(items);
    let (second, _) = session.ask(critic, super::PRODUCT_PAIR[1], prompts::OMISSIONS, &data)?;
    merge(&mut items, second, files, "critic")?;
    if items.is_empty() {
        return Err(InvalidReport);
    }
    let paths: Vec<_> = files.keys().collect();
    Ok((
        json!({"kind":"rewrite","run":session.run,"task":task,"files":paths,"items":items}),
        None,
    ))
}

struct Inventory {
    report: Value,
    items: Vec<Item>,
}

impl Inventory {
    fn decisions(&self, changes: &[String], drops: &[String]) -> bool {
        let matches = |proposal: &str, supplied: &[String]| {
            let required: BTreeSet<_> = self
                .items
                .iter()
                .filter(|i| i.proposal == proposal)
                .map(|i| &i.id)
                .collect();
            required.len() == supplied.len() && supplied.iter().collect::<BTreeSet<_>>() == required
        };
        matches("change", changes) && matches("drop", drops)
    }

    fn approved(&self) -> Result<bool> {
        let receipt = &self.report["decision"];
        if receipt.is_null() {
            return Ok(false);
        }
        let changes: Vec<String> = serde_json::from_value(receipt["change"].clone())?;
        let drops: Vec<String> = serde_json::from_value(receipt["drop"].clone())?;
        ensure!(
            receipt["status"] == "approved"
                && receipt["hash"] == self.report["hash"]
                && receipt["operator"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                && receipt["at"].is_string()
                && self.decisions(&changes, &drops),
            "invalid rewrite approval"
        );
        Ok(true)
    }
}

impl Store {
    fn inventory(&self, run: RunId) -> Result<Inventory> {
        self.ensure_current(run)?;
        let report = self.local_report(run)?;
        ensure!(
            report["kind"] == "rewrite"
                && report["run"] == run.get()
                && report["hash"] == product::hash(&report)?,
            "expected a current rewrite report"
        );
        let mut items = Vec::new();
        for row in report["items"].as_array().ok_or(InvalidReport)? {
            let mut fields = row.clone();
            let object = fields.as_object_mut().ok_or(InvalidReport)?;
            object.remove("origin");
            object.remove("criterion");
            items.push(serde_json::from_value(fields)?);
        }
        ensure!(!items.is_empty(), "empty rewrite report");
        Ok(Inventory { report, items })
    }

    fn approved_inventory(&self, run: RunId, hash: &str) -> Result<Inventory> {
        let list = self.inventory(run)?;
        ensure!(
            list.report["hash"] == hash && list.approved()?,
            "approve the current rewrite list first"
        );
        Ok(list)
    }

    /// Accept the exact changes and drops on the displayed list.
    ///
    /// # Errors
    /// Refuses a stale list, any omitted or extra ID, or a repeated decision.
    pub fn approve_rewrite(
        &self,
        run: RunId,
        expected: &str,
        operator: &str,
        changes: &[String],
        drops: &[String],
    ) -> Result<()> {
        let _lease = self.lock_workflow(run)?;
        let mut list = self.inventory(run)?;
        ensure!(
            list.report["decision"].is_null() && list.report["hash"] == expected,
            "expected the current undecided rewrite hash"
        );
        ensure!(
            list.decisions(changes, drops),
            "name every proposed change and drop exactly once"
        );
        let mut receipt = self.report_receipt(operator, expected)?;
        receipt["status"] = json!("approved");
        receipt["change"] = json!(changes);
        receipt["drop"] = json!(drops);
        check_strings(&receipt, Scanner::new(self.state_dir()?, &[]))?;
        list.report["decision"] = receipt;
        self.update_report(run, &list.report)
    }
}
