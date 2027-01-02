mod providers;

use self::providers::Providers;
use super::{Method, Settings, Signer, confirm_text, decode, protection, public_key, verify};
use crate::{approval::Approval, dit::DitError};
use crate::{
    prompts::digest,
    run::RunId,
    store::{PRESENCE_VERSION, Store},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Write};

const PROVIDER_VERSION: u64 = 2;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
pub struct Details {
    pub(crate) method: String,
    pub(crate) key: Option<String>,
    enrolment: Option<String>,
}

#[derive(Serialize)]
pub struct Audit {
    #[serde(flatten)]
    details: Details,
    signed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covers_providers: Option<bool>,
    verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Proof {
    pub(crate) details: Details,
    statement: String,
    signature: Option<Vec<u8>>,
}

#[derive(Serialize)]
struct Accepted {
    id: String,
    severity: String,
}

// Field order and compact JSON are part of the signed format.
#[derive(Serialize)]
struct Statement<'a> {
    purpose: &'static str,
    version: u64,
    operation: &'static str,
    run: i64,
    attempt: i64,
    issue: Option<String>,
    revision: String,
    policy: String,
    accepted_findings: Vec<Accepted>,
    skipped_gates: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    providers: Option<Providers>,
    operator: String,
    method: &'a str,
    key: Option<&'a str>,
    signed_at: i64,
}

struct Subject {
    run: i64,
    attempt: i64,
    revision: String,
    policy: String,
    operator: String,
}

impl Subject {
    fn from_approval(approval: &Approval) -> Self {
        Self {
            run: approval.run.get(),
            attempt: approval.attempt,
            revision: approval.tested.as_str().to_owned(),
            policy: approval.policy.clone(),
            operator: approval.operator.clone(),
        }
    }

    fn load(db: &Connection, run: RunId, attempt: i64) -> rusqlite::Result<Self> {
        db.query_row(
            "SELECT revision,policy,operator FROM approvals WHERE run_id=?1 AND attempt_id=?2",
            (run.get(), attempt),
            |row| {
                Ok(Self {
                    run: run.get(),
                    attempt,
                    revision: row.get(0)?,
                    policy: row.get(1)?,
                    operator: row.get(2)?,
                })
            },
        )
    }

    fn statement<'a>(
        self,
        db: &Connection,
        details: &'a Details,
        signed_at: i64,
        version: u64,
    ) -> Result<Statement<'a>> {
        let issue = db
            .query_row(
                "SELECT issue_id FROM run_coordination WHERE run_id=?1",
                [self.run],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let accepted_findings = db
            .prepare(
                "SELECT d.finding_id,f.severity FROM finding_decisions d
             JOIN review_findings f ON f.attempt_id=d.attempt_id AND f.id=d.finding_id
             WHERE d.attempt_id=?1 AND d.revision=?2 AND d.policy=?3 AND d.disposition='accepted'
             ORDER BY d.finding_id,f.severity",
            )?
            .query_map(params![self.attempt, self.revision, self.policy], |row| {
                Ok(Accepted {
                    id: row.get(0)?,
                    severity: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let skipped_gates = skipped(db, self.run, &self.revision)?;
        Ok(Statement {
            purpose: "metaphor-factory approval",
            version,
            operation: "approve-run",
            run: self.run,
            attempt: self.attempt,
            issue,
            revision: self.revision,
            policy: self.policy,
            accepted_findings,
            skipped_gates,
            providers: (version == PROVIDER_VERSION)
                .then(|| Providers::load(db, self.run, self.attempt))
                .transpose()?,
            operator: self.operator,
            method: &details.method,
            key: details.key.as_deref(),
            signed_at,
        })
    }
}

pub(crate) fn skipped(db: &Connection, run: i64, revision: &str) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT gate FROM gate_decisions WHERE run_id=?1 AND revision=?2 AND outcome='skipped' ORDER BY gate")?
        .query_map((run,revision),|row|row.get(0))?.collect()
}

impl Details {
    pub(crate) fn comment(&self, evidence: &mut String) {
        evidence.push_str(" Approval method ");
        evidence.push_str(&self.method);
        if let Some(key) = &self.key {
            evidence.push_str(" with key ");
            evidence.push_str(key);
        }
        evidence.push('.');
    }
}

// Terminal confirmations never need to locate the helper or read a key file.
struct DigestSigner<'a>(Option<&'a Settings>);

impl Signer for DigestSigner<'_> {
    fn sign(&self, message: &[u8], reason: &str) -> Result<super::helper::Signed> {
        let settings = self.0.context("missing approval settings")?;
        #[cfg(test)]
        if let Some(signer) = &settings.test_signer {
            return signer.sign(message, reason);
        }
        super::Helper::new(settings)?.sign(message, reason)
    }
}

// Touch ID reads the pin when selecting or verifying the key. Terminal
// confirmations also need a current pin, even though they use no key.
fn check_terminal_pin(settings: Option<&Settings>) -> Result<()> {
    if let Some(config) = settings
        && config.pinned()
    {
        config.keys()?;
    }
    Ok(())
}

impl Proof {
    pub(crate) fn prepare(
        db: &Connection,
        approval: &Approval,
        settings: &Settings,
    ) -> Result<Self> {
        Self::prepare_statement(Some(settings), |details| {
            let now = db.query_row("SELECT unixepoch()", [], |row| row.get(0))?;
            Ok(serde_json::to_string(
                &Subject::from_approval(approval).statement(db, details, now, PROVIDER_VERSION)?,
            )?)
        })
    }

    pub(crate) fn prepare_statement(
        settings: Option<&Settings>,
        bytes: impl FnOnce(&Details) -> Result<String>,
    ) -> Result<Self> {
        super::check_requirement(settings)?;
        let (method, key, enrolment) = match settings.map_or(Method::Terminal, |s| s.presence) {
            Method::Terminal => {
                check_terminal_pin(settings)?;
                ("terminal", None, None)
            }
            Method::TouchId => {
                let settings = settings.context("missing Touch ID settings")?;
                let (id, _) = settings
                    .keys()?
                    .pop()
                    .context("enrol a Touch ID key before approving")?;
                (
                    "touch-id",
                    Some(id),
                    Some(protection(&settings.enrolment).to_owned()),
                )
            }
        };
        let details = Details {
            method: method.into(),
            key,
            enrolment,
        };
        let statement = bytes(&details)?;
        Ok(Self {
            details,
            statement,
            signature: None,
        })
    }

    pub(crate) fn confirm(&mut self, approval: &Approval, signer: &dyn Signer) -> Result<()> {
        let revision = approval.tested.as_str();
        let reason = format!(
            "Approve Factory run {} at {}",
            approval.run.get(),
            &revision[..12]
        );
        self.confirm_statement(signer, &reason, "the tested revision", revision)
    }

    pub(crate) fn confirm_statement(
        &mut self,
        signer: &dyn Signer,
        reason: &str,
        label: &str,
        answer: &str,
    ) -> Result<()> {
        if self.details.key.is_some() {
            return self.sign(reason, signer);
        }
        let mut out = io::stderr().lock();
        writeln!(out, "Type {label} to confirm: {answer}")?;
        confirm_text(answer, &mut out)
    }

    pub(crate) fn sign(&mut self, reason: &str, signer: &dyn Signer) -> Result<()> {
        let expected = self.details.key.as_ref().context("missing signing key")?;
        let response = signer.sign(self.statement.as_bytes(), reason)?;
        ensure!(response.format == 1, "invalid helper signature format");
        let public = public_key(&response.public_key)?;
        ensure!(
            expected == &digest(&public),
            "helper key is not the active enrolled key. Check approval status"
        );
        let raw = decode::<64>(&response.signature).context("invalid signature from helper")?;
        verify(&public, self.statement.as_bytes(), &raw)?;
        self.signature = Some(raw.to_vec());
        Ok(())
    }

    pub(crate) fn confirm_digest(
        settings: Option<&Settings>,
        time: i64,
        reason: &str,
        label: &str,
        hash: &str,
        build: impl FnOnce(&str, Option<&str>, i64) -> Result<String>,
    ) -> Result<Self> {
        let mut proof = Self::prepare_statement(settings, |details| {
            build(&details.method, details.key.as_deref(), time)
        })?;
        proof.confirm_statement(&DigestSigner(settings), reason, label, hash)?;
        Ok(proof)
    }

    pub(crate) fn signed_at(&self) -> Result<i64> {
        let stored: Value = serde_json::from_str(&self.statement)?;
        stored["signed_at"]
            .as_i64()
            .context("missing approval time")
    }

    pub(crate) fn check_digest(
        proof: Option<&Self>,
        settings: Option<&Settings>,
        build: impl FnOnce(&str, Option<&str>, i64) -> Result<String>,
    ) -> Result<()> {
        let Some(proof) = proof else {
            return unsigned(settings);
        };
        let expected = build(
            &proof.details.method,
            proof.details.key.as_deref(),
            proof.signed_at()?,
        )?;
        proof.verify_statement(&expected, settings)
    }

    pub(crate) fn save(
        self,
        db: &Connection,
        approval: &Approval,
        settings: &Settings,
    ) -> Result<Details> {
        self.check(db, Subject::from_approval(approval), Some(settings))?;
        if self.details.key.is_some() {
            ensure!(
                self.details.enrolment.as_deref() == Some(protection(&settings.enrolment)),
                "enrolment protection changed. Approve again"
            );
        }
        db.execute("INSERT INTO approval_proofs(run_id,attempt_id,method,statement,signature,key,enrolment)
            VALUES (?1,?2,?3,?4,?5,?6,?7)
            ON CONFLICT(run_id,attempt_id) DO UPDATE SET method=excluded.method,statement=excluded.statement,
            signature=excluded.signature,key=excluded.key,enrolment=excluded.enrolment",
            params![approval.run.get(),approval.attempt,self.details.method,self.statement,self.signature,self.details.key,self.details.enrolment])?;
        Ok(self.details)
    }

    pub(super) fn read(
        db: &Connection,
        run: RunId,
        attempt: i64,
    ) -> rusqlite::Result<Option<Self>> {
        db.query_row(
            "SELECT method,statement,signature,key,enrolment FROM approval_proofs
             WHERE run_id=?1 AND attempt_id=?2",
            (run.get(), attempt),
            |row| {
                Ok(Self {
                    details: Details {
                        method: row.get(0)?,
                        key: row.get(3)?,
                        enrolment: row.get(4)?,
                    },
                    statement: row.get(1)?,
                    signature: row.get(2)?,
                })
            },
        )
        .optional()
    }

    fn check(&self, db: &Connection, subject: Subject, settings: Option<&Settings>) -> Result<()> {
        let details = &self.details;
        self.check_method(settings)?;
        let stored: Value = serde_json::from_str(&self.statement)
            .context("invalid approval statement. Approve again")?;
        let Some(version @ (1 | PROVIDER_VERSION)) = stored["version"].as_u64() else {
            anyhow::bail!("unsupported approval statement version. Approve again");
        };
        let time = stored["signed_at"]
            .as_i64()
            .context("missing approval time. Approve again")?;
        let changed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM reviews WHERE run_id=?1 AND attempt_id=?2
                AND (revision!=?3 OR policy!=?4))",
            params![
                subject.run,
                subject.attempt,
                subject.revision,
                subject.policy
            ],
            |r| r.get(0),
        )?;
        let expected = subject.statement(db, details, time, version)?;
        let values = serde_json::to_value(&expected)?;
        for field in [
            "purpose",
            "version",
            "operation",
            "run",
            "attempt",
            "issue",
            "revision",
            "policy",
            "accepted_findings",
            "skipped_gates",
            "providers",
            "operator",
            "method",
            "key",
        ] {
            ensure!(
                stored[field] == values[field],
                "approval {} changed. Review and approve again",
                field.replace('_', " ")
            );
        }
        ensure!(
            !changed,
            "review revision or policy changed. Review and approve again"
        );
        self.verify_statement(&serde_json::to_string(&expected)?, settings)
    }

    fn check_method(&self, settings: Option<&Settings>) -> Result<()> {
        super::check_requirement(settings)?;
        ensure!(
            self.details.method != "terminal"
                || settings.is_none_or(|s| s.presence != Method::TouchId),
            "terminal approval is insufficient. Approve again with Touch ID"
        );
        Ok(())
    }

    pub(crate) fn verify_statement(
        &self,
        expected: &str,
        settings: Option<&Settings>,
    ) -> Result<()> {
        self.check_method(settings)?;
        let details = &self.details;
        ensure!(
            expected == self.statement,
            "approval bytes changed. Approve again"
        );
        match details.method.as_str() {
            "terminal" => {
                check_terminal_pin(settings)?;
                ensure!(
                    self.signature.is_none()
                        && details.key.is_none()
                        && details.enrolment.is_none(),
                    "invalid terminal proof. Approve again at a terminal"
                );
            }
            "touch-id" => {
                let config = settings
                    .context("configure the original enrolment to verify this Touch ID approval")?;
                let (_, public) = config
                    .keys()?
                    .into_iter()
                    .find(|(id, _)| details.key.as_ref() == Some(id))
                    .context(
                        "signing key no longer enrolled. Restore its entry or approve again",
                    )?;
                ensure!(
                    details.enrolment.is_some(),
                    "missing enrolment protection. Approve again"
                );
                verify(
                    &public,
                    self.statement.as_bytes(),
                    self.signature
                        .as_deref()
                        .context("missing signature. Approve again")?,
                )?;
            }
            _ => anyhow::bail!("unknown approval method. Approve again at a terminal"),
        }
        Ok(())
    }
}

fn checked(
    db: &Connection,
    subject: Subject,
    proof: Option<&Proof>,
    settings: Option<&Settings>,
) -> Result<()> {
    if let Some(row) = proof {
        return row.check(db, subject, settings);
    }
    unsigned(settings)
}

fn unsigned(settings: Option<&Settings>) -> Result<()> {
    super::check_requirement(settings)?;
    if let Some(config) = settings {
        let method = match config.presence {
            Method::TouchId => "with Touch ID",
            Method::Terminal => "at a terminal",
        };
        anyhow::bail!("unsigned approval. Approve again {method}");
    }
    Ok(())
}

impl Audit {
    pub(crate) fn read(
        db: &Connection,
        version: u32,
        run: RunId,
        attempt: i64,
        settings: Option<&Settings>,
    ) -> rusqlite::Result<Self> {
        let proof = if version >= PRESENCE_VERSION {
            Proof::read(db, run, attempt)?
        } else {
            None
        };
        let result = checked(
            db,
            Subject::load(db, run, attempt)?,
            proof.as_ref(),
            settings,
        );
        let (signed_at, covers_providers) = proof.as_ref().map_or((None, None), |row| {
            let stored = serde_json::from_str::<Value>(&row.statement).unwrap_or_default();
            (
                stored["signed_at"].as_i64(),
                Some(stored["version"] == PROVIDER_VERSION),
            )
        });
        let verified = proof.is_some() && result.is_ok();
        let details = proof.map_or_else(
            || Details {
                method: "unsigned".into(),
                key: None,
                enrolment: None,
            },
            |row| row.details,
        );
        Ok(Self {
            details,
            signed_at,
            covers_providers,
            verified,
            error: result.err().map(|error| error.to_string()),
        })
    }
}

#[derive(Clone, Copy)]
pub struct Check<'a> {
    pub store: &'a Store,
    pub run: RunId,
    pub settings: Option<&'a Settings>,
}

impl Check<'_> {
    fn current(
        &self,
        revision: &str,
        approval: Option<&Approval>,
        reference: Option<&str>,
    ) -> Result<Option<Details>> {
        let db = &self.store.connection;
        let attempt: i64 = db
            .query_row(
                "SELECT attempt_id FROM reviews WHERE run_id=?1
             AND attempt_id=(SELECT max(id) FROM attempts WHERE run_id=?1)",
                [self.run.get()],
                |r| r.get(0),
            )
            .context("missing current review. Review and approve again")?;
        let subject = Subject::load(db, self.run, attempt)
            .context("missing current approval. Approve again")?;
        let proof = Proof::read(db, self.run, attempt)?;
        if let Some(item) = approval {
            ensure!(
                item.policy == subject.policy && item.operator == subject.operator,
                "approval policy or operator changed. Approve again"
            );
        }
        checked(db, subject, proof.as_ref(), self.settings)?;
        let matches: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM reviews r JOIN approvals a
             USING(run_id,attempt_id,revision,policy)
             WHERE r.run_id=?1 AND r.attempt_id=?2 AND r.revision=?3)",
            (self.run.get(), attempt, revision),
            |r| r.get(0),
        )?;
        ensure!(
            matches,
            "approval revision or policy changed. Review and approve again"
        );
        let details = proof.map(|row| row.details);
        if details.is_some()
            && let Some(reference) = reference
        {
            ensure!(
                self.store.issue_binding(self.run)?.as_deref() == Some(reference),
                "approval issue changed. Check the issue and approve again"
            );
        }
        if let Some(item) = approval {
            ensure!(
                item.run.get() == self.run.get()
                    && item.attempt == attempt
                    && item.proof == details,
                "approval changed. Approve again"
            );
        }
        Ok(details)
    }

    pub(crate) fn publication(
        self,
        revision: &str,
        approval: Option<&Approval>,
        reference: &str,
    ) -> Result<(), DitError> {
        let tx = self.store.connection.unchecked_transaction()?;
        self.current(revision, approval, Some(reference))
            .map_err(DitError::Presence)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn attach(self, approval: &mut Approval) -> Result<()> {
        approval.proof = self.current(approval.tested.as_str(), None, None)?;
        Ok(())
    }
}

impl Store {
    pub(crate) fn check_presence(
        &self,
        run: RunId,
        revision: &str,
        settings: Option<&Settings>,
    ) -> Result<()> {
        let tx = self
            .connection
            .is_autocommit()
            .then(|| self.connection.unchecked_transaction())
            .transpose()?;
        Check {
            store: self,
            run,
            settings,
        }
        .current(revision, None, None)?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(())
    }
}
