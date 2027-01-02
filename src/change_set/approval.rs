use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{ChangeSets, Facts, State, checks::Evidence};
use crate::{history, presence::Proof, prompts::digest, safety};

// Field order is part of both protocols. Never serialize through a JSON map.
#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    version: u32,
    name: String,
    definition: String,
    issue: String,
    parts: Vec<Facts>,
    checks: Vec<Evidence>,
}

#[derive(Serialize)]
struct Revision<'a> {
    project: &'a str,
    revision: &'a str,
}

#[derive(Serialize)]
struct Statement<'a> {
    purpose: &'static str,
    version: u32,
    operation: &'static str,
    name: &'a str,
    digest: &'a str,
    parts: Vec<Revision<'a>>,
    operator: &'a str,
    method: &'a str,
    key: Option<&'a str>,
    signed_at: i64,
}

impl Record {
    pub(super) fn hash(&self) -> Result<String> {
        Ok(digest(&serde_json::to_vec(self)?))
    }

    fn statement(
        &self,
        operator: &str,
        method: &str,
        key: Option<&str>,
        signed_at: i64,
    ) -> Result<String> {
        let parts = self
            .parts
            .iter()
            .map(|part| Revision {
                project: &part.project,
                revision: part.revision.as_str(),
            })
            .collect();
        Ok(serde_json::to_string(&Statement {
            purpose: "metaphor-factory approval",
            version: 1,
            operation: "approve-change-set",
            name: &self.name,
            digest: &self.hash()?,
            parts,
            operator,
            method,
            key,
            signed_at,
        })?)
    }
}

impl State {
    fn approvals(&self) -> Result<()> {
        ensure!(!self.closed, "change set is closed");
        for (part, member) in self.pairs() {
            ensure!(
                member.approved,
                "{} needs run approval: {}",
                part.project,
                member.proof
            );
        }
        Ok(())
    }
}

impl ChangeSets<'_> {
    pub(super) fn record(&self, state: &State) -> Result<Record> {
        let parts = state.reviews()?;
        let checks = self.evidence(state, &parts)?;
        Ok(Record {
            version: 1,
            name: state.plan.name.clone(),
            definition: state.plan.definition.clone(),
            issue: state.plan.issue.clone(),
            parts,
            checks,
        })
    }

    pub(super) fn verify(&self, state: &State) -> Result<String> {
        let current = state.reviews()?;
        let saved = self
            .store
            .connection
            .query_row(
                "SELECT digest,record,operator,proof FROM change_set_approvals
             WHERE name=?1 ORDER BY id DESC LIMIT 1",
                [&state.plan.name],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let record = self.record(state);
        if let Some((_, prior, _, _)) = &saved {
            let old: Record = serde_json::from_str(prior)?;
            for (index, part) in current.iter().enumerate() {
                ensure!(
                    old.parts.get(index) == Some(part),
                    "{} changed since change set approval",
                    part.project
                );
            }
            if let Ok(candidate) = &record {
                for (index, check) in candidate.checks.iter().enumerate() {
                    ensure!(
                        old.checks.get(index) == Some(check),
                        "{} evidence changed since approval",
                        check.description()
                    );
                }
            }
        }
        let record = record?;
        state.approvals()?;
        let (hash, bytes, operator, raw) = saved.context("change set approval required")?;
        let proof: Proof = serde_json::from_str(&raw)?;
        ensure!(
            hash == record.hash()? && bytes == serde_json::to_string(&record)?,
            "check evidence or definition changed since approval"
        );
        Proof::check_digest(Some(&proof), self.settings, |method, key, time| {
            record.statement(&operator, method, key, time)
        })?;
        Ok(hash)
    }

    /// # Errors
    /// Requires interactive confirmation of current evidence and all run approvals.
    pub fn approve(&self, name: &str, expected: &str, operator: &str) -> Result<()> {
        crate::presence::check_requirement(self.settings)?;
        let _lock = self.lock(name)?;
        let operator = self.store.approval_operator(operator)?;
        let state = self.load(name)?;
        let record = self.record(&state).context(history::Refused::Evidence(
            "change set evidence is incomplete",
        ))?;
        state
            .approvals()
            .context(history::Refused::Evidence("run approval required"))?;
        ensure!(
            record.hash()? == expected,
            history::Refused::Evidence("change set digest changed")
        );
        safety::require_operator()?;
        for part in &record.parts {
            eprintln!("{}  {}", part.project, part.revision.as_str());
        }
        let db = &self.store.connection;
        let now = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let proof = Proof::confirm_digest(
            self.settings,
            now,
            &format!("Approve Factory change set {name} at {}", &expected[..12]),
            "the change set digest",
            expected,
            |method, key, time| record.statement(operator, method, key, time),
        )?;
        let tx = history::immediate(db)?;
        let fresh = self.load(name)?;
        fresh.approvals()?;
        let current = self.record(&fresh)?;
        ensure!(
            current.hash()? == expected,
            history::Refused::Evidence("change set changed during confirmation")
        );
        Proof::check_digest(Some(&proof), self.settings, |method, key, time| {
            current.statement(operator, method, key, time)
        })?;
        tx.execute("INSERT INTO change_set_approvals(name,digest,record,operator,proof) VALUES(?1,?2,?3,?4,?5)",
            params![name,expected,serde_json::to_string(&current)?,operator,serde_json::to_string(&proof)?])?;
        let data = json!(proof);
        history::append(&tx,&history::Entry::change_set(name).policy(expected).details(json!({
            "operator":operator,"proof":data["details"],"statement":data["statement"].as_str().map(|s|digest(s.as_bytes()))
        })))?;
        tx.commit()?;
        Ok(())
    }
}
