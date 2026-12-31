//! Bounded diagnostics for gates. Raw bytes are held in memory only.

use std::collections::VecDeque;
use std::io::{self, Read};

const REPORT_LIMIT: usize = 1024 * 1024;
const EDGE: usize = 24 * 1024;

pub(crate) enum ReadState {
    End,
    Progress,
    Pending,
}

#[derive(Clone, Copy)]
pub(crate) enum StdoutKind {
    Diagnostic,
    OrcargoReport,
}

#[derive(Default)]
struct ReportBuffer {
    bytes: Vec<u8>,
    overflow: bool,
}

#[derive(Default)]
pub(crate) struct Output {
    report: Option<ReportBuffer>,
    log: Excerpt,
    pending: Vec<u8>,
    overlong: bool,
    inside_key: bool,
}

impl Output {
    pub(crate) fn read(
        &mut self,
        input: &mut impl Read,
        redactor: &Redactor,
    ) -> io::Result<ReadState> {
        let mut chunk = [0; 8192];
        match input.read(&mut chunk) {
            Ok(0) => Ok(ReadState::End),
            Ok(size) => {
                let bytes = chunk
                    .get(..size)
                    .ok_or_else(|| io::Error::other("invalid read size"))?;
                if let Some(report) = &mut self.report {
                    let room = REPORT_LIMIT.saturating_sub(report.bytes.len());
                    let (head, rest) = bytes.split_at(room.min(bytes.len()));
                    report.bytes.extend_from_slice(head);
                    report.overflow |= !rest.is_empty();
                }
                for part in bytes.split_inclusive(|byte| *byte == b'\n') {
                    self.append_bytes(part);
                    if part.ends_with(b"\n") {
                        self.append_line(redactor);
                    }
                }
                Ok(ReadState::Progress)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                Ok(ReadState::Pending)
            }
            Err(error) => Err(error),
        }
    }

    fn append_bytes(&mut self, part: &[u8]) {
        const KEY_HEADER: &[u8] = b"-----BEGIN ";
        self.pending.extend_from_slice(part);
        if self.overlong || self.pending.len() > EDGE {
            self.overlong = true;
            // A possible PEM header keeps following lines masked until an end marker.
            self.inside_key |= self
                .pending
                .windows(KEY_HEADER.len())
                .any(|window| window.eq_ignore_ascii_case(KEY_HEADER));
            let discard = self.pending.len().saturating_sub(KEY_HEADER.len() - 1);
            self.pending.drain(..discard);
        }
    }

    fn append_line(&mut self, redactor: &Redactor) {
        if self.overlong {
            self.log.push("[overlong line omitted]\n".to_owned());
            self.log.truncated = true;
        } else {
            self.log.push(redactor.line(
                &String::from_utf8_lossy(&self.pending),
                &mut self.inside_key,
            ));
        }
        self.overlong = false;
        self.pending.clear();
    }

    pub(crate) fn complete(&self) -> &[u8] {
        self.report
            .as_ref()
            .map_or(&[], |report| report.bytes.as_slice())
    }

    fn exceeds_limit(&self) -> bool {
        self.report.as_ref().is_some_and(|report| report.overflow)
    }

    fn excerpt(mut self, redactor: &Redactor) -> (String, bool) {
        if !self.pending.is_empty() || self.overlong {
            self.append_line(redactor);
        }
        self.log.finish()
    }
}

#[derive(Default)]
struct Excerpt {
    head: String,
    tail: VecDeque<String>,
    tail_bytes: usize,
    truncated: bool,
}

impl Excerpt {
    fn push(&mut self, line: String) {
        if self.tail.is_empty() && self.head.len() + line.len() <= EDGE {
            self.head.push_str(&line);
        } else {
            self.tail_bytes += line.len();
            self.tail.push_back(line);
            while self.tail_bytes > EDGE {
                if let Some(removed) = self.tail.pop_front() {
                    self.tail_bytes -= removed.len();
                    self.truncated = true;
                }
            }
        }
    }

    fn finish(mut self) -> (String, bool) {
        if self.truncated {
            self.head.push_str("[output truncated]\n");
        }
        for line in self.tail {
            self.head.push_str(&line);
        }
        (self.head, self.truncated)
    }
}

pub(crate) struct Redactor {
    values: Vec<String>,
}

impl Redactor {
    pub(crate) fn for_process() -> Self {
        let values = std::env::vars_os()
            .filter(|(name, _)| sensitive(&name.to_string_lossy()))
            .filter_map(|(_, value)| value.into_string().ok())
            .flat_map(|value| value.lines().map(str::to_owned).collect::<Vec<_>>())
            .filter(|value| !value.is_empty())
            .collect();
        Self { values }
    }

    pub(crate) fn text(&self, input: &str) -> String {
        let mut inside_key = false;
        input
            .split_inclusive('\n')
            .map(|line| self.line(line, &mut inside_key))
            .collect()
    }

    fn line(&self, input: &str, inside_key: &mut bool) -> String {
        let lower = input.to_ascii_lowercase();
        let begins_key = lower.contains("-----begin ") && lower.contains("private key-----");
        let ends_key = lower.contains("-----end ") && lower.contains("private key-----");
        *inside_key |= begins_key;
        let redact = *inside_key || sensitive(&lower) || provider_token(&lower);
        *inside_key &= !ends_key;
        if redact {
            return if input.ends_with('\n') {
                "[redacted]\n"
            } else {
                "[redacted]"
            }
            .to_owned();
        }
        self.values.iter().fold(input.to_owned(), |line, value| {
            line.replace(value, "[redacted]")
        })
    }
}

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "authorization",
        "credential",
        "private_key",
        "access_key",
        "database_url",
    ]
    .iter()
    .any(|word| lower.contains(word))
}

fn provider_token(text: &str) -> bool {
    ["sk-", "ghp_", "github_pat_", "xoxb-", "akia", "asia"]
        .iter()
        .any(|prefix| {
            text.split_whitespace().any(|word| {
                word.trim_start_matches(|c: char| !c.is_alphanumeric())
                    .starts_with(prefix)
            })
        })
}

pub(crate) struct GateCheck {
    pub(crate) command: Vec<String>,
    pub(crate) started_at: u64,
    pub(crate) finished_at: u64,
    pub(crate) duration_ms: u64,
    pub(crate) stdout: Output,
    stderr: Output,
    redactor: Redactor,
    pub(crate) status: Result<std::process::ExitStatus, crate::supervisor::ExecutionError>,
}

impl GateCheck {
    pub(crate) fn run(
        command: std::process::Command,
        stdout_kind: StdoutKind,
        timeout: std::time::Duration,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Self {
        use std::time::{Instant, SystemTime, UNIX_EPOCH};

        let timestamp = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| {
                    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
                })
        };
        let redactor = Redactor::for_process();
        let argv = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|item| redactor.text(&item.to_string_lossy()))
            .collect();
        let started_at = timestamp();
        let start = Instant::now();
        let report = match stdout_kind {
            StdoutKind::Diagnostic => None,
            StdoutKind::OrcargoReport => Some(ReportBuffer::default()),
        };
        let mut stdout = Output {
            report,
            ..Output::default()
        };
        let mut stderr = Output::default();
        let mut status = crate::supervisor::capture_gate(
            command,
            timeout,
            cancel,
            &redactor,
            &mut stdout,
            &mut stderr,
        );
        if status.is_ok() && stdout.exceeds_limit() {
            status = Err(crate::supervisor::ExecutionError::OutputLimit);
        }
        Self {
            command: argv,
            started_at,
            finished_at: timestamp(),
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            stdout,
            stderr,
            redactor,
            status,
        }
    }

    pub(crate) fn diagnostics(&mut self) -> (String, bool) {
        let (stdout, stdout_truncated) = std::mem::take(&mut self.stdout).excerpt(&self.redactor);
        let (stderr, stderr_truncated) = std::mem::take(&mut self.stderr).excerpt(&self.redactor);
        (
            format!("[stdout]\n{stdout}\n[stderr]\n{stderr}"),
            stdout_truncated || stderr_truncated,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{EDGE, Output, ReadState, Redactor};

    #[test]
    fn retains_the_failure_tail_after_an_overlong_line() -> std::io::Result<()> {
        let redactor = Redactor { values: Vec::new() };
        let mut output = Output::default();
        let long_line = "x".repeat(EDGE + 1024);
        let fixture = format!(
            "first line\n{long_line}\n-----BEGIN PRIVATE KEY-----\nfixture-key-value\n-----END PRIVATE KEY-----\nfailed_test_name\n"
        );
        let mut input = fixture.as_bytes();
        while !matches!(output.read(&mut input, &redactor)?, ReadState::End) {}
        let (log, truncated) = output.excerpt(&redactor);
        assert!(truncated);
        assert!(log.contains("first line"));
        assert!(log.contains("failed_test_name"));
        assert!(!log.contains("fixture-key-value"));
        Ok(())
    }
    #[test]
    fn diagnostic_output_retains_only_bounded_excerpts() -> std::io::Result<()> {
        let redactor = Redactor { values: Vec::new() };
        let mut output = Output::default();
        let line = "fixture message with regular output\n";
        let fixture = line.repeat(5 * 1024 * 1024 / line.len());
        let mut input = fixture.as_bytes();
        while !matches!(output.read(&mut input, &redactor)?, ReadState::End) {
            assert!(output.report.is_none());
            assert!(output.log.head.len() <= EDGE);
            assert!(output.log.tail_bytes <= EDGE);
            assert!(output.pending.len() <= EDGE);
        }
        assert!(output.excerpt(&redactor).1);
        Ok(())
    }

    #[test]
    fn oversized_structured_report_is_unavailable() {
        use super::{GateCheck, StdoutKind};
        use crate::supervisor::ExecutionError;
        use std::process::Command;
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;

        let mut command = Command::new("/bin/sh");
        command.args([
            "-c", "printf '{\"format\":1,\"outcome\":\"ok\"}'; head -c 5242880 /dev/zero | tr '\\000' ' '",
        ]);
        let check = GateCheck::run(
            command,
            StdoutKind::OrcargoReport,
            Duration::from_secs(10),
            &AtomicBool::new(false),
        );
        assert!(matches!(check.status, Err(ExecutionError::OutputLimit)));
    }
}
