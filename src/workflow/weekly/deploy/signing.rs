//! Only a production approval can be consumed. Other proof files are evidence.
use super::{
    Action, Context, Deserialize, Kind, Operator, Path, Record, Refused, Release, Result,
    Serialize, Session, Store, Value, digest, ensure, fs, hash, json, now, receipts, safety,
};
use crate::hotfix::approval::{Coverage, Fact};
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
            Self::Widen { operator, .. }
            | Self::Back { operator, .. }
            | Self::Settle { operator, .. } => operator.as_deref(),
            _ => None,
        }
    }

    pub(super) fn require_name(&self, operator: &Operator<'_>) -> Result<()> {
        if matches!(
            self,
            Self::Approve { .. }
                | Self::Widen { .. }
                | Self::Back { .. }
                | Self::Settle { .. }
                | Self::Start { .. }
        ) {
            presence::check_requirement(operator.approval)?;
        }
        ensure!(
            operator.approval.is_none()
                || !matches!(
                    self,
                    Self::Widen { .. } | Self::Back { .. } | Self::Settle { .. }
                )
                || self.recovery_operator().is_some(),
            "--operator is required for deploy widen, deploy back and deploy settle when approval is configured"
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
    Keep,
    Widen(u8, u8, &'a str),
    Settle(&'a str, &'a str),
}

impl Choice<'_> {
    fn operation(self) -> &'static str {
        match self {
            Self::Approve => "approve-deployment",
            Self::Back | Self::Keep => "approve-way-back",
            Self::Widen(..) => "widen-deployment",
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
    #[serde(skip_serializing_if = "Option::is_none")]
    from_share: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    share: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hotfixes: Option<&'a [Fact]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
    operator: &'a str,
    method: &'a str,
    key: Option<&'a str>,
    signed_at: i64,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Confirmation {
    pub(super) operation: String,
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

struct Fields<'a> {
    target: &'a str,
    kind: &'a Kind,
    environment: &'a str,
    configuration: &'a str,
    release: &'a str,
    version: &'a str,
    previous: &'a str,
    id: &'a str,
    choice: Choice<'a>,
    first_share: Option<u8>,
    coverage: Option<&'a Coverage>,
}

impl Fields<'_> {
    fn bytes(
        &self,
        operator: &str,
        method: &str,
        key: Option<&str>,
        signed_at: i64,
    ) -> Result<String> {
        let (observed, reason) = match self.choice {
            Choice::Settle(version, text) => (Some(version), Some(text)),
            _ => (None, None),
        };
        let (from_share, share, evidence) = match self.choice {
            Choice::Approve => (None, self.first_share, None),
            Choice::Widen(from, to, text) => (Some(from), Some(to), Some(text)),
            _ => (None, None, None),
        };
        Ok(serde_json::to_string(&Statement {
            purpose: "metaphor-factory approval",
            version: 1,
            operation: self.choice.operation(),
            target: self.target,
            kind: self.kind,
            environment: self.environment,
            configuration: self.configuration,
            release: self.release,
            release_version: self.version,
            previous: self.previous,
            digest: self.id,
            database: match self.choice {
                Choice::Back => Some("restore"),
                Choice::Keep => Some("keep"),
                _ => None,
            },
            from_share,
            share,
            evidence,
            observed,
            reason,
            hotfixes: self.coverage.map(|c| c.hotfixes.as_slice()),
            expires_at: self.coverage.map(|c| c.expires_at),
            operator,
            method,
            key,
            signed_at,
        })?)
    }
}

// Rebuild a spent decision from the immutable approval, even if the target
// has been reconfigured or removed since deployment.
pub(crate) fn archived_bytes(
    approval: &Value,
    environment: &str,
    operator: &str,
    method: &str,
    key: Option<&str>,
    time: i64,
) -> Result<String> {
    let coverage = Coverage::read(approval)?.context("missing hotfix facts")?;
    let id = hash(approval)?;
    Fields {
        target: approval["target"].as_str().context("missing target")?,
        kind: &Kind::Production,
        environment,
        configuration: approval["configuration"]
            .as_str()
            .context("missing configuration")?,
        release: approval["release"]["digest"]
            .as_str()
            .context("missing release")?,
        version: approval["release"]["version"]
            .as_str()
            .context("missing version")?,
        previous: approval["previous"]
            .as_str()
            .context("missing previous version")?,
        id: &id,
        choice: Choice::Approve,
        first_share: serde_json::from_value(approval["first_share"].clone())?,
        coverage: Some(&coverage),
    }
    .bytes(operator, method, key, time)
}

pub(crate) fn deployment_line(
    target: &str,
    kind: &str,
    previous: &str,
    version: &str,
    id: &str,
    coverage: Option<&Coverage>,
) -> String {
    let mut line = format!(
        "Approve deployment to {target} ({kind}) {previous} to {version} at {}",
        &id[..12]
    );
    if let Some(extra) = coverage {
        let incidents = extra
            .hotfixes
            .iter()
            .map(|fix| format!("incident {}", fix.incident))
            .collect::<Vec<_>>()
            .join(", ");
        line.push_str(" for ");
        line.push_str(&incidents);
    }
    line
}

impl Subject<'_> {
    fn fields<'a>(&'a self, coverage: Option<&'a Coverage>) -> Fields<'a> {
        let host = &self.session.host;
        Fields {
            target: self.session.name,
            kind: &host.config.kind,
            environment: &host.config.environment,
            configuration: &host.binding,
            release: &self.release.digest,
            version: &self.release.version,
            previous: self.previous,
            id: self.id,
            choice: self.choice,
            first_share: self.session.host.config.first_share(),
            coverage,
        }
    }

    #[cfg(test)]
    pub(super) fn bytes(
        &self,
        operator: &str,
        method: &str,
        key: Option<&str>,
        signed_at: i64,
    ) -> Result<String> {
        self.fields(None).bytes(operator, method, key, signed_at)
    }

    fn line(&self, coverage: Option<&Coverage>) -> String {
        let kind = match self.session.host.config.kind {
            Kind::Production => "production",
            Kind::Test => "test",
        };
        let target = self.session.name;
        let version = &self.release.version;
        let previous = self.previous;
        let short = &self.id[..12];
        match self.choice {
            Choice::Approve => {
                deployment_line(target, kind, previous, version, self.id, coverage)
                    + &self.session.first_prompt()
            }
            Choice::Keep => format!(
                "Return {target} ({kind}) from {version} to {previous} at {short}, database: \"keep\""
            ),
            Choice::Widen(from, to, evidence) => format!(
                "Widen {target} ({kind}) {version} from {from} to {to} percent of requests at {short}? {evidence}"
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
        coverage: Option<&Coverage>,
    ) -> Result<(Proof, Confirmation)> {
        let host = &self.session.host;
        let config = digest(&fs::read(authority.config)?);
        let settings = Some(authority.settings);
        presence::check_requirement(settings)?;
        super::release::semver(self.previous)?;
        super::release::semver(&self.release.version)?;
        let line = self.line(coverage);
        let at = if let Some(extra) = coverage {
            ensure!(authority.settings.touch(), "hotfix requires Touch ID");
            extra.signed_at
        } else {
            i64::try_from(now()? / 1000)?
        };
        if let Choice::Settle(_, reason) = self.choice {
            eprintln!("Reason: {reason}");
        }
        eprintln!("{line}");
        let fields = self.fields(coverage);
        let build = |method: &str, key: Option<&str>, time| fields.bytes(owner, method, key, time);
        let proof =
            Proof::confirm_digest(settings, at, &line, "the deployment digest", self.id, build)?;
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

    fn check(
        &self,
        saved: &Value,
        archived_environment: Option<&str>,
    ) -> Result<Option<Confirmation>> {
        let proof: Option<Proof> = serde_json::from_value(saved["proof"].clone())?;
        let settings = self.session.authority.as_ref().map(|a| a.settings);
        presence::check_requirement(settings)?;
        let coverage = Coverage::read(&saved["approval"])?;
        if coverage.is_some() {
            ensure!(
                settings.is_some_and(presence::Settings::touch)
                    && proof
                        .as_ref()
                        .is_some_and(|p| p.details.method == "touch-id"),
                "hotfix requires Touch ID"
            );
        }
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
            if let Some(extra) = &coverage {
                ensure!(time == extra.signed_at, "wrong hotfix approval time");
                if let Some(environment) = archived_environment {
                    return archived_bytes(
                        &saved["approval"],
                        environment,
                        owner,
                        method,
                        key,
                        time,
                    );
                }
            }
            self.fields(coverage.as_ref())
                .bytes(owner, method, key, time)
        })?;
        proof.as_ref().map(|p| self.summary(p)).transpose()
    }

    pub(super) fn approval(&self, saved: &Value) -> Result<Option<Confirmation>> {
        self.bound_approval(saved, &self.session.host.binding, None)
    }

    fn bound_approval(
        &self,
        saved: &Value,
        configuration: &str,
        archived_environment: Option<&str>,
    ) -> Result<Option<Confirmation>> {
        let mut expected = self.session.binding(self.release, self.previous);
        expected["configuration"] = json!(configuration);
        let approval = &saved["approval"];
        if archived_environment.is_some() {
            if let Some(share) = approval.get("first_share") {
                expected["first_share"] = share.clone();
            }
        } else if let Some(share) = self.session.host.config.first_share() {
            expected["first_share"] = json!(share);
        }
        if let Some(extra) = Coverage::read(approval)? {
            extra.insert(&mut expected);
        }
        expected["operator_hash"] = approval["operator_hash"].clone();
        expected["at_ms"] = approval["at_ms"].clone();
        ensure!(
            *approval == expected
                && hash(approval)? == self.id
                && saved["signature"]
                    == fingerprint(Some(&self.session.root), &format!("approval {}", self.id))?,
            Refused::Evidence("wrong or used production approval")
        );
        self.check(saved, archived_environment)
    }
}

impl Session<'_> {
    pub(super) fn first_prompt(&self) -> String {
        self.host
            .config
            .first_share()
            .map_or_else(String::new, |share| {
                format!(", first {share} percent of requests")
            })
    }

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
        if matches!(choice, Choice::Back | Choice::Keep) {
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
        let (proof, summary) = subject.confirm(authority, owner, None)?;
        let after = if matches!(choice, Choice::Widen(..)) {
            self.check_widen(record, id)?
        } else {
            ensure!(
                self.current()?.context("missing deployment")?.view()?["digest"] == id,
                "deployment changed during confirmation"
            );
            hash(&self.host.finished_history()?)?
        };
        ensure!(
            hash(&history)? == after,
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
            "approve-way-back" if record.staged() => Choice::Keep,
            "approve-way-back" => Choice::Back,
            "widen-deployment" => record
                .rollout
                .as_ref()
                .context("missing rollout")?
                .confirmed(id)?,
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
        // A spent hotfix binds the configuration recorded at deployment.
        // Never use that historical configuration when authorizing a start.
        let statement = saved["proof"]["statement"]
            .as_str()
            .map(serde_json::from_str::<Value>)
            .transpose()?
            .unwrap_or_default();
        let archived = approval && saved["approval"].get("hotfixes").is_some();
        ensure!(
            archived
                || statement["configuration"]
                    .as_str()
                    .is_none_or(|binding| binding == self.host.binding),
            "deployment settings changed after this confirmation. It cannot be checked with the current settings"
        );
        let actual = if archived {
            let environment = statement["environment"]
                .as_str()
                .context("missing environment")?;
            subject.bound_approval(&saved, &record.configuration, Some(environment))?
        } else if approval {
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
            subject.check(&saved, None)?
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
        let checked = subject.approval(&saved).and_then(|_| {
            if let Some(extra) = Coverage::read(approval)? {
                extra.valid_at(i64::try_from(now()? / 1000)?)?;
            }
            self.unspent(&id)
        });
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
        if view["record"]["phase"] == "verified" && view["record"]["rollout"].is_object() {
            let record: Record = serde_json::from_value(view["record"].clone())?;
            if let Some(cleanup) = record.cleanup() {
                view["cleanup"] = cleanup;
            }
        }
        if view["record"]["configuration"]
            .as_str()
            .is_some_and(|saved| saved != self.host.binding)
            && view["record"]["phase"] == "staged"
        {
            view.as_object_mut()
                .context("invalid deployment view")?
                .remove("command");
            view["problem"] = json!(
                "Deployment settings changed. Restore the original settings or return manually and settle."
            );
        }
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
