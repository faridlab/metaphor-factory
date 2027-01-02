//! Structured provider failures. Never infer an outage from model or tool output.

use crate::model_policy::Provider;
use crate::provider::{AuthStatus, Capabilities, Event, ProviderError};
use serde_json::Value;
use std::cell::Cell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outage {
    NotInstalled,
    SignedOut,
    Unavailable,
    RateLimited { resets_at: Option<i64> },
    Other,
}

fn status(code: u64, resets_at: Option<i64>) -> Outage {
    match code {
        401 => Outage::SignedOut,
        429 => Outage::RateLimited { resets_at },
        500..=599 => Outage::Unavailable,
        _ => Outage::Other,
    }
}

fn claude(event: &Value, reset: Option<i64>) -> Outage {
    if event["type"] != "result" || event["is_error"] != true {
        return Outage::Other;
    }
    if let Some(code) = event["api_error_status"].as_u64() {
        return status(code, reset);
    }
    match event["api_error"].as_str() {
        Some("no_credential") => Outage::SignedOut,
        Some("connection_failed") => Outage::Unavailable,
        _ => Outage::Other,
    }
}

/// Check the counter of a reconnect notice, such as `2/5`.
pub(crate) fn retry_count(count: &str) -> bool {
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u32>().ok())?
    };
    count.split_once('/').is_some_and(|(current, total)| {
        matches!((number(current), number(total)), (Some(n), Some(limit)) if (1..=limit).contains(&n))
    })
}

pub(crate) fn reconnect(text: &str) -> Option<&str> {
    let (count, detail) = text.strip_prefix("Reconnecting... ")?.split_once(" (")?;
    detail.strip_suffix(')').filter(|_| retry_count(count))
}

pub(crate) const MAX_PAUSE: u32 = 300;
const MAX_RESET: u32 = 366 * 86_400;

fn unix_seconds() -> Option<i64> {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    i64::try_from(elapsed.as_secs()).ok()
}

fn retry_seconds(text: &str) -> Option<u32> {
    let (_, value) = text
        .strip_suffix("s.")?
        .rsplit_once(" Please try again in ")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (whole, round_up) = match value.split_once('.') {
        Some((whole, fraction)) if digits(fraction) => (whole, fraction.bytes().any(|b| b != b'0')),
        Some(_) => return None,
        None => (value, false),
    };
    if !digits(whole) {
        return None;
    }
    let seconds = whole
        .parse::<u32>()
        .ok()?
        .checked_add(u32::from(round_up))?;
    (seconds <= MAX_RESET).then_some(seconds)
}

pub(crate) fn plan_limit(text: &str) -> bool {
    text.starts_with("You’ve hit your usage limit.")
        || text
            .strip_prefix("You’ve hit your usage limit for ")
            .is_some_and(|rest| rest.contains(". Switch to another model now"))
}

fn exhausted(text: &str) -> bool {
    plan_limit(text)
        || matches!(
            text,
            "Your workspace is out of credits. Add credits to continue."
                | "Your workspace is out of credits. Ask your workspace owner to refill in order to continue."
                | "You hit your spend cap set in your workspace. Increase your spend cap to continue."
                | "You hit your spend cap set by the owner of your workspace. Ask an owner to increase your spend cap to continue."
                | "Quota exceeded. Check your plan and billing details."
        )
}

/// The outage controls substitution. The minimum pause applies to the shared account.
pub(crate) fn codex(event: &Value) -> (Outage, u32) {
    let message = match event["type"].as_str() {
        Some("error") => &event["message"],
        Some("turn.failed") => &event["error"]["message"],
        _ => return (Outage::Other, 0),
    };
    if event["error"]["code"] == "rate_limit_exceeded"
        || event["code"] == "rate_limit_exceeded"
        || event["error"]["status_code"] == 429
        || event["error"]["status"] == 429
        || event["status_code"] == 429
    {
        return (Outage::RateLimited { resets_at: None }, 0);
    }
    let Some(message) = message.as_str() else {
        return (Outage::Other, 0);
    };
    codex_text(reconnect(message).unwrap_or(message))
}

fn codex_text(text: &str) -> (Outage, u32) {
    if let Some((code, _)) = text
        .strip_prefix("unexpected status ")
        .and_then(|s| s.split_once(' '))
        && code.len() == 3
        && code.bytes().all(|b| b.is_ascii_digit())
    {
        return (status(code.parse().unwrap_or_default(), None), 0);
    }
    let limited = Outage::RateLimited { resets_at: None };
    if exhausted(text) {
        (limited, MAX_PAUSE)
    } else if text.starts_with("exceeded retry limit, last status: 429 ") {
        (limited, 0)
    } else if text.starts_with("rate limit exceeded: ") {
        let delay = retry_seconds(text);
        let resets_at = delay.and_then(|s| unix_seconds()?.checked_add(i64::from(s)));
        (
            Outage::RateLimited { resets_at },
            delay.unwrap_or_default().min(MAX_PAUSE),
        )
    } else if text == "Selected model is at capacity. Please try a different model." {
        (Outage::Unavailable, 0)
    } else {
        (Outage::Other, 0)
    }
}

#[derive(Default)]
pub(crate) struct Observation {
    pub reason: Cell<Option<Outage>>,
    reset: Cell<Option<i64>>,
}

impl Observation {
    pub fn clear(&self) {
        self.reason.set(None);
        self.reset.set(None);
    }

    pub fn probe(&self, result: &Result<Capabilities, ProviderError>) {
        self.reason.set(match result {
            Err(ProviderError::Unavailable { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Some(Outage::NotInstalled)
            }
            Ok(caps) if caps.authentication == AuthStatus::ReportedUnavailable => {
                Some(Outage::SignedOut)
            }
            _ => None,
        });
    }

    pub fn observe(&self, kind: Provider, line: &str, decoded: Option<&Event>) {
        match decoded {
            Some(Event::Reconnecting | Event::Disconnected { .. }) => {
                self.reason.set(Some(Outage::Unavailable));
            }
            Some(Event::Completed { .. }) => self.clear(),
            Some(
                Event::Progress
                | Event::Activity { .. }
                | Event::RateLimited {
                    terminal: false, ..
                },
            ) if kind == Provider::Codex => self.clear(),
            _ => {}
        }
        let Some(event @ (Event::RateLimited { .. } | Event::Failed { .. })) = decoded else {
            return;
        };
        if kind == Provider::Generic {
            if matches!(event, Event::RateLimited { .. }) {
                self.reason
                    .set(Some(Outage::RateLimited { resets_at: None }));
            }
            return;
        }
        let Ok(raw) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if matches!(
            event,
            Event::RateLimited {
                terminal: false,
                ..
            }
        ) {
            let info = &raw["rate_limit_info"];
            if kind == Provider::Claude
                && raw["type"] == "rate_limit_event"
                && info["status"] == "rejected"
            {
                self.reset.set(info["resetsAt"].as_i64());
            }
            return;
        }
        let reason = if kind == Provider::Claude {
            let now = unix_seconds().unwrap_or_default();
            claude(
                &raw,
                self.reset
                    .get()
                    .filter(|&t| t > now && t - now <= i64::from(MAX_RESET)),
            )
        } else {
            codex(&raw).0
        };
        self.reason.set(Some(reason));
    }
}
