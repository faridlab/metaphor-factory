//! A read-only interpretation of saved measurements. Only measured facts can
//! rule out a cause. Neither the agent nor a log line can select an action.
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

pub(super) type Patterns = BTreeMap<String, BTreeMap<String, u64>>;

const PATTERNS: &[(&str, &str, &[&str])] = &[
    (
        "memory",
        "The service ran out of memory.",
        &["out of memory", "cannot allocate memory"],
    ),
    (
        "disk",
        "The device ran out of space.",
        &["no space left on device"],
    ),
    (
        "connections",
        "The service reached its connection limit.",
        &["too many connections", "too many clients"],
    ),
    (
        "refused",
        "A connection was refused.",
        &["connection refused"],
    ),
    (
        "certificate",
        "A certificate expired.",
        &["certificate has expired"],
    ),
];

pub(super) fn count(patterns: &mut Patterns, source: &str, excerpt: &str) {
    for line in excerpt.lines() {
        let lower = line.to_ascii_lowercase();
        for &(code, _, phrases) in PATTERNS {
            if phrases.iter().any(|&phrase| lower.contains(phrase)) {
                *patterns
                    .entry(code.into())
                    .or_default()
                    .entry(source.into())
                    .or_default() += 1;
            }
        }
    }
}

pub(crate) struct Facts<'a> {
    pub details: &'a Value,
    pub deployment: &'a Value,
    pub work: &'a Value,
    pub recovery: &'a Value,
    pub hotfix: &'a Value,
}

#[derive(Serialize)]
struct Item {
    key: String,
    origin: &'static str,
    state: &'static str,
    sentence: String,
    #[serde(rename = "for")]
    supports: Vec<Value>,
    against: Vec<Value>,
    unknown: Vec<Value>,
    action: Option<Value>,
}

fn item(key: &str, origin: &'static str, sentence: impl Into<String>) -> Item {
    Item {
        key: key.into(),
        origin,
        state: "possible",
        sentence: sentence.into(),
        supports: vec![],
        against: vec![],
        unknown: vec![],
        action: None,
    }
}

fn quantity(count: i128, unit: &str) -> String {
    let suffix = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{suffix}")
}

fn evidence(sentence: impl AsRef<str>, at: Option<i64>) -> Value {
    json!({"sentence":sentence.as_ref(),"at":at})
}

impl Facts<'_> {
    fn later_failure(&self) -> Option<i64> {
        let deadline = self.recovery["deadline"].as_i64()?;
        if self.details["returns"].as_u64()? != self.recovery["returns"].as_u64()? {
            return None;
        }
        self.details["signals"]
            .as_object()?
            .values()
            .filter_map(|signal| signal["last"].as_i64())
            .filter(|&last| last >= deadline)
            .max()
    }

    fn outcome(&self, cause: &mut Item) {
        let rollback = cause.key == "deployment";
        let at = self.recovery["outcome_at"]
            .as_i64()
            .or_else(|| self.recovery["finished"].as_i64());
        match self.recovery["reason"].as_str() {
            Some("confirmed") => cause.supports.push(evidence(
                if rollback {
                    "The service recovered after the return to the previous version."
                } else {
                    "The service recovered after the restart."
                },
                at,
            )),
            Some("failed-again") => cause.against.push(evidence(
                if rollback {
                    "The service failed again on the previous version."
                } else {
                    "The service failed again after the restart."
                },
                at,
            )),
            Some("not-recovered") => {
                if let Some(last) = self.later_failure() {
                    cause.state = "ruled_out";
                    cause.against.push(evidence(
                        if rollback {
                            "The service still failed on the previous version after the return."
                        } else {
                            "The service still failed after the restart."
                        },
                        Some(last),
                    ));
                } else {
                    cause.unknown.push(evidence(
                        "No later failure in the same outage was established.",
                        at,
                    ));
                }
            }
            Some("rollback-failed" | "outcome-unknown" | "receipt-unresolved") => {
                cause
                    .unknown
                    .push(evidence("The result of the recovery step is unknown.", at));
            }
            _ => {}
        }
    }

    fn release(&self, started: i64) -> Option<Item> {
        let receipt = self.deployment;
        if receipt == "receipt unavailable" {
            let mut cause = item(
                "deployment",
                "measured",
                "The last deployment affected the service.",
            );
            cause
                .unknown
                .push(evidence("The deployment record could not be read.", None));
            return Some(cause);
        }
        let after = receipt["after"].as_str()?;
        let before = receipt["before"].as_str().unwrap_or("an unknown version");
        let millis = receipt["started_ms"].as_i64()?;
        let at = Some(millis.div_euclid(1000));
        let mut cause = item(
            "deployment",
            "measured",
            format!("The deployment from {before} to {after} affected the service."),
        );
        // Readings have whole seconds. A deployment in the same second may be earlier.
        let age = i128::from(started) * 1000 - i128::from(millis);
        if age <= -1000 {
            cause.state = "ruled_out";
            cause.against.push(evidence(
                "The failures began before this deployment started.",
                at,
            ));
        } else if age <= 86_400_000 {
            let elapsed = quantity(age.max(0) / 60_000, "minute");
            cause.supports.push(evidence(
                format!("It started {elapsed} before the failures began."),
                at,
            ));
        } else {
            let elapsed = quantity(age / 86_400_000, "day");
            cause.against.push(evidence(
                format!("It started {elapsed} before the failures began."),
                at,
            ));
        }
        if receipt["state"] == "restored" {
            cause.against.push(evidence(
                "The previous version was already back when the incident opened.",
                self.details["opened_at"].as_i64(),
            ));
        }
        let plan = &self.recovery["plan"];
        if plan["step"] == "rollback" && plan["from"] == after {
            self.outcome(&mut cause);
        }
        Some(cause)
    }

    fn action(&self) -> Option<(&'static str, Value)> {
        let state = self.recovery["state"].as_str();
        let step = self.recovery["plan"]["step"].as_str();
        if !matches!(state, Some("approved" | "running" | "confirming"))
            && self.hotfix["active"] == true
        {
            let sentence = match self.hotfix["events"][0]["stage"].as_str() {
                Some("approval" | "production-approval") => {
                    "The fix is waiting for the owner's approval."
                }
                _ => "A fix for this version is in progress.",
            };
            return Some(("defect", json!({"code":"hotfix","sentence":sentence})));
        }
        let (key, action) = match step? {
            "rollback" => ("deployment", "The return to the previous version"),
            "restart" => ("process", "The restart"),
            _ => return None,
        };
        let sentence = match state? {
            "proposed" => format!("{action} is waiting for the owner's approval."),
            "approved" => format!("{action} was approved."),
            "running" => format!("{action} is in progress."),
            "confirming" => format!("{action} finished. The watcher is checking the result."),
            _ => return None,
        };
        Some((key, json!({"code":step,"sentence":sentence})))
    }
}

fn check(key: &str, tally: &Value, signal: Option<&Value>) -> Option<Item> {
    let sentence = if key == "network" {
        "The network is unavailable.".into()
    } else if let Some(name) = key.strip_prefix("check:") {
        format!("The service check {name} is failing.")
    } else {
        format!(
            "The service reported the {} alert.",
            key.strip_prefix("alert:")?
        )
    };
    let mut cause = item(key, "measured", sentence);
    let unknown = tally["unknown"].as_u64();
    if let Some(n @ 1..) = unknown {
        cause.unknown.push(evidence(
            format!(
                "The check was unavailable in {}.",
                quantity(i128::from(n), "reading")
            ),
            None,
        ));
    }
    let pass = tally["last"].as_i64();
    if let Some(failure) = signal {
        let last = failure["last"].as_i64();
        if let Some(n) = failure["count"].as_u64() {
            cause.supports.push(evidence(
                format!("It failed in {}.", quantity(i128::from(n), "reading")),
                last,
            ));
        }
        if pass.zip(last).is_some_and(|(p, f)| p > f) {
            cause.against.push(evidence(
                "It passed again while the service still failed.",
                pass,
            ));
        }
    } else {
        let n = tally["passed"].as_u64()?;
        if n == 0 {
            return (!cause.unknown.is_empty()).then_some(cause);
        }
        let ruled_out = n >= 3 && unknown == Some(0) && pass.is_some();
        if ruled_out {
            cause.state = "ruled_out";
        }
        let all = if ruled_out { "all " } else { "" };
        let readings = quantity(i128::from(n), "recorded reading");
        cause.against.push(evidence(
            format!("It passed in {all}{readings} while the service failed."),
            pass,
        ));
    }
    Some(cause)
}

fn defect(fix: &Value) -> Option<Item> {
    let events = fix["events"].as_array()?;
    let mut cause = item("defect", "hotfix", "The running version has a defect.");
    for event in events {
        let at = event["at"].as_i64();
        match event["stage"].as_str() {
            Some("restored") if event["early"] == false => cause
                .supports
                .push(evidence("The service recovered after the fix.", at)),
            Some("restored") => cause.unknown.push(evidence(
                "The service had already recovered before the fix.",
                at,
            )),
            Some("ineffective") => cause
                .against
                .push(evidence("The fix did not restore the service.", at)),
            _ => {}
        }
    }
    Some(cause)
}

fn logs(patterns: &Value, items: &mut Vec<Item>) {
    for &(code, sentence, _) in PATTERNS {
        let Some(sources) = patterns[code].as_object() else {
            continue;
        };
        let mut cause = item(&format!("log:{code}"), "log", sentence);
        for (source, count) in sources {
            if let Some(n @ 1..) = count.as_u64() {
                cause.supports.push(evidence(
                    if n == 1 {
                        format!("1 line in {source} mentions it. Log text is not proof.")
                    } else {
                        format!("{n} lines in {source} mention it. Log text is not proof.")
                    },
                    None,
                ));
            }
        }
        if !cause.supports.is_empty() {
            items.push(cause);
        }
    }
}

fn claims(estimate: &Value, items: &mut Vec<Item>) {
    if let Some(entries) = estimate["causes"].as_array() {
        for (index, claim) in entries.iter().take(5).enumerate() {
            let Some(text) = claim["cause"].as_str() else {
                continue;
            };
            let mut cause = item(&format!("agent:{}", index + 1), "agent", text);
            for (field, side) in [
                ("supports", &mut cause.supports),
                ("contradicts", &mut cause.against),
            ] {
                for line in claim[field]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(4)
                    .filter_map(Value::as_str)
                {
                    side.push(evidence(line, None));
                }
            }
            items.push(cause);
        }
    } else if estimate.get("causes").is_none()
        && let Some(text) = estimate["likely_cause"].as_str()
    {
        let mut cause = item("agent:1", "agent", text);
        cause
            .unknown
            .push(evidence("The agent gave no evidence for it.", None));
        items.push(cause);
    }
}

pub(crate) fn list(facts: &Facts<'_>) -> Value {
    let unavailable = |code: &str, sentence: &str| {
        json!({"state":{"code":code,"sentence":sentence},
        "acting_on":null,"total":null,"items":[]})
    };
    let damaged = || unavailable("unknown", "The saved causes cannot be read.");
    let details = facts.details;
    let (Some(started), Some(signals)) = (
        details["started_at"].as_i64(),
        details["signals"].as_object(),
    ) else {
        return damaged();
    };
    let Some(raw) = details.get("checks") else {
        return unavailable("not_recorded", "No causes were recorded for this incident.");
    };
    let Some(checks) = raw.as_object() else {
        return damaged();
    };
    if signals
        .values()
        .any(|signal| signal["last"].as_i64().is_none() || signal["count"].as_u64().is_none())
        || checks
            .values()
            .any(|tally| tally["passed"].as_u64().is_none() || tally["unknown"].as_u64().is_none())
    {
        return damaged();
    }
    let mut items = Vec::new();
    items.extend(facts.release(started));
    for (key, signal) in signals {
        if key.starts_with("check:") || key.starts_with("alert:") {
            items.extend(check(key, &raw[key], Some(signal)));
        }
    }
    for (key, tally) in checks {
        if (key == "network" || key.starts_with("check:")) && !signals.contains_key(key) {
            items.extend(check(key, tally, None));
        }
    }
    if facts.recovery["plan"]["step"] == "restart" {
        let mut cause = item(
            "process",
            "measured",
            "The running service needs a restart.",
        );
        cause.supports.push(evidence(
            "A service check failed and no deployment was inside the configured recovery window.",
            facts.recovery["prepared"].as_i64(),
        ));
        facts.outcome(&mut cause);
        items.push(cause);
    }
    items.extend(defect(facts.hotfix));
    logs(&facts.work["patterns"], &mut items);
    claims(&facts.work["explanation"], &mut items);
    let acting_on = facts.action().and_then(|(key, action)| {
        let cause = items.iter_mut().find(|cause| cause.key == key)?;
        cause.action = Some(action);
        Some(key)
    });
    items.sort_by_key(|cause| (cause.action.is_none(), cause.state == "ruled_out"));
    let total = items.len();
    items.truncate(100);
    let (code, sentence) = if total == 0 {
        ("none_found", "No possible cause has been found yet.")
    } else {
        (
            "recorded",
            "These are the possible causes and the evidence for each.",
        )
    };
    json!({"state":{"code":code,"sentence":sentence},"acting_on":acting_on,"total":total,"items":items})
}
