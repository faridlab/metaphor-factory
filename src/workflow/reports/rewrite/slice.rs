use std::path::Path;

use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

use super::{BTreeSet, Inventory, RunId, Store, WorkflowError, json, prompts};
use crate::{
    acceptance::Criteria,
    approval::ApprovalError,
    gates::Operation,
    git,
    handoff::Revision,
    workflow::{Inputs, PolicyDocument, Round, affected::Mode},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::workflow) struct Slice {
    report: i64,
    hash: String,
    #[serde(default)]
    ids: Vec<String>,
    old_gate: Option<String>,
    #[serde(default)]
    remove: bool,
}

impl PolicyDocument {
    pub(in crate::workflow) fn uses_rewrite(&self) -> bool {
        self.rewrite.is_some() || self.rewrite_slice.is_some()
    }

    pub(in crate::workflow) fn configure_rewrite(&mut self) -> Result<(), WorkflowError> {
        let Some(slice) = &self.rewrite_slice else {
            return Ok(());
        };
        let valid = if slice.remove {
            slice.ids.is_empty() && slice.old_gate.is_none()
        } else {
            !slice.ids.is_empty()
                && slice.ids.iter().all(|s| crate::model_policy::valid_id(s))
                && slice.ids.iter().collect::<BTreeSet<_>>().len() == slice.ids.len()
                && self.gates.iter().any(|gate| {
                    Some(gate.name()) == slice.old_gate.as_deref()
                        && matches!(gate.operation, Operation::Native { .. })
                        && !gate.reusable()
                })
        };
        if self.is_report()
            || self.bugfix.is_some()
            || self.refactor.is_some()
            || slice.report <= 0
            || slice.hash.len() != 64
            || !slice.hash.bytes().all(|b| b.is_ascii_hexdigit())
            || !valid
        {
            return Err(WorkflowError::InvalidSlice("expected a rewrite report, hash, distinct IDs and a native old_gate, or remove alone".into()));
        }
        // Every receipt of a slice is evidence. None may be skipped or reused.
        if self.selecting() && self.selection != Some(Mode::Full) {
            return Err(WorkflowError::InvalidSlice(
                "a rewrite slice runs every gate, set selection to full".into(),
            ));
        }
        if !slice.remove {
            self.review.require_criteria = true;
        }
        Ok(())
    }
}

impl Inventory {
    fn selected(&self, ids: &[String]) -> Result<Criteria> {
        let mut criteria = Criteria::new();
        for id in ids {
            let item = self
                .items
                .iter()
                .find(|i| i.id == *id && i.proposal != "drop")
                .ok_or_else(|| anyhow::anyhow!("unknown or dropped rewrite item {id}"))?;
            criteria.insert(item.criterion(), item.statement().to_owned());
        }
        Ok(criteria)
    }

    fn files(&self) -> Result<Vec<String>> {
        Ok(serde_json::from_value(self.report["files"].clone())?)
    }

    fn revision(&self) -> Result<Revision> {
        Ok(serde_json::from_value(self.report["revision"].clone())?)
    }

    fn protect(&self, root: &Path, base: Option<&Revision>) -> Result<()> {
        let paths = self.files()?;
        let revision = self.revision()?;
        let mut args = vec![
            "--no-replace-objects",
            "--literal-pathspecs",
            "diff",
            "--no-renames",
            "--diff-filter=DT",
            "--name-only",
            "-z",
        ];
        if base.is_none() {
            args.push("--cached");
        }
        args.push(revision.as_str());
        if let Some(base) = base {
            args.push(base.as_str());
        }
        args.push("--");
        args.extend(paths.iter().map(String::as_str));
        ensure!(
            git::output(root, &args)?.is_empty(),
            "old files must remain regular files until approved removal"
        );
        Ok(())
    }
}

fn invalid(error: &anyhow::Error) -> WorkflowError {
    WorkflowError::InvalidSlice(error.to_string())
}

impl Store {
    // Check before claiming the issue, including on resume and after owner input.
    pub(in crate::workflow) fn check_rewrite(
        &self,
        input: &Inputs<'_>,
    ) -> Result<(), WorkflowError> {
        self.preflight_rewrite(input).map_err(|e| invalid(&e))
    }

    fn preflight_rewrite(&self, input: &Inputs<'_>) -> Result<()> {
        let binding = self
            .connection
            .query_row(
                "SELECT report_id,hash,base,policy,operator IS NOT NULL
             FROM rewrite_runs WHERE run_id=?1",
                [input.run.get()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, bool>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some(slice) = &input.policy.document.rewrite_slice else {
            ensure!(
                binding.is_none(),
                "the registered run requires its rewrite policy"
            );
            return Ok(());
        };
        let report = RunId::new(slice.report)?;
        let list = self.approved_inventory(report, &slice.hash)?;
        ensure!(
            self.report_source(report)? == input.source.canonicalize()?,
            "wrong rewrite checkout"
        );
        let base = input.expected_base;
        git::output(
            input.source,
            &[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                list.revision()?.as_str(),
                base.as_str(),
            ],
        )?;
        if let Some((number, hash, revision, policy, removal)) = binding {
            ensure!(
                number == slice.report
                    && hash == slice.hash
                    && revision == base.as_str()
                    && removal == slice.remove
                    && policy.is_none_or(|p| p == input.policy.digest),
                "rewrite binding changed"
            );
        } else {
            ensure!(!slice.remove, "approve this removal run first");
        }
        list.protect(input.source, Some(base))?;
        if slice.remove {
            self.ready_for_removal(report, &list, base, input.policy.approval.as_ref())?;
        } else {
            list.selected(&slice.ids)?;
        }
        Ok(())
    }

    pub(crate) fn bind_rewrite(&self, input: &Inputs<'_>) -> Result<(), WorkflowError> {
        if let Some(slice) = &input.policy.document.rewrite_slice
            && !slice.remove
        {
            self.check_rewrite(input)?;
            self.connection
                .execute(
                    "INSERT INTO rewrite_runs(run_id,report_id,hash,base,policy,ids,old_gate)
                 VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(run_id) DO NOTHING",
                    params![
                        input.run.get(),
                        slice.report,
                        slice.hash,
                        input.expected_base.as_str(),
                        input.policy.digest,
                        serde_json::to_string(&slice.ids)?,
                        slice.old_gate
                    ],
                )
                .map_err(crate::store::StoreError::from)?;
        }
        Ok(())
    }

    // Approval refreshes the same list alongside the live DIT requirements.
    pub(crate) fn rewrite_criteria(
        &self,
        run: RunId,
        settings: Option<&crate::presence::Settings>,
    ) -> Result<Criteria, ApprovalError> {
        self.check_rewrite_criteria(run, crate::approval::Verification::Live(settings))
    }

    pub(crate) fn check_rewrite_criteria(
        &self,
        run: RunId,
        verification: crate::approval::Verification<'_>,
    ) -> Result<Criteria, ApprovalError> {
        let binding: Option<(i64, String, String, String)> = self
            .connection
            .query_row(
                "SELECT report_id,hash,ids,base FROM rewrite_runs WHERE run_id=?1",
                [run.get()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((number, hash, selection, base)) = binding else {
            return Ok(Criteria::new());
        };
        let report = RunId::new(number).map_err(crate::store::StoreError::from)?;
        let list = self
            .approved_inventory(report, &hash)
            .map_err(|_| ApprovalError::Evidence)?;
        let ids: Vec<String> = serde_json::from_str(&selection)?;
        if ids.is_empty() {
            let revision = base.try_into().map_err(|_| ApprovalError::Evidence)?;
            if let crate::approval::Verification::Live(settings) = verification {
                self.ready_for_removal(report, &list, &revision, settings)
                    .map_err(|_| ApprovalError::Evidence)?;
            }
        }
        list.selected(&ids).map_err(|_| ApprovalError::Evidence)
    }
}

impl Round<'_> {
    pub(in crate::workflow) fn guard_old_files(&self) -> Result<(), WorkflowError> {
        if let Some(slice) = &self.input.policy.document.rewrite_slice {
            let run = RunId::new(slice.report).map_err(crate::store::StoreError::from)?;
            if slice.remove {
                self.store.check_rewrite(self.input)?;
            } else {
                self.store
                    .approved_inventory(run, &slice.hash)
                    .and_then(|list| list.protect(self.checkout.path(), None))
                    .map_err(|e| invalid(&e))?;
            }
        }
        Ok(())
    }

    pub(in crate::workflow) fn loss_review(&self) -> Result<Option<String>, WorkflowError> {
        let input = self.input;
        let Some(slice) = &input.policy.document.rewrite_slice else {
            return Ok(None);
        };
        if slice.remove {
            return Ok(None);
        }
        let report = RunId::new(slice.report).map_err(crate::store::StoreError::from)?;
        let list = self
            .store
            .approved_inventory(report, &slice.hash)
            .map_err(|e| invalid(&e))?;
        let revision = list.revision().map_err(|e| invalid(&e))?;
        let files = input.policy.read_files(
            input.source,
            &revision,
            input.state_dir,
            self.cancel,
            &list.files().map_err(|e| invalid(&e))?,
        )?;
        let data = json!({"revision":revision,"files":files,"items":list.report["items"],
            "ids":slice.ids,"fallback":slice.old_gate})
        .to_string();
        Ok(Some(input.policy.document.prompts.render(
            prompts::LOSSES,
            &[("data", &prompts::data(&data))],
        )?))
    }
}
