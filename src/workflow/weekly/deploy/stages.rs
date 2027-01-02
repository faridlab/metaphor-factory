//! The old side keeps serving until the operator changes the share.
use super::{
    Context, Deserialize, Host, Phase, Record, Result, Serialize, Session, Target, Value, ensure,
    json, model_policy, now, probe, release, safety,
};
use std::time::{Duration, Instant};

mod widen;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    shares: Vec<u8>,
    pub(super) share: Vec<String>,
    pub(super) measure: Vec<String>,
    minimum_requests: u32,
    maximum_errors: f64,
    observe_seconds: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    switch: Option<String>,
}

impl Settings {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            (1..=10).contains(&self.shares.len())
                && self.shares.iter().all(|n| (1..100).contains(n))
                && self.shares.windows(2).all(|pair| pair[0] < pair[1])
                && self.minimum_requests > 0
                && (0.0..1.0).contains(&self.maximum_errors)
                && (1..=900).contains(&self.observe_seconds)
                && self.switch.as_deref().is_none_or(model_policy::valid_id)
                && probe::valid(&self.share)
                && probe::valid(&self.measure),
            "invalid deployment stages"
        );
        Ok(())
    }

    fn shares(&self) -> Vec<u8> {
        let mut shares = self.shares.clone();
        shares.push(100);
        shares
    }
}

impl Target {
    pub(super) fn first_share(&self) -> Option<u8> {
        self.stages.as_ref()?.shares.first().copied()
    }

    pub(super) fn plan(&self, migrations: Option<&str>) -> String {
        let Some(rules) = &self.stages else {
            return "Everyone gets the release at once. This target has no stages.".into();
        };
        let shares = rules
            .shares()
            .iter()
            .map(|s| format!("{s}%"))
            .collect::<Vec<_>>()
            .join(", ");
        let warning = match migrations {
            Some("unchanged") => "Migration files are unchanged.",
            Some("changed") => "Migration files changed. Check compatibility with both versions.",
            _ => "Migration changes are unknown. Check compatibility with both versions.",
        };
        format!(
            "Release in stages of {shares}. Every wider stage needs its own decision. Both versions use one database. {warning}"
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Traffic {
    pub(super) previous: String,
    pub(super) version: String,
    pub(super) share: u8,
}

impl Traffic {
    fn matches(&self, record: &Record, share: u8) -> bool {
        self.share == share
            && self.previous == record.previous
            && self.version == record.release.version
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Measurement {
    pub(super) requests: u64,
    pub(super) errors: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verdict {
    Harm,
    Unknown,
    Healthy,
}

// Keep the full range of the counters without narrowing them to u32.
fn count(n: u64) -> f64 {
    let base = f64::from(u32::MAX) + 1.0;
    f64::from(u32::try_from(n >> 32).unwrap()) * base
        + f64::from(u32::try_from(n & u64::from(u32::MAX)).unwrap())
}

pub(super) fn verdict(rules: &Settings, sample: Measurement) -> Verdict {
    let minimum = u64::from(rules.minimum_requests);
    if count(sample.errors) > rules.maximum_errors * count(sample.requests.max(minimum)) {
        Verdict::Harm
    } else if sample.requests < minimum {
        Verdict::Unknown
    } else {
        Verdict::Healthy
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Rollout {
    shares: Vec<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    switch: Option<String>,
    pub(super) stages: Vec<Stage>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Stage {
    share: u8,
    started_ms: u64,
    pub(super) set_ms: Option<u64>,
    pub(super) measured_ms: Option<u64>,
    requests: Option<u64>,
    errors: Option<u64>,
    pub(super) verdict: Option<Verdict>,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    signed: Option<Decision>,
}

#[derive(Serialize, Deserialize)]
struct Decision {
    digest: String,
    evidence: String,
}

const UNSET: &str = "The traffic change failed or could not be confirmed.";
const MISMATCH: &str = "The traffic reading does not match the deployment.";
const MISSING: &str = "The measurement failed or was invalid.";
const EARLY: &str = "The observation window is still open.";
const SPARSE: &str = "Too few requests arrived.";
const FAILED: &str = "The deployment checks failed.";

impl Rollout {
    pub(super) fn new(settings: &Settings) -> Self {
        Self {
            shares: settings.shares(),
            switch: settings.switch.clone(),
            stages: Vec::new(),
        }
    }

    pub(super) fn next(&self) -> Option<u8> {
        if self
            .stages
            .last()
            .is_some_and(|s| s.set_ms.is_none() || s.reason == MISMATCH)
        {
            return None;
        }
        self.shares.get(self.stages.len()).copied()
    }

    fn current(&self) -> u8 {
        self.stages.last().map_or(0, |s| s.share)
    }
}

impl Record {
    pub(super) fn staged(&self) -> bool {
        self.rollout.is_some() && self.data_before.is_none()
    }

    fn progress(&self) -> Result<&Rollout> {
        self.rollout.as_ref().context("missing rollout")
    }

    fn last_mut(&mut self) -> Result<&mut Stage> {
        self.rollout
            .as_mut()
            .and_then(|r| r.stages.last_mut())
            .context("missing deployment stage")
    }

    pub(super) fn cleanup(&self) -> Option<Value> {
        let rollout = self.rollout.as_ref()?;
        let name = rollout.switch.as_ref()?;
        if self.phase != Phase::Verified || rollout.current() != 100 {
            return None;
        }
        Some(json!({
            "title":format!("Remove the {name} switch"),
            "text":format!("Version {} reached all requests on {}. Remove the {name} switch and its unused path. Check the remaining behaviour.", self.release.version,self.target)
        }))
    }
}

impl Host<'_> {
    fn rules(&self) -> Result<&Settings> {
        self.config.stages.as_ref().context("target has no stages")
    }

    pub(super) fn traffic(&self) -> Result<Traffic> {
        let text = self.check_args(&self.rules()?.share, &["show"])?;
        ensure!(
            text.trim_start().starts_with('{'),
            "invalid traffic reading"
        );
        let actual: Traffic =
            serde_json::from_str(&text).map_err(|_| anyhow::anyhow!("invalid traffic reading"))?;
        release::semver(&actual.previous)?;
        release::semver(&actual.version)?;
        ensure!(actual.share <= 100, "invalid traffic share");
        Ok(actual)
    }

    pub(super) fn undivided(&self, version: &str) -> Result<()> {
        if self.config.stages.is_some() {
            let actual = self.traffic()?;
            ensure!(
                (actual.share == 100 || actual.previous == version)
                    && (actual.share == 0 || actual.version == version),
                "requests are divided between versions. Finish or return that change first"
            );
        }
        Ok(())
    }

    pub(super) fn set_share(&self, record: &Record, share: u8) -> Result<()> {
        ensure!(
            self.config.binding()? == record.configuration,
            "deployment configuration changed"
        );
        let result = self.check_args(
            &self.rules()?.share,
            &[
                "set",
                &record.previous,
                &record.release.version,
                &share.to_string(),
            ],
        );
        let actual = self.traffic()?;
        ensure!(
            result.is_ok()
                && if share == 0 {
                    actual.share == 0 && actual.previous == record.previous
                } else {
                    actual.matches(record, share)
                },
            "could not confirm the traffic change"
        );
        Ok(())
    }

    fn sample(&self, version: &str, since: u64) -> Result<Measurement> {
        let text = self.check_args(
            &self.rules()?.measure,
            &[version, &(since / 1000).to_string()],
        )?;
        ensure!(text.trim_start().starts_with('{'), "invalid measurement");
        let reading: Measurement = serde_json::from_str(&text)?;
        ensure!(reading.errors <= reading.requests, "invalid request counts");
        Ok(reading)
    }
}

struct Reading {
    counts: Option<Measurement>,
    verdict: Verdict,
    reason: &'static str,
}

impl Reading {
    fn unknown(reason: &'static str) -> Self {
        Self {
            counts: None,
            verdict: Verdict::Unknown,
            reason,
        }
    }

    fn sentence(&self, minimum: u32) -> String {
        match (self.verdict, self.counts) {
            (Verdict::Healthy, Some(sample)) => format!(
                "Healthy. {} of {} requests failed.",
                sample.errors, sample.requests
            ),
            (Verdict::Unknown, Some(sample)) if self.reason == SPARSE => format!(
                "UNKNOWN. Only {} of at least {minimum} requests arrived.",
                sample.requests
            ),
            _ => format!("UNKNOWN. {}", self.reason),
        }
    }
}

impl Session<'_> {
    pub(super) fn persist(&self, record: &mut Record) -> Result<Value> {
        if record.rollout.is_some() {
            record.duration_ms = now()?
                .saturating_sub(record.started_ms)
                .max(record.duration_ms.saturating_add(1));
        }
        self.save(record)
    }

    fn reading(&self, record: &Record, since: u64) -> Result<Reading> {
        safety::check()?;
        let rules = self.host.rules()?;
        let Ok(sample) = self.host.sample(&record.release.version, since) else {
            return Ok(Reading::unknown(MISSING));
        };
        let mut result = verdict(rules, sample);
        let reason = match result {
            Verdict::Healthy
                if now()?.saturating_sub(since) < u64::from(rules.observe_seconds) * 1000 =>
            {
                result = Verdict::Unknown;
                EARLY
            }
            Verdict::Healthy => "The checks and request error rate passed.",
            Verdict::Harm => "Too many requests failed.",
            Verdict::Unknown => SPARSE,
        };
        Ok(Reading {
            counts: Some(sample),
            verdict: result,
            reason,
        })
    }

    fn observe(&self, record: &Record, since: u64, active: bool) -> Result<Reading> {
        let window = Duration::from_secs(self.host.rules()?.observe_seconds.into());
        let start = Instant::now();
        let mut missing = false;
        loop {
            safety::check()?;
            if active {
                std::thread::sleep(
                    window
                        .saturating_sub(start.elapsed())
                        .min(Duration::from_secs(5)),
                );
            }
            let finished = !active || start.elapsed() >= window;
            let reading = self.reading(record, since)?;
            if reading.verdict == Verdict::Harm {
                return Ok(reading);
            }
            missing |= reading.counts.is_none();
            if finished {
                return Ok(if missing {
                    Reading::unknown(MISSING)
                } else {
                    reading
                });
            }
        }
    }

    fn finish_stage(&self, record: &mut Record, active: bool) -> Result<Value> {
        let since = record.last_mut()?.set_ms.context("stage was not set")?;
        let mut reading = self.observe(record, since, active)?;
        let checks = self.host.verify(&record.release.version);
        safety::check()?;
        if checks["passed"] != true {
            reading.verdict = Verdict::Harm;
            reading.reason = FAILED;
        } else if reading.verdict != Verdict::Harm && !self.matches_share(record)? {
            reading = Reading::unknown(MISMATCH);
        }
        // An identical reading on show should not invalidate the owner's digest.
        if !active && checks == record.checks {
            let stage = record.last_mut()?;
            if stage.measured_ms.is_some()
                && stage.verdict == Some(reading.verdict)
                && stage.reason == reading.reason
                && stage.requests == reading.counts.map(|m| m.requests)
                && stage.errors == reading.counts.map(|m| m.errors)
            {
                return record.view();
            }
        }
        record.checks = checks;
        self.save_result(record, &reading, active)
    }

    fn save_result(&self, record: &mut Record, reading: &Reading, active: bool) -> Result<Value> {
        let stage = record.last_mut()?;
        stage.requests = reading.counts.map(|m| m.requests);
        stage.errors = reading.counts.map(|m| m.errors);
        stage.measured_ms = stage.set_ms.map(|_| now()).transpose()?;
        stage.verdict = Some(reading.verdict);
        reading.reason.clone_into(&mut stage.reason);
        if reading.verdict == Verdict::Harm {
            return self.propose(record, active);
        }
        if reading.verdict == Verdict::Healthy && stage.share == 100 {
            record.phase = Phase::Verified;
        }
        self.persist(record)
    }

    fn matches_share(&self, record: &Record) -> Result<bool> {
        let share = record.progress()?.current();
        Ok(self.host.traffic().is_ok_and(|t| t.matches(record, share)))
    }

    pub(super) fn begin_stages(&self, record: &mut Record, active: bool) -> Result<Value> {
        record.phase = Phase::Staged;
        if !active || !self.matches_share(record)? {
            self.persist(record)?;
            return self.review_stage(record);
        }
        self.run_stage(record, None)
    }

    fn run_stage(&self, record: &mut Record, signed: Option<Decision>) -> Result<Value> {
        let rollout = record.rollout.as_mut().context("missing rollout")?;
        let share = rollout.next().context("no wider share")?;
        rollout.stages.push(Stage {
            share,
            started_ms: now()?,
            set_ms: None,
            measured_ms: None,
            requests: None,
            errors: None,
            verdict: None,
            reason: "Waiting for the traffic change.".into(),
            signed,
        });
        self.persist(record)?;
        if self.host.set_share(record, share).is_err() {
            return self.save_result(record, &Reading::unknown(UNSET), false);
        }
        record.last_mut()?.set_ms = Some(now()?);
        self.persist(record)?;
        self.finish_stage(record, true)
    }

    // Before the first stage there is no saved set time. Only a live
    // reading at zero can justify offering the first decision.
    fn at_zero(&self, record: &Record, confirmed: bool) -> Result<Value> {
        let mut view = record.view()?;
        if confirmed {
            let id = view["digest"]
                .as_str()
                .context("missing deployment digest")?;
            view["command"] = json!(format!("deploy widen {} --digest {id}", self.name));
        } else {
            view["problem"] = json!(MISMATCH);
            view["verdict"] = json!(Verdict::Unknown);
        }
        Ok(view)
    }

    pub(super) fn review_stage(&self, record: &mut Record) -> Result<Value> {
        let actual = self.host.traffic().ok();
        let matches = |share| actual.as_ref().is_some_and(|t| t.matches(record, share));
        let rollout = record.progress()?;
        let Some((stage, earlier)) = rollout.stages.split_last() else {
            return self.at_zero(record, matches(0));
        };
        if stage.set_ms.is_none() && matches(earlier.last().map_or(0, |s| s.share)) {
            let progress = record.rollout.as_mut().context("missing rollout")?;
            progress.stages.pop();
            let first = progress.stages.is_empty();
            let view = self.persist(record)?;
            return if first {
                self.at_zero(record, true)
            } else {
                Ok(view)
            };
        }
        if !matches(stage.share) {
            return self.save_result(record, &Reading::unknown(MISMATCH), false);
        }
        let stage = record.last_mut()?;
        stage.set_ms.get_or_insert(stage.started_ms);
        self.finish_stage(record, false)
    }
}
