//! Reconnect notices that Codex prints as errors while it continues to work.
//!
//! The accepted wording was recorded from Codex CLI 0.180.0. Any other wording
//! remains a provider failure.

use serde_json::Value;

/// Return the cause inside a notice about a lost connection or an unavailable service.
pub(super) fn notice(event: &Value) -> Option<&str> {
    if event.as_object()?.len() != 2 || event["type"] != "error" {
        return None;
    }
    let (counter, detail) = event["message"]
        .as_str()?
        .strip_prefix("Reconnecting... ")?
        .split_once(" (")?;
    let detail = detail.strip_suffix(')')?;
    let known = if counter == "waiting for network" {
        detail.starts_with("Connection failed: ")
    } else {
        let (attempt, limit) = counter.split_once('/')?;
        if !attempt
            .bytes()
            .chain(limit.bytes())
            .all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let attempt: u32 = attempt.parse().ok()?;
        if !(1..=limit.parse().ok()?).contains(&attempt) {
            return None;
        }
        detail.starts_with("stream disconnected before completion: ")
            || detail
                == "We’re currently experiencing high demand, which may cause temporary errors."
            || detail
                .strip_prefix("unexpected status ")
                .and_then(|tail| tail.split_once(' '))
                .is_some_and(|(status, _)| match status.as_bytes() {
                    [b'5', b'0'..=b'9', b'0'..=b'9'] => true,
                    b"404" => detail.rsplit_once(", url: ").is_some_and(|(_, url)| {
                        url.strip_prefix("ws://")
                            .or_else(|| url.strip_prefix("wss://"))
                            .is_some_and(|address| {
                                !address.is_empty() && !address.contains(char::is_whitespace)
                            })
                    }),
                    _ => false,
                })
    };
    if !known {
        return None;
    }

    // Free text from the service can hide a limit or a sign-in problem.
    let text = detail.to_ascii_lowercase().replace(['-', '_'], " ");
    (![
        "rate limit",
        "usage limit",
        "quota",
        "too many requests",
        "unauthorized",
        "forbidden",
        "authentication",
        "not authenticated",
        "sign in",
        "sign out",
        "not logged in",
        "login required",
        "invalid api key",
    ]
    .iter()
    .any(|phrase| text.contains(*phrase)))
    .then_some(detail)
}
