//! Time arrives with the reading. Store thirds of seconds so a short interval
//! can pay down accumulated failures without rounding away every healthy tick.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Health {
    #[default]
    Healthy,
    Unknown,
    Failing,
}

#[derive(Default, Serialize)]
pub(crate) struct Reading {
    pub health: Health,
    pub failures: BTreeMap<String, Value>,
    pub unknown: Vec<String>,
    #[serde(skip)]
    pub passed: Vec<String>,
}

impl Reading {
    pub fn fail(&mut self, name: &str, value: Value) {
        self.health = Health::Failing;
        self.failures.insert(name.into(), value);
    }

    pub fn missing(&mut self, name: &str) {
        if self.health != Health::Failing {
            self.health = Health::Unknown;
        }
        self.unknown.push(name.into());
    }

    pub fn offline(&mut self) {
        if self.health == Health::Failing {
            self.health = Health::Unknown;
            self.missing("network");
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Timing {
    pub threshold: i64,
    pub recovery: i64,
    pub settle: i64,
    pub cap: i64,
    pub stale: i64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Signal {
    pub first: i64,
    pub last: i64,
    pub count: u64,
    pub value: Value,
    pub peak: Option<f64>,
}

type Signals = BTreeMap<String, Signal>;

fn join(signals: &mut Signals, reading: &Reading, now: i64) {
    for (name, value) in &reading.failures {
        let signal = signals.entry(name.clone()).or_insert_with(|| Signal {
            first: now,
            last: now,
            count: 0,
            value: Value::Null,
            peak: None,
        });
        signal.last = now;
        signal.count += 1;
        signal.value.clone_from(value);
        if let Some(rate) = value["rate"].as_f64() {
            signal.peak = Some(rate.max(signal.peak.unwrap_or_default()));
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Tally {
    first: i64,
    last: Option<i64>,
    passed: u64,
    unknown: u64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Incident {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checks: Option<BTreeMap<String, Tally>>,
    pub started_at: i64,
    pub opened_at: i64,
    pub recovered_at: Option<i64>,
    pub returns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_return_at: Option<i64>,
    pub signals: Signals,
    settling: i64,
}

impl Incident {
    fn count_checks(&mut self, reading: &Reading, now: i64) {
        let checks = self.checks.get_or_insert_with(BTreeMap::new);
        let empty = || Tally {
            first: now,
            last: None,
            passed: 0,
            unknown: 0,
        };
        for name in &reading.passed {
            let tally = checks.entry(name.clone()).or_insert_with(empty);
            tally.passed += 1;
            tally.last = Some(now);
        }
        for name in &reading.unknown {
            if name.starts_with("check:") {
                checks.entry(name.clone()).or_insert_with(empty).unknown += 1;
            }
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    pub at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_failed: Option<bool>,
    pub health: Option<Health>,
    bad: i64,
    first: Option<i64>,
    pending: Signals,
    blind: i64,
    pub blind_since: Option<i64>,
    healthy_since: Option<i64>,
    healthy: i64,
    pub incident: Option<Incident>,
}

impl State {
    fn reset_bad(&mut self) {
        self.bad = 0;
        self.first = None;
        self.pending.clear();
    }

    pub fn gap(&mut self) {
        self.reset_bad();
        self.blind = 0;
        self.blind_since = None;
        self.health = None;
        self.healthy_since = None;
        self.healthy = 0;
    }

    // The returned record, if any, closed on this reading.
    pub fn observe(&mut self, now: i64, reading: &Reading, t: Timing) -> Option<Incident> {
        let elapsed = now.saturating_sub(self.at.unwrap_or(now)).max(0);
        if elapsed > t.stale {
            self.gap();
        }
        let step = if self.health.is_some() {
            elapsed.min(t.cap)
        } else {
            0
        };
        let same = if self.health == Some(reading.health) {
            step
        } else {
            0
        };
        let measured = self.health.is_some_and(|h| h != Health::Unknown);
        self.at = Some(now);
        self.health = Some(reading.health);
        let limit = t.threshold * 3;
        if reading.health == Health::Unknown {
            self.blind += 3 * same;
            if self.blind >= limit {
                self.blind_since.get_or_insert(now);
            }
        } else if measured {
            self.blind = (self.blind - step).max(0);
            if self.blind == 0 {
                self.blind_since = None;
            }
        }
        if reading.health == Health::Healthy {
            self.healthy_since.get_or_insert(now);
            self.healthy += same;
            self.bad = (self.bad - same).max(0);
            if self.bad == 0 {
                self.reset_bad();
            }
        } else {
            self.healthy_since = None;
            self.healthy = 0;
        }
        if reading.health == Health::Failing {
            self.first.get_or_insert(now);
            self.bad += 3 * same;
            if let Some(issue) = &mut self.incident {
                join(&mut issue.signals, reading, now);
            } else {
                join(&mut self.pending, reading, now);
            }
            if self.bad >= limit {
                if let Some(issue) = &mut self.incident {
                    if issue.recovered_at.take().is_some() {
                        issue.returns += 1;
                    }
                } else {
                    self.incident = Some(Incident {
                        started_at: self.first.unwrap_or(now),
                        opened_at: now,
                        recovered_at: None,
                        returns: 0,
                        last_return_at: None,
                        checks: None,
                        signals: std::mem::take(&mut self.pending),
                        settling: 0,
                    });
                }
            }
            if let Some(issue) = &mut self.incident {
                issue.count_checks(reading, now);
            }
        }
        if reading.health != Health::Healthy {
            return None;
        }
        let issue = self.incident.as_mut()?;
        if issue.recovered_at.is_some() {
            issue.settling += same;
        } else if self.healthy >= t.recovery {
            issue.recovered_at = self.healthy_since;
            issue.settling = 0;
            self.reset_bad();
        } else {
            return None;
        }
        if self.incident.as_ref()?.settling >= t.settle {
            self.reset_bad();
            return self.incident.take();
        }
        None
    }
}
