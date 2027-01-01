//! Only the operator can supply test destinations and the DIT version pin.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{GateError, GateOutcome, Revision};
use crate::{
    extensions::operator_file, model_policy::valid_id, review::ReportedFinding, workflow::digest,
};

mod contract;
mod runner;
mod workspace;
pub(crate) use runner::Run;
#[cfg(test)]
mod tests;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    environment: String,
    scenarios: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rules: Vec<Rule>,
    #[serde(skip)]
    bound: Option<Box<Binding>>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    name: String,
    scenario: String,
    criterion: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Operator {
    dit: PathBuf,
    dit_version: String,
    environments: BTreeMap<String, Target>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    address: String,
    version_path: String,
    start: Option<Vec<String>>,
    spec_id: String,
    #[serde(default)]
    vars: BTreeMap<String, String>,
    specification: String,
    scenarios: BTreeMap<String, Scenario>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    file: String,
    operations: BTreeSet<String>,
}

struct Binding {
    path: PathBuf,
    sha256: String,
    dit: PathBuf,
    dit_version: String,
    target: Target,
}

#[derive(Deserialize, Serialize)]
pub struct Receipt {
    environment: String,
    revision: Revision,
    operator_sha256: String,
    specification_sha256: String,
    scenarios: Vec<ResultRow>,
    rules: Vec<Rule>,
    changes: contract::Changes,
    pub(crate) findings: Vec<ReportedFinding>,
}

#[derive(Deserialize, Serialize)]
struct ResultRow {
    name: String,
    sha256: String,
    affected: BTreeSet<String>,
    outcome: GateOutcome,
    exit_code: Option<i32>,
}

fn test_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase().replace(['-', '.', '_'], "");
    valid_id(name)
        && !["prod", "live", "prd"]
            .iter()
            .any(|part| lower.contains(part))
}

fn relative(name: &str) -> bool {
    name.len() <= 512 && name.split('/').all(|s| valid_id(s) || s == ".dit")
}

fn read(path: &Path) -> Result<Vec<u8>, GateError> {
    if !path.is_absolute() || !operator_file(path) {
        return Err(GateError::MorsePolicy);
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(1_048_577).read_to_end(&mut bytes)?;
    if bytes.len() > 1_048_576 {
        return Err(GateError::MorsePolicy);
    }
    Ok(bytes)
}

impl Policy {
    pub(super) fn validate(&self) -> Result<(), GateError> {
        let mut names = BTreeSet::new();
        if !test_name(&self.environment)
            || !(1..=32).contains(&self.scenarios.len())
            || self
                .scenarios
                .iter()
                .any(|s| !valid_id(s) || !names.insert(s))
            || self
                .rules
                .iter()
                .any(|r| !valid_id(&r.name) || !names.contains(&r.scenario))
        {
            return Err(GateError::MorsePolicy);
        }
        Ok(())
    }

    pub(crate) fn criteria(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().map(|r| r.criterion.as_str())
    }

    pub(crate) fn bind(&mut self, path: &Path) -> Result<(), GateError> {
        self.validate()?;
        let bytes = read(path)?;
        let mut operator: Operator =
            serde_json::from_slice(&bytes).map_err(|_| GateError::MorsePolicy)?;
        let target = operator
            .environments
            .remove(&self.environment)
            .ok_or(GateError::MorsePolicy)?;
        target.socket(Some(1))?;
        if !operator.dit.is_absolute()
            || !operator_file(&operator.dit)
            || !target.valid(&self.scenarios)
        {
            return Err(GateError::MorsePolicy);
        }
        self.bound = Some(Box::new(Binding {
            path: path.to_owned(),
            sha256: digest(&bytes),
            dit: operator.dit,
            dit_version: operator.dit_version,
            target,
        }));
        Ok(())
    }

    fn binding(&self) -> Result<&Binding, GateError> {
        let bound = self.bound.as_deref().ok_or(GateError::MorsePolicy)?;
        if !test_name(&self.environment)
            || !operator_file(&bound.dit)
            || digest(&read(&bound.path)?) != bound.sha256
        {
            return Err(GateError::MorsePolicy);
        }
        Ok(bound)
    }

    pub(crate) fn needs_slot(&self) -> bool {
        self.bound
            .as_ref()
            .is_some_and(|b| b.target.start.is_some())
    }

    pub(crate) fn fingerprint(&self) -> Result<&str, GateError> {
        Ok(&self.binding()?.sha256)
    }

    pub(crate) fn matches(
        &self,
        receipt: &Receipt,
        root: &Path,
        revision: &Revision,
    ) -> Result<bool, GateError> {
        let bound = self.binding()?;
        if receipt.environment != self.environment
            || receipt.revision != *revision
            || receipt.operator_sha256 != bound.sha256
            || receipt.rules != self.rules
            || receipt.scenarios.len() != self.scenarios.len()
            || receipt.specification_sha256
                != digest(&contract::required(
                    root,
                    revision,
                    &bound.target.specification,
                )?)
        {
            return Ok(false);
        }
        for (name, row) in self.scenarios.iter().zip(&receipt.scenarios) {
            if *name != row.name
                || row.outcome != GateOutcome::Passed
                || row.exit_code != Some(0)
                || row.sha256
                    != digest(&contract::required(
                        root,
                        revision,
                        &bound.target.scenarios[name].file,
                    )?)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Receipt {
    pub(crate) fn proves(&self, criterion: &str) -> bool {
        self.rules
            .iter()
            .filter(|r| r.criterion == criterion)
            .all(|rule| {
                self.scenarios.iter().any(|s| {
                    s.name == rule.scenario
                        && s.outcome == GateOutcome::Passed
                        && s.exit_code == Some(0)
                })
            })
    }
}

fn plain_variable(key: &str, value: &str) -> bool {
    let scanner = crate::secret_scan::Scanner::default();
    valid_id(key)
        && value.len() <= 512
        && value.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        && scanner.check("Morse variable", value).is_ok()
        && scanner
            .check("Morse variable", &format!("{key}={value:?}"))
            .is_ok()
}

impl Target {
    fn socket(&self, port: Option<u16>) -> Result<SocketAddr, GateError> {
        let address = if self.start.is_some() {
            let host = self
                .address
                .strip_suffix(":{port}")
                .ok_or(GateError::MorsePolicy)?;
            format!("{host}:{}", port.ok_or(GateError::MorsePolicy)?)
        } else {
            self.address.clone()
        };
        address
            .parse::<SocketAddr>()
            .ok()
            .filter(|a| a.ip().is_loopback() && a.port() != 0)
            .ok_or(GateError::MorsePolicy)
    }

    fn valid(&self, selected: &[String]) -> bool {
        valid_id(&self.spec_id)
            && self
                .vars
                .iter()
                .all(|(key, value)| plain_variable(key, value))
            && self.version_path.starts_with('/')
            && !self.version_path.starts_with("//")
            && self.version_path.len() <= 256
            && self
                .version_path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
            && self.start.as_ref().is_none_or(|args| {
                args.first()
                    .is_some_and(|p| Path::new(p).is_absolute() && operator_file(Path::new(p)))
                    && args.iter().all(|a| !a.contains('\0'))
            })
            && relative(&self.specification)
            && selected.iter().all(|name| {
                self.scenarios.get(name).is_some_and(|s| {
                    // DIT finds scenarios only below its document folder.
                    s.file.starts_with("docs/")
                        && relative(&s.file)
                        && s.file != self.specification
                        && s.operations.iter().all(|op| contract::operation(op))
                })
            })
    }
}
