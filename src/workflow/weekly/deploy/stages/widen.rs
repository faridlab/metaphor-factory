use super::super::{
    Context, Refused, Result, Value, ensure, hash, receipts, safety,
    signing::{Choice, Subject},
};
use super::{Decision, Phase, Reading, Record, Rollout, Session, Verdict};

impl Rollout {
    pub(in crate::workflow::weekly::deploy) fn confirmed(&self, id: &str) -> Result<Choice<'_>> {
        let mut previous = 0;
        for stage in &self.stages {
            if let Some(signed) = &stage.signed
                && signed.digest == id
            {
                return Ok(Choice::Widen(previous, stage.share, &signed.evidence));
            }
            previous = stage.share;
        }
        anyhow::bail!("This confirmation was for a stage that was not set.")
    }
}

impl Session<'_> {
    fn spent_approval(&self, record: &Record) -> Result<()> {
        if !self.host.config.production() {
            return Ok(());
        }
        let id = record
            .production_approval
            .as_deref()
            .context("missing production approval")?;
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid approval digest"
        );
        let approval = record
            .confirmations
            .iter()
            .find(|entry| entry.operation == "approve-deployment");
        let prefix = if approval.is_some() {
            "used-approve-deployment-"
        } else {
            "used-"
        };
        let saved = receipts::read(&self.root.join(format!("{prefix}{id}.json")))?;
        let subject = Subject {
            session: self,
            release: &record.release,
            previous: &record.previous,
            id,
            choice: Choice::Approve,
        };
        let confirmation = subject.approval(&saved)?;
        ensure!(
            confirmation.as_ref() == approval,
            "production approval changed"
        );
        Ok(())
    }

    pub(in crate::workflow::weekly::deploy) fn check_widen(
        &self,
        record: &Record,
        id: &str,
    ) -> Result<String> {
        ensure!(
            record.phase == Phase::Staged
                && record.staged()
                && record.view()?["digest"] == id
                && self.current()?.context("missing deployment")?.view()?["digest"] == id,
            Refused::Evidence("expected the current staged deployment digest")
        );
        let rollout = record.progress()?;
        ensure!(
            self.host.config.binding()? == record.configuration
                && record.configuration == self.host.binding
                && self.host.rules()?.shares() == rollout.shares
                && rollout.stages.iter().map(|s| s.share).eq(rollout
                    .shares
                    .iter()
                    .copied()
                    .take(rollout.stages.len())),
            "deployment configuration changed"
        );
        ensure!(
            rollout.next().is_some(),
            "no wider share or unconfirmed traffic"
        );
        self.spent_approval(record)?;
        self.host.unheld()?;
        let history = self.host.finished_history()?;
        let (update, back) = record.changes(&history)?;
        ensure!(
            back.is_none()
                && Some(update) == record.update.as_ref()
                && update.ending.as_deref() == Some("succeeded"),
            "deployment history changed"
        );
        ensure!(
            self.host.outage_version()? == record.release.version && self.matches_share(record)?,
            "running version or traffic changed"
        );
        safety::check()?;
        hash(&history)
    }

    fn evidence(&self, record: &Record) -> Result<String> {
        let since = record.progress()?.stages.last().and_then(|s| s.set_ms);
        let reading = self.reading(record, since.unwrap_or(record.started_ms))?;
        let checks = self.host.verify(&record.release.version);
        safety::check()?;
        ensure!(
            reading.verdict != Verdict::Harm && checks["passed"] == true,
            "the new version does harm now. Run deploy show {}",
            self.name
        );
        let evidence = if since.is_none() {
            Reading::unknown("The first stage has not started.")
        } else {
            reading
        };
        Ok(evidence.sentence(self.host.rules()?.minimum_requests))
    }

    pub(in crate::workflow::weekly::deploy) fn widen(
        &self,
        id: &str,
        confirm: impl FnOnce(&str) -> Result<()>,
    ) -> Result<Value> {
        let mut record = self.current()?.context("no deployment")?;
        self.host.supported()?;
        let history = self.check_widen(&record, id)?;
        let rollout = record.progress()?;
        let from = rollout.current();
        let to = rollout.next().context("no wider share")?;
        let evidence = self.evidence(&record)?;
        if self.authority.is_some() {
            self.confirm_recovery(&mut record, id, Choice::Widen(from, to, &evidence))?;
            confirm(id)?;
        } else {
            eprintln!(
                "Widen {} from {from} to {to} percent of requests? {evidence}",
                self.name
            );
            confirm(id)?;
            ensure!(
                self.check_widen(&record, id)? == history,
                "history changed during confirmation"
            );
        }
        // Check for new harm without replacing the evidence the owner saw.
        self.evidence(&record)?;
        let mut view = self.run_stage(
            &mut record,
            Some(Decision {
                digest: id.into(),
                evidence,
            }),
        )?;
        self.suggest_back(&mut view);
        Ok(view)
    }
}
