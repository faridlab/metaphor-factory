//! Only the GitHub CLI reads credentials. Keep both output streams private.
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;

use super::Problem;
use crate::{
    gate_diagnostics::{Output, Redactor},
    provider::{Invocation, provider_process},
    supervisor::{self, ExecutionError},
};

pub(super) struct Client<'a> {
    account: &'a crate::spaces::Account,
    pub(super) start: Instant,
    timeout: Duration,
    cancel: &'a AtomicBool,
    pause: Duration,
    limit: Duration,
}

impl<'a> Client<'a> {
    pub(super) fn new(
        timeout: Duration,
        cancel: &'a AtomicBool,
        account: &'a crate::spaces::Account,
    ) -> Self {
        Self {
            account,
            start: Instant::now(),
            timeout,
            cancel,
            pause: Duration::from_secs(2),
            limit: Duration::ZERO,
        }
    }

    fn remaining(&self) -> Result<Duration, Problem> {
        supervisor::check_cancel(self.cancel)?;
        let left = self.timeout.saturating_sub(self.start.elapsed());
        if left.is_zero() {
            return Err(ExecutionError::TimedOut.into());
        }
        Ok(left)
    }

    fn wait(&self, delay: Duration) -> Result<(), Problem> {
        let start = Instant::now();
        loop {
            let left = self.remaining()?;
            let delay = delay.saturating_sub(start.elapsed());
            if delay.is_zero() {
                return Ok(());
            }
            std::thread::sleep(delay.min(left).min(Duration::from_millis(50)));
        }
    }

    pub(super) fn backoff(&mut self) -> Result<(), Problem> {
        let delay = self.pause.max(std::mem::take(&mut self.limit));
        self.pause = (self.pause * 2).min(Duration::from_secs(30));
        self.wait(delay)
    }

    pub(super) fn get<T: DeserializeOwned>(&mut self, path: &str) -> Result<T, Problem> {
        loop {
            if !self.limit.is_zero() {
                self.backoff()?;
            }
            let mut command = provider_process("gh", &["GH_CONFIG_DIR"]);
            self.account
                .gh(&mut command)
                .map_err(|_| Problem::Connection)?;
            command
                .current_dir("/")
                .env("GH_PROMPT_DISABLED", "1")
                .env("GH_NO_UPDATE_NOTIFIER", "1")
                .args([
                    "api",
                    "--hostname",
                    "github.com",
                    "--method",
                    "GET",
                    "--include",
                    path,
                ]);
            let mut stdout = Output::private();
            let status = supervisor::capture_gate(
                Invocation {
                    command,
                    stdin: Vec::new(),
                },
                self.remaining()?,
                self.cancel,
                &Redactor::for_process(),
                &mut stdout,
                &mut Output::private(),
            )?;
            self.remaining()?;
            let response = std::str::from_utf8(stdout.complete()).map_err(|_| Problem::Invalid)?;
            let Some((headers, body)) = response
                .split_once("\r\n\r\n")
                .or_else(|| response.split_once("\n\n"))
            else {
                return Err(if status.success() {
                    Problem::Invalid
                } else {
                    Problem::Connection
                });
            };
            let (code, limit) = headers_and_limit(headers)?;
            self.limit = limit;
            match code {
                200 if status.success() => {
                    if !body.trim_start().starts_with('{') {
                        return Err(Problem::Invalid);
                    }
                    return serde_json::from_str(body).map_err(|_| Problem::Invalid);
                }
                404 | 422 => return Err(Problem::Missing),
                429 | 403 if !limit.is_zero() => self.backoff()?,
                429 => {
                    self.limit = Duration::from_secs(60);
                    self.backoff()?;
                }
                _ => return Err(Problem::Connection),
            }
        }
    }
}

fn headers_and_limit(headers: &str) -> Result<(u16, Duration), Problem> {
    let mut lines = headers.lines();
    let mut status = lines
        .next()
        .ok_or(Problem::Invalid)?
        .split_ascii_whitespace();
    if !matches!(status.next(), Some("HTTP/1.1" | "HTTP/2" | "HTTP/2.0")) {
        return Err(Problem::Invalid);
    }
    let code = status
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or(Problem::Invalid)?;
    let mut retry = 0;
    let mut exhausted = false;
    let mut reset = None;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or(Problem::Invalid)?;
        let seconds = || value.trim().parse::<u64>().map_err(|_| Problem::Invalid);
        if key.eq_ignore_ascii_case("retry-after") {
            retry = retry.max(seconds()?.max(1));
        } else if key.eq_ignore_ascii_case("x-ratelimit-remaining") {
            exhausted |= seconds()? == 0;
        } else if key.eq_ignore_ascii_case("x-ratelimit-reset") {
            reset = Some(seconds()?);
        }
    }
    if exhausted {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        retry = retry.max(reset.map_or(60, |at| at.saturating_sub(now).max(1)));
    }
    Ok((code, Duration::from_secs(retry)))
}
