//! Only a production approval can be consumed. Other proof files are evidence.
use super::{
    Action, Context, Deserialize, Kind, Operator, Path, Record, Refused, Release, Result,
    Serialize, Session, Store, Value, digest, ensure, fs, hash, json, now, receipts, safety,
};
use crate::{
    presence::{self, Proof},
    secret_scan::fingerprint,
};

pub(super) struct Authority<'a> {
    pub settings: &'a presence::Settings,
    pub owner: Option<&'a str>,
    pub config: &'a Path,
}

impl Action {
    pub(crate) fn recovery_operator(&self) -> Option<&str> {
        match self {
            Self::Back { operator, .. } | Self::Settle { operator, .. } => operator.as_deref(),
            _ => None,
        }
    }

    pub(super) fn require_name(&self, operator: &Operator<'_>) -> Result<()> {
        ensure!(
            operator.approval.is_none()
                || !matches!(self, Self::Back { .. } | Self::Settle { .. })
                || self.recovery_operator().is_some(),
            "--operator is required for deploy back and deploy settle when approval is configured"
        );
        Ok(())
    }

    pub(super) fn authority<'a>(
        &'a self,
        operator: &Operator<'a>,
        store: &Store,
    ) -> Result<Option<Authority<'a>>> {
        let owner = self
            .recovery_operator()
            .map(|name| store.approval_operator(name))
            .transpose()?;
        Ok(operator.approval.map(|settings| Authority {
            settings,
            owner,
            config: operator.config,
        }))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Choice<'a> {
    Approve,
    Back,
    Settle(&'a str, &'a str),
}

impl Choice<'_> {
    fn operation(self) -> &'static str {
        match self {
            Self::Approve => "approve-deployment",
            Self::Back => "approve-way-back",
            Self::Settle(..) => "settle-deployment",
        }
    }
}

#[derive(Serialize)]
struct Statement<'a> {
    purpose: &'static str,
    version: u32,
    operation: &'static str,
    target: &'a str,
    kind: &'a Kind,
    environment: &'a str,
    configuration: &'a str,
    release: &'a str,
    release_version: &'a str,
    previous: &'a str,
    digest: &'a str,
    database: Option<&'static str>,
    observed: Option<&'a str>,
    reason: Option<&'a str>,
    operator: &'a str,
    method: &'a str,
    key: Option<&'a str>,
    signed_at: i64,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Confirmation {
    operation: String,
    digest: String,
    method: String,
    key: Option<String>,
    signed_at: i64,
}

pub(super) struct Subject<'a> {
    pub session: &'a Session<'a>,
    pub release: &'a Release,
    pub previous: &'a str,
    pub id: &'a str,
    pub choice: Choice<'a>,
}

impl Subject<'_> {
    pub(super) fn bytes(
        &self,
        operator: &str,
        method: &str,
        key: Option<&str>,
        signed_at: i64,
    ) -> Result<String> {
        let host = &self.session.host;
        let (observed, reason) = match self.choice {
            Choice::Settle(version, text) => (Some(version), Some(text)),
            _ => (None, None),
        };
        Ok(serde_json::to_string(&Statement {
            purpose: "metaphor-factory approval",
            version: 1,
            operation: self.choice.operation(),
            target: self.session.name,
            kind: &host.config.kind,
            environment: &host.config.environment,
            configuration: &host.binding,
            release: &self.release.digest,
            release_version: &self.release.version,
            previous: self.previous,
            digest: self.id,
            database: matches!(self.choice, Choice::Back).then_some("restore"),
            observed,
            reason,
            operator,
            method,
            key,
            signed_at,
        })?)
    }

    fn line(&self) -> String {
        let kind = match self.session.host.config.kind {
            Kind::Production => "production",
            Kind::Test => "test",
        };
        let target = self.session.name;
        let version = &self.release.version;
        let previous = self.previous;
        let short = &self.id[..12];
        match self.choice {
            Choice::Approve => format!(
                "Approve deployment to {target} ({kind}) {previous} to {version} at {short}"
            ),
            Choice::Back => format!(
                "Return {target} ({kind}) from {version} to {previous} and restore the database at {short}"
            ),
            Choice::Settle(observed, _) => format!(
                "Settle {target} ({kind}) {previous} to {version}, now {observed}, at {short}. Stack unchanged"
            ),
        }
    }

    fn summary(&self, proof: &Proof) -> Result<Confirmation> {
        Ok(Confirmation {
            operation: self.choice.operation().into(),
            digest: self.id.into(),
            method: proof.details.method.clone(),
            key: proof.details.key.clone(),
            signed_at: proof.signed_at()?,
        })
    }

    pub(super) fn confirm(
        &self,
        authority: &Authority<'_>,
        owner: &str,
    ) -> Result<(Proof, Confirmation)> {
        let host = &self.session.host;
        let config = digest(&fs::read(authority.config)?);
        let settings = Some(authority.settings);
        super::release::semver(self.previous)?;
        super::release::semver(&self.release.version)?;
        let line = self.line();
        if let Choice::Settle(_, reason) = self.choice {
            eprintln!("Reason: {reason}");
        }
        eprintln!("{line}");
        let build = |method: &str, key: Option<&str>, time| self.bytes(owner, method, key, time);
        let proof = Proof::confirm_digest(
            settings,
            i64::try_from(now()? / 1000)?,
            &line,
            "the deployment digest",
            self.id,
            build,
        )?;
        ensure!(
            config == digest(&fs::read(authority.config)?)
                && host.config.binding()? == host.binding,
            "deployment configuration changed during confirmation"
        );
        host.supported()?;
        Proof::check_digest(Some(&proof), settings, build)?;
        let summary = self.summary(&proof)?;
        Ok((proof, summary))
    }

    fn check(&self, saved: &Value) -> Result<Option<Confirmation>> {
        let proof: Option<Proof> = serde_json::from_value(saved["proof"].clone())?;
        let settings = self.session.authority.as_ref().map(|a| a.settings);
        Proof::check_digest(proof.as_ref(), settings, |method, key, time| {
            let owner = saved["operator"]
                .as_str()
                .context("missing approval operator")?;
            if matches!(self.choice, Choice::Approve) {
                ensure!(
                    saved["approval"]["operator_hash"]
                        == fingerprint(Some(&self.session.root), &format!("operator {owner}"))?,
                    "production approval operator changed"
                );
            }
            self.bytes(owner, method, key, time)
        })?;
        proof.as_ref().map(|p| self.summary(p)).transpose()
    }

    pub(super) fn approval(&self, saved: &Value) -> Result<Option<Confirmation>> {
        let mut expected = self.session.binding(self.release, self.previous);
        let approval = &saved["approval"];
        expected["operator_hash"] = approval["operator_hash"].clone();
        expected["at_ms"] = approval["at_ms"].clone();
        ensure!(
            *approval == expected
                && hash(approval)? == self.id
                && saved["signature"]
                    == fingerprint(Some(&self.session.root), &format!("approval {}", self.id))?,
            Refused::Evidence("wrong or used production approval")
        );
        self.check(saved)
    }
}

impl Session<'_> {
    pub(super) fn confirm_recovery(
        &self,
        record: &mut Record,
        id: &str,
        choice: Choice<'_>,
    ) -> Result<()> {
        let authority = self
            .authority
            .as_ref()
            .context("missing approval settings")?;
        let owner = authority.owner.context("--operator is required")?;
        let history = self.host.finished_history()?;
        if matches!(choice, Choice::Back) {
            ensure!(
                record.changes(&history)?.1.is_none(),
                "rollback already recorded. Run deploy show {} to reconcile the deployment",
                self.name
            );
        }
        let subject = Subject {
            session: self,
            release: &record.release,
            previous: &record.previous,
            id,
            choice,
        };
        let (proof, summary) = subject.confirm(authority, owner)?;
        ensure!(
            self.current()?.context("missing deployment")?.view()?["digest"] == id,
            "deployment changed during confirmation"
        );
        ensure!(
            hash(&history)? == hash(&self.host.finished_history()?)?,
            "history changed during confirmation"
        );
        if let Choice::Settle(version, _) = choice {
            ensure!(
                self.host.version()? == version,
                "running version changed during confirmation"
            );
        }
        self.write(
            &format!("{}-{id}.json", choice.operation()),
            &json!({"operator":owner,"proof":proof}),
        )?;
        safety::check()?;
        record.confirmations.push(summary);
        Ok(())
    }
}

fn status(mut summary: Value, checked: Result<()>) -> Value {
    summary["verified"] = json!(checked.is_ok());
    summary["problem"] = json!(checked.err().map(|error| error.to_string()));
    summary
}

impl Session<'_> {
    fn verify_entry(&self, record: &Record, entry: &Confirmation) -> Result<()> {
        let id = entry.digest.as_str();
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid confirmation digest"
        );
        let choice = match entry.operation.as_str() {
            "approve-deployment" => {
                ensure!(
                    record.production_approval.as_deref() == Some(id),
                    "approval digest changed"
                );
                Choice::Approve
            }
            "approve-way-back" => Choice::Back,
            "settle-deployment" => {
                let settled = record.settlement.as_ref().context("missing settlement")?;
                ensure!(settled.digest == id, "settlement digest changed");
                Choice::Settle(&settled.version, &settled.reason)
            }
            _ => anyhow::bail!("unknown deployment confirmation"),
        };
        let subject = Subject {
            session: self,
            release: &record.release,
            previous: &record.previous,
            id,
            choice,
        };
        let approval = matches!(choice, Choice::Approve);
        let prefix = if approval { "used-" } else { "" };
        let file = self
            .root
            .join(format!("{prefix}{}-{id}.json", choice.operation()));
        ensure!(file.try_exists()?, "missing confirmation file");
        let saved = receipts::read(&file)?;
        // Settlement can use settings different from the original deployment.
        if let Some(text) = saved["proof"]["statement"].as_str() {
            let statement: Value = serde_json::from_str(text)?;
            ensure!(
                statement["configuration"]
                    .as_str()
                    .is_none_or(|binding| binding == self.host.binding),
                "deployment settings changed after this confirmation. It cannot be checked with the current settings"
            );
        }
        let actual = if approval {
            subject.approval(&saved)?
        } else {
            let prior = receipts::load(&self.root.join(format!("{id}.json")), self.name)?
                .context("missing confirmed deployment snapshot")?;
            ensure!(
                prior.view()?["digest"] == id
                    && prior.previous == record.previous
                    && hash(&prior.release)? == hash(&record.release)?
                    && prior.configuration == record.configuration,
                "confirmed deployment changed"
            );
            subject.check(&saved)?
        };
        ensure!(
            actual.as_ref() == Some(entry),
            "confirmation details changed"
        );
        Ok(())
    }

    fn pending_approval(&self, path: &Path) -> Result<Value> {
        let saved = receipts::read(path)?;
        let approval = &saved["approval"];
        let id = hash(approval)?;
        let release = serde_json::from_value(approval["release"].clone())?;
        let previous = approval["previous"]
            .as_str()
            .context("missing previous version")?;
        let subject = Subject {
            session: self,
            release: &release,
            previous,
            id: &id,
            choice: Choice::Approve,
        };
        let proof = &saved["proof"];
        let time = serde_json::from_value::<Proof>(proof.clone())
            .ok()
            .and_then(|p| p.signed_at().ok());
        let summary = json!({"operation":Choice::Approve.operation(),"digest":id,
            "method":proof["details"]["method"].as_str().unwrap_or("unsigned"),"key":proof["details"]["key"],"signed_at":time});
        let checked = subject.approval(&saved).and_then(|_| self.unspent(&id));
        Ok(status(summary, checked))
    }

    pub(super) fn unspent(&self, id: &str) -> Result<()> {
        ensure!(
            !self.root.join(format!("used-{id}.json")).try_exists()?
                && !self
                    .root
                    .join(format!("used-approve-deployment-{id}.json"))
                    .try_exists()?,
            Refused::Evidence("wrong or used production approval")
        );
        Ok(())
    }

    pub fn show(&self) -> Result<Value> {
        let mut view = self.reconciled()?;
        if view["record"]["confirmations"].is_array() {
            let record: Record = serde_json::from_value(view["record"].clone())?;
            view["confirmations"] = Value::Array(
                record
                    .confirmations
                    .iter()
                    .map(|entry| status(json!(entry), self.verify_entry(&record, entry)))
                    .collect(),
            );
        }
        if self.authority.is_some() {
            let path = self.root.join("approval.json");
            if path.try_exists()? {
                view["approval"] = self
                    .pending_approval(&path)
                    .unwrap_or_else(|error| status(json!({}), Err(error)));
            }
        }
        self.suggest_back(&mut view);
        Ok(view)
    }

    pub(super) fn suggest_back(&self, view: &mut Value) {
        if self.authority.is_some()
            && let Some(command) = view["command"].as_str()
        {
            view["command"] = json!(format!("{command} --operator \"$USER\""));
        }
    }
}
