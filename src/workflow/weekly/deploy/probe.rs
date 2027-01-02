//! Read only the deployment's checks and saved receipt. Never bind an Orcargo host.
use std::os::unix::fs::MetadataExt;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{
    Context, Kind, Path, Result, Scanner, Target, Value, ensure, fs, json, model_policy, orcargo,
    receipts,
};
use crate::supervisor;
use crate::watch::state::Reading;

pub(crate) fn last(state: &Path, name: &str) -> Result<Value> {
    let file = receipts::folder(name, state)?.join("current.json");
    let Some(record) = receipts::load(&file, name)? else {
        return Ok(json!("none recorded"));
    };
    super::release::semver(&record.previous)?;
    super::release::semver(&record.release.version)?;
    Ok(
        json!({"before":record.previous,"after":record.release.version,"state":record.phase,"started_ms":record.started_ms}),
    )
}

pub(crate) fn valid(args: &[String]) -> bool {
    args.first().is_some_and(|s| Path::new(s).is_absolute())
        && !args.iter().any(|s| s.chars().any(char::is_control))
        && Scanner::default()
            .check("deployment command", &args.join(" "))
            .is_ok()
}

impl Target {
    pub(crate) fn watchable(&self) -> bool {
        self.settings.is_absolute()
            && !self.checks.is_empty()
            && self
                .checks
                .iter()
                .all(|(name, args)| model_policy::valid_id(name) && valid(args))
            && self
                .error_rate
                .as_ref()
                .is_none_or(|r| r.maximum.is_finite() && r.maximum >= 0.0 && valid(&r.command))
    }

    #[must_use]
    pub fn has_recovery(&self) -> bool {
        self.recovery_source.is_some()
    }

    #[must_use]
    pub fn automatic_return(&self) -> bool {
        !self.production() && self.way_back == super::Way::Automatic
    }

    #[must_use]
    pub fn production(&self) -> bool {
        self.kind != Kind::Test
    }

    pub(crate) fn probes(&self) -> i64 {
        i64::try_from(self.checks.len()).unwrap_or(i64::from(u32::MAX))
            + i64::from(self.error_rate.is_some())
    }

    pub(crate) fn reader(&self, args: &[String]) -> Result<Command> {
        let (exe, rest) = args.split_first().context("empty probe")?;
        let path = Path::new(exe);
        orcargo::owned(&self.settings)?;
        orcargo::program(path)?;
        ensure!(
            fs::metadata(path)?.mode() & 0o111 != 0
                && Some(path.canonicalize()?) != self.orcargo.canonicalize().ok(),
            "unsafe probe"
        );
        let mut command = Command::new(path);
        orcargo::environment(self, &mut command)?;
        command.args(rest);
        Ok(command)
    }

    fn capture(&self, args: &[String], seconds: u32, cancel: &AtomicBool) -> Option<(i32, String)> {
        let out = supervisor::capture(
            self.reader(args).ok()?,
            Duration::from_secs(seconds.into()),
            cancel,
        )
        .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        Scanner::default().check("probe", &text).ok()?;
        Some((out.status.code()?, text))
    }

    pub(crate) fn online(&self, args: &[String], seconds: u32, cancel: &AtomicBool) -> bool {
        matches!(self.capture(args, seconds, cancel), Some((0, _)))
    }

    pub(crate) fn measure(
        &self,
        alerts: Option<&[String]>,
        seconds: u32,
        cancel: &AtomicBool,
    ) -> Reading {
        let mut reading = Reading::default();
        for (name, args) in &self.checks {
            let signal = format!("check:{name}");
            match self.capture(args, seconds, cancel) {
                Some((0, _)) => reading.passed.push(signal),
                Some((126 | 127, _)) | None => reading.missing(&signal),
                Some((code, _)) => reading.fail(&signal, json!({"exit":code})),
            }
        }
        let output = |args: &[String]| {
            self.capture(args, seconds, cancel)
                .filter(|(code, _)| *code == 0)
                .map(|(_, text)| text)
        };
        if let Some(rule) = &self.error_rate {
            match output(&rule.command)
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|n| n.is_finite() && *n >= 0.0)
            {
                Some(rate) if rate > rule.maximum => {
                    reading.fail("error_rate", json!({"rate":rate,"maximum":rule.maximum}));
                }
                Some(_) => {}
                None => reading.missing("error_rate"),
            }
        }
        if let Some(args) = alerts {
            match output(args)
                .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
                .filter(|names| names.iter().all(|name| model_policy::valid_id(name)))
            {
                Some(names) => {
                    for name in names {
                        reading.fail(&format!("alert:{name}"), json!(true));
                    }
                }
                None => reading.missing("alerts"),
            }
        }
        reading
    }
}

#[cfg(test)]
#[path = "../../../watch/probe_tests.rs"]
mod tests;
