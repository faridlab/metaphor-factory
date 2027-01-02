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

fn reconnect(text: &str) -> Option<&str> {
    let (count, detail) = text.strip_prefix("Reconnecting... ")?.split_once(" (")?;
    let (current, total) = count.split_once('/')?;
    if [current, total]
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    detail.strip_suffix(')')
}

fn codex(message: &str) -> Outage {
    let text = reconnect(message).unwrap_or(message);
    if let Some((code, _)) = text
        .strip_prefix("unexpected status ")
        .and_then(|s| s.split_once(' '))
        && code.len() == 3
        && code.bytes().all(|b| b.is_ascii_digit())
    {
        return status(code.parse().unwrap_or_default(), None);
    }
    if text.starts_with("exceeded retry limit, last status: 429 ")
        || text.starts_with("You’ve hit your usage limit.")
        || text.starts_with("rate limit exceeded: ")
    {
        Outage::RateLimited { resets_at: None }
    } else if text == "Selected model is at capacity. Please try a different model." {
        Outage::Unavailable
    } else {
        Outage::Other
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
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_secs()).ok())
                .unwrap_or_default();
            claude(
                &raw,
                self.reset
                    .get()
                    .filter(|&t| t > now && t - now <= 366 * 86_400),
            )
        } else {
            let message = match raw["type"].as_str() {
                Some("error") => raw["message"].as_str(),
                Some("turn.failed") => raw["error"]["message"].as_str(),
                _ => None,
            };
            message.map_or(Outage::Other, codex)
        };
        self.reason.set(Some(reason));
    }
}
