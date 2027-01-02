//! Keep raw program output out of receipts, including Orcargo's actor fields.
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::process::{Command, ExitStatus};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{
    Context, Deserialize, Kind, Path, PathBuf, Result, Scanner, Serialize, Target, Value, Way,
    digest, ensure, extensions, fs, hash, json, model_policy, release, safety,
};
use crate::supervisor::{self, Capture};

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone)]
pub(super) struct Attempt {
    pub kind: String,
    pub from: String,
    pub to: String,
    pub started: u64,
    first: u64,
    before: Option<u64>,
    pub finished: Option<u64>,
    pub ending: Option<String>,
    pub proven: Option<bool>,
    #[serde(default)]
    by_itself: bool,
    message: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone)]
pub(super) struct Event {
    pub started: u64,
    pub finished: Option<u64>,
    pub succeeded: Option<bool>,
    pub version: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct History {
    pub attempts: Vec<Attempt>,
    #[serde(default)]
    pub backups: Vec<Event>,
    #[serde(default)]
    pub drills: Vec<Event>,
}

pub(super) struct Status {
    pub outcome: Value,
    versions: BTreeMap<String, String>,
}

impl Status {
    pub fn version(&self) -> Result<String> {
        let first = self.versions.values().next().context("no version")?;
        ensure!(
            self.versions.values().all(|value| value == first),
            "different service versions"
        );
        Ok(first.clone())
    }

    pub fn passed(&self) -> bool {
        matches!(self.outcome.as_str(), Some("ok" | "warn"))
    }
}

pub(super) struct Host<'a> {
    pub config: &'a Target,
    pub binding: String,
    programs: BTreeMap<PathBuf, String>,
    settings: String,
}

pub(super) fn owned(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && extensions::operator_file(path),
        "expected an absolute operator file"
    );
    let meta = path.metadata()?;
    ensure!(
        [0, nix::unistd::geteuid().as_raw()].contains(&meta.uid()) && meta.mode() & 0o022 == 0,
        "unsafe file owner or permissions"
    );
    Ok(())
}

pub(super) fn program(path: &Path) -> Result<()> {
    owned(path)?;
    ensure!(
        !matches!(
            path.file_name().and_then(|s| s.to_str()),
            Some("sh" | "bash" | "dash" | "zsh" | "fish" | "ksh" | "env")
        ),
        "expected a program"
    );
    Ok(())
}

pub(super) fn environment(config: &Target, command: &mut Command) -> Result<()> {
    command
        .current_dir(
            config
                .settings
                .parent()
                .context("missing settings folder")?,
        )
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin");
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    Ok(())
}

fn settings(config: &Target) -> Result<String> {
    owned(&config.settings)?;
    ensure!(
        config.settings.metadata()?.len() <= 4 * 1024 * 1024,
        "settings too large"
    );
    let text = fs::read_to_string(&config.settings)?;
    let canonical = config.settings.canonicalize()?;
    if config.stages.is_some() {
        ensure!(
            !text.contains("automatic") && !text.contains('\\'),
            "omit Orcargo automatic rollback and escaped keys on a staged target"
        );
    }
    if config.kind == Kind::Test {
        for value in [
            config.environment.as_str(),
            config.settings.to_str().context("invalid settings path")?,
            canonical.to_str().context("invalid settings path")?,
        ] {
            ensure!(
                !value.split(|c: char| !c.is_alphanumeric()).any(|word| {
                    matches!(
                        word.to_ascii_lowercase().as_str(),
                        "prod" | "production" | "live"
                    )
                }),
                "production marker on test target"
            );
        }
    } else {
        // Fail closed without interpreting YAML. Escaped keys can spell 'automatic'.
        ensure!(
            config.way_back == Way::Propose && !text.contains("automatic") && !text.contains('\\'),
            "omit automatic rollback and escaped keys on production"
        );
    }
    hash(&(canonical, digest(text.as_bytes())))
}

impl<'a> Host<'a> {
    pub fn bind(config: &'a Target) -> Result<Self> {
        ensure!(
            model_policy::valid_id(&config.repository)
                && model_policy::valid_id(&config.environment)
                && !config.services.is_empty()
                && config.services.iter().all(|s| model_policy::valid_id(s))
                && config.services.iter().collect::<BTreeSet<_>>().len() == config.services.len()
                && !config.checks.is_empty()
                && config.checks.keys().all(|s| model_policy::valid_id(s))
                && config.practice_days > 0
                && (1..=86_400).contains(&config.seconds)
                && config
                    .error_rate
                    .as_ref()
                    .is_none_or(|rate| rate.maximum.is_finite() && rate.maximum >= 0.0),
            "invalid deployment settings"
        );
        config.validate_restart()?;
        if let Some(rules) = &config.stages {
            rules.validate()?;
        }
        let settings = settings(config)?;
        let mut programs = BTreeMap::new();
        let mut add = |path: &Path| -> Result<()> {
            program(path)?;
            programs.insert(path.to_path_buf(), release::executable(path)?);
            Ok(())
        };
        add(&config.orcargo)?;
        for args in config
            .checks
            .values()
            .chain(&config.data_check)
            .chain(&config.restart)
            .chain(config.stages.iter().flat_map(|s| [&s.share, &s.measure]))
            .chain(config.error_rate.iter().map(|r| &r.command))
        {
            Scanner::default().check("deployment command", &args.join(" "))?;
            add(Path::new(args.first().context("empty command")?))?;
        }
        let binding = hash(&(config, &settings, &programs))?;
        Ok(Self {
            config,
            binding,
            programs,
            settings,
        })
    }

    fn configure(&self, program: &Path, command: &mut Command) -> Result<()> {
        safety::check()?;
        owned(program)?;
        ensure!(
            self.programs.get(program) == Some(&release::executable(program)?)
                && self.settings == settings(self.config)?,
            "deployment inputs changed"
        );
        environment(self.config, command)
    }

    fn invoke(&self, program: &Path, mut command: Command) -> Result<Capture> {
        self.configure(program, &mut command)?;
        supervisor::capture(
            command,
            Duration::from_secs(self.config.seconds.into()),
            &AtomicBool::new(false),
        )
        .map_err(|_| anyhow::anyhow!("deployment program stopped or failed to run"))
    }

    pub fn supported(&self) -> Result<()> {
        let program = &self.config.orcargo;
        let mut command = Command::new(program);
        command.arg("--version");
        let output = self.invoke(program, command)?;
        let text = std::str::from_utf8(&output.stdout)?;
        let version = text
            .trim()
            .strip_prefix("orcargo ")
            .context("expected Orcargo")?;
        ensure!(
            output.status.success() && release::semver(version)? >= [0, 20, 0],
            "requires Orcargo 0.20.0 or newer"
        );
        Ok(())
    }

    fn command(&self, args: &[&str]) -> Command {
        let config = self.config;
        let mut command = Command::new(&config.orcargo);
        command
            .args(args)
            .arg("--env")
            .arg(&config.environment)
            .arg("--file")
            .arg(&config.settings);
        command
    }

    // Build and pull logs have no bearing on the outcome. Drain them even
    // when they exceed the capture limit for structured reports.
    pub fn run(&self, args: &[&str]) -> Result<ExitStatus> {
        self.drain(&self.config.orcargo, self.command(args))
    }

    pub fn restart(&self) -> Result<()> {
        let (program, args) = self
            .config
            .restart
            .as_deref()
            .and_then(<[String]>::split_first)
            .context("missing restart")?;
        let mut command = Command::new(program);
        command.args(args);
        ensure!(
            self.drain(Path::new(program), command)?.success(),
            "restart failed"
        );
        Ok(())
    }

    fn drain(&self, program: &Path, mut command: Command) -> Result<ExitStatus> {
        ensure!(
            Self::bind(self.config)?.binding == self.binding,
            "deployment configuration changed"
        );
        self.configure(program, &mut command)?;
        supervisor::stream(
            command,
            Vec::new(),
            Duration::from_secs(self.config.seconds.into()),
            &AtomicBool::new(false),
            |_| Ok(()),
        )
        .map_err(|_| anyhow::anyhow!("deployment program stopped or failed to run"))
    }

    fn read(&self, name: &str) -> Result<Value> {
        let result = self.invoke(&self.config.orcargo, self.command(&[name, "--json"]))?;
        let row: Value = serde_json::from_slice(&result.stdout)?;
        if matches!(name, "check" | "status") {
            let valid = match (row["outcome"].as_str(), result.status.code()) {
                (Some("ok" | "warn"), Some(0)) => true,
                (Some("fail"), Some(1)) => name == "status",
                _ => false,
            };
            ensure!(
                valid
                    && row["format"] == 1
                    && row["command"] == name
                    && row["environment"] == self.config.environment,
                "Orcargo report did not pass"
            );
        } else {
            ensure!(result.status.success(), "Orcargo refused the check");
        }
        Ok(row)
    }

    pub fn unheld(&self) -> Result<()> {
        let row = self.read("hold")?;
        ensure!(
            row["format"] == 1
                && row.get("hold") == Some(&Value::Null)
                && row["refusals"] == json!([]),
            "held or unknown release state"
        );
        Ok(())
    }

    pub fn history(&self) -> Result<History> {
        let mut history: History = serde_json::from_value(self.read("history")?)
            .map_err(|_| anyhow::anyhow!("invalid Orcargo history"))?;
        for entry in &mut history.attempts {
            if let Some(message) = &mut entry.message {
                let clean = Scanner::default().check("Orcargo message", message).is_ok();
                *message = if clean { "[omitted]" } else { "[withheld]" }.into();
            }
        }
        Ok(history)
    }

    pub fn preflight(&self) -> Result<(Value, History)> {
        let check = self.read("check")?;
        self.unheld()?;
        Ok((check["outcome"].clone(), self.finished_history()?))
    }

    pub fn finished_history(&self) -> Result<History> {
        let history = self.history()?;
        ensure!(
            history
                .attempts
                .iter()
                .all(|a| a.finished.is_some_and(|end| end >= a.started)
                    && matches!(
                        a.ending.as_deref(),
                        Some("succeeded" | "restored" | "failed")
                    )),
            "unfinished Orcargo attempt"
        );
        Ok(history)
    }

    pub fn status(&self) -> Result<Status> {
        self.services(true)
    }

    pub fn outage_version(&self) -> Result<String> {
        self.services(false)?.version()
    }

    fn services(&self, healthy: bool) -> Result<Status> {
        let report = self.read("status")?;
        let services = report["services"].as_array().context("missing services")?;
        let mut versions = BTreeMap::new();
        for name in &self.config.services {
            let mut found = services.iter().filter(|s| s["service"] == *name);
            let service = found.next().context("missing release service")?;
            ensure!(
                found.next().is_none()
                    && (!healthy
                        || service["outcome"] == "ok"
                            && service["state"] == "running"
                            && service["health"] == "healthy"),
                "unhealthy or duplicate release service"
            );
            let version = service["version"].as_str().context("missing version")?;
            release::semver(version)?;
            versions.insert(name.clone(), version.to_owned());
        }
        Ok(Status {
            outcome: report["outcome"].clone(),
            versions,
        })
    }

    pub fn version(&self) -> Result<String> {
        self.status()?.version()
    }

    fn check(&self, args: &[String]) -> Result<String> {
        self.check_args(args, &[])
    }

    pub(super) fn check_args(&self, args: &[String], extra: &[&str]) -> Result<String> {
        let (name, rest) = args.split_first().context("empty check")?;
        let mut command = Command::new(name);
        command.args(rest).args(extra);
        let result = self.invoke(Path::new(name), command)?;
        ensure!(result.status.success(), "check failed");
        let text = String::from_utf8(result.stdout)?;
        Scanner::default().check("deployment check", &text)?;
        Ok(text)
    }

    pub fn data(&self) -> Result<String> {
        let text = self.check(
            self.config
                .data_check
                .as_ref()
                .context("missing data check")?,
        )?;
        let value = text.trim();
        ensure!(
            !value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control),
            "expected a single data value"
        );
        Ok(digest(value.as_bytes()))
    }

    pub fn verify(&self, expected: &str) -> Value {
        let report = self.status().ok();
        let status = report.as_ref().is_some_and(|row| {
            row.passed() && row.versions.values().all(|value| value == expected)
        });
        let observed = report.as_ref().map(|row| &row.versions);
        let outcome = report.as_ref().map(|row| &row.outcome);
        let mut passed = status;
        let mut checks = BTreeMap::new();
        for (name, args) in &self.config.checks {
            let ok = self.check(args).is_ok();
            checks.insert(name, ok);
            passed &= ok;
        }
        let rate = self.config.error_rate.as_ref().map(|rule| {
            let value = self
                .check(&rule.command)
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|n| n.is_finite() && *n >= 0.0);
            passed &= value.is_some_and(|n| n <= rule.maximum);
            json!({"observed":value,"maximum":rule.maximum})
        });
        json!({"expected":expected,"observed":observed,"outcome":outcome,"status":status,"programs":checks,"error_rate":rate,"passed":passed})
    }
}
