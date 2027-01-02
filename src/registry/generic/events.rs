//! A JSON pointer always selects a value in one bounded event.
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider::{Activity, Event, ProviderError};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mapping {
    kind: String,
    started: String,
    session: String,
    model: Option<String>,
    progress: Option<String>,
    activity: Option<String>,
    action: Option<String>,
    path: Option<String>,
    text: Option<String>,
    output: String,
    completed: String,
    reason: Option<String>,
    failed: String,
    rate_limited: Option<String>,
}

fn pointer(path: &str) -> bool {
    let mut chars = path.chars();
    if chars.next() != Some('/') {
        return false;
    }
    while let Some(c) = chars.next() {
        if c.is_control() || (c == '~' && !matches!(chars.next(), Some('0' | '1'))) {
            return false;
        }
    }
    true
}

#[derive(Default)]
pub(super) struct Decoder {
    pub(super) unknown: u64,
    session: Option<String>,
    message: Option<String>,
    next_step: bool,
}

impl Mapping {
    pub(super) fn valid(&self) -> bool {
        if self.activity.is_some() != self.action.is_some() {
            return false;
        }
        let mut seen = std::collections::BTreeSet::new();
        [
            Some(&self.kind),
            Some(&self.session),
            Some(&self.output),
            self.model.as_ref(),
            self.reason.as_ref(),
            self.path.as_ref(),
            self.action.as_ref(),
        ]
        .into_iter()
        .flatten()
        .all(|p| pointer(p))
            && [
                Some(&self.started),
                Some(&self.completed),
                Some(&self.failed),
                self.progress.as_ref(),
                self.text.as_ref(),
                self.activity.as_ref(),
                self.rate_limited.as_ref(),
            ]
            .into_iter()
            .flatten()
            .all(|s| !s.is_empty() && seen.insert(s))
    }

    pub(super) fn decode(
        &self,
        state: &mut Decoder,
        line: &str,
        deny_tools: bool,
    ) -> Result<Option<Event>, ProviderError> {
        let value: Value = serde_json::from_str(line)?;
        if !value.is_object() {
            return Err(ProviderError::InvalidField("event object"));
        }
        let field = |key: &str| {
            value
                .pointer(key)
                .and_then(Value::as_str)
                .ok_or(ProviderError::InvalidField("mapped string"))
        };
        let kind = field(&self.kind)?;
        if deny_tools && matches!(kind, "tool_use" | "tool_call") {
            return Err(ProviderError::ReviewOperation);
        }
        let event = if kind == self.started {
            let session = field(&self.session)?.to_owned();
            if state.next_step && state.session.as_ref() == Some(&session) {
                state.next_step = false;
                Event::Progress
            } else {
                state.session = Some(session.clone());
                match &self.model {
                    Some(key) => Event::StartedWithModel {
                        session,
                        model: field(key)?.to_owned(),
                    },
                    None => Event::Started { session },
                }
            }
        } else if Some(kind) == self.progress.as_deref() {
            Event::Progress
        } else if Some(kind) == self.activity.as_deref() {
            let activity = Activity::deserialize(
                self.action
                    .as_deref()
                    .and_then(|key| value.pointer(key))
                    .ok_or(ProviderError::InvalidField("activity"))?,
            )
            .map_err(|_| ProviderError::InvalidField("activity"))?;
            activity.event(
                self.path
                    .as_deref()
                    .and_then(|p| value.pointer(p)?.as_str()),
            )
        } else if Some(kind) == self.text.as_deref() {
            state.message = Some(field(&self.output)?.to_owned());
            Event::Progress
        } else if kind == self.completed {
            // A tool step is not the end of an OpenCode turn.
            if let Some(key) = &self.reason {
                match field(key)? {
                    "stop" => {}
                    "tool-calls" if deny_tools => return Err(ProviderError::ReviewOperation),
                    "tool-calls" => {
                        state.message = None;
                        state.next_step = true;
                        return Ok(Some(Event::Progress));
                    }
                    _ => return Ok(Some(Event::Failed { usage: None })),
                }
            }
            let output = if self.text.is_some() {
                state
                    .message
                    .take()
                    .ok_or(ProviderError::InvalidField("text"))?
            } else {
                field(&self.output)?.to_owned()
            };
            Event::Completed {
                output,
                usage: None,
            }
        } else if kind == self.failed {
            Event::Failed { usage: None }
        } else if Some(kind) == self.rate_limited.as_deref() {
            Event::RateLimited {
                at_least: 0,
                usage: None,
                terminal: true,
            }
        } else {
            state.unknown = state.unknown.saturating_add(1);
            return Ok(None);
        };
        Ok(Some(event))
    }
}
