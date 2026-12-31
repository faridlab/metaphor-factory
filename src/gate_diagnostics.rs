//! Bounded diagnostics for gates. Raw bytes are held in memory only.

use std::collections::VecDeque;
use std::io::{self, Read};

const LIMIT: usize = 1024 * 1024;
const EDGE: usize = 24 * 1024;

pub(crate) enum ReadState {
    End,
    Progress,
    Pending,
}

#[derive(Default)]
pub(crate) struct Output {
    bytes: Vec<u8>,
    overflow: bool,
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
                let room = LIMIT.saturating_sub(self.bytes.len());
                let (head, rest) = bytes.split_at(room.min(bytes.len()));
                self.bytes.extend_from_slice(head);
                self.overflow |= !rest.is_empty();
                for part in bytes.split_inclusive(|byte| *byte == b'\n') {
                    if self.pending.len() + part.len() > EDGE {
                        self.overlong = true;
                    } else if !self.overlong {
                        self.pending.extend_from_slice(part);
                    }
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

    fn append_line(&mut self, redactor: &Redactor) {
        if self.overlong {
            self.log.push("[overlong line omitted]\n".to_owned());
            self.log.truncated = true;
            // An omitted line might have started a private-key block.
            self.inside_key = true;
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
        &self.bytes
    }

    pub(crate) fn exceeds_limit(&self) -> bool {
        self.overflow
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
        let mut stdout = Output::default();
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
