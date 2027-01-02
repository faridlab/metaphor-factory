//! Bounded diagnostics for gates. Raw bytes are held in memory only.

use crate::secret_scan::{ScanError, Scanner};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::process::Command;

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
pub(crate) struct Output<'a> {
    scan: Option<(Scanner<'a>, &'static str)>,
    finding: Option<ScanError>,
    lines: usize,
    report: Option<ReportBuffer>,
    log: Excerpt,
    pending: Vec<u8>,
    overlong: bool,
    state: RedactionState,
}

impl Output<'_> {
    pub(crate) fn private() -> Self {
        Self {
            report: Some(ReportBuffer::default()),
            ..Self::default()
        }
    }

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
                    // Private streams never enter the diagnostic excerpt or scanner.
                    if self.scan.is_none() {
                        return Ok(ReadState::Progress);
                    }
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
        let scanned = if self.overlong { self.pending.len() } else { 0 };
        self.pending.extend_from_slice(part);
        if self.overlong || self.pending.len() > EDGE {
            self.overlong = true;
            self.state.keys.scan(&self.pending, scanned);
            // Retain enough bytes to recognize a marker split between reads.
            let discard = self.pending.len().saturating_sub(KEY_SUFFIX.len() - 1);
            self.pending.drain(..discard);
        }
    }

    fn append_line(&mut self, redactor: &Redactor) {
        self.lines += 1;
        if self.overlong {
            self.log.push("[overlong line omitted]\n".to_owned());
            self.log.truncated = true;
            self.state.keys.begin = None;
        } else {
            let line = String::from_utf8_lossy(&self.pending);
            if let Some((scanner, file)) = self.scan
                && self.finding.is_none()
            {
                self.finding = scanner.line(file, self.lines, &line).err();
            }
            self.log.push(redactor.line(&line, &mut self.state));
        }
        self.overlong = false;
        self.pending.clear();
    }

    pub(crate) fn complete(&self) -> &[u8] {
        self.report
            .as_ref()
            .map_or(&[], |report| report.bytes.as_slice())
    }

    pub(crate) fn exceeds_limit(&self) -> bool {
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

const KEY_SUFFIX: &[u8] = b"PRIVATE KEY-----";

#[derive(Default)]
struct KeyBlock {
    inside: bool,
    begin: Option<bool>,
}

impl KeyBlock {
    // Check markers in order, including a complete block on one line.
    fn scan(&mut self, bytes: &[u8], scanned: usize) -> bool {
        let mut mask = self.inside;
        for (index, byte) in bytes.iter().enumerate().skip(scanned) {
            if !matches!(byte, b' ' | b'-') {
                continue;
            }
            let prefix = &bytes[..=index];
            let ends = |marker: &[u8]| {
                prefix[prefix.len().saturating_sub(marker.len())..].eq_ignore_ascii_case(marker)
            };
            if ends(b"-----BEGIN ") {
                self.begin = Some(true);
            } else if ends(b"-----END ") {
                self.begin = Some(false);
            } else if prefix.ends_with(b"-----")
                && let Some(begin) = self.begin.take()
                && ends(KEY_SUFFIX)
            {
                self.inside = begin;
                mask = true;
            }
        }
        mask
    }
}

#[derive(Default)]
struct RedactionState {
    keys: KeyBlock,
    value: Option<Value>,
    folded: bool,
}

pub(crate) struct Redactor {
    values: Vec<String>,
}

impl Redactor {
    pub(crate) fn for_process() -> Self {
        Self {
            values: Self::process_values(&[]).collect(),
        }
    }

    fn process_values(except: &[String]) -> impl Iterator<Item = String> + '_ {
        std::env::vars_os()
            .filter(move |(name, _)| {
                let name = name.to_string_lossy();
                sensitive(&name) && !except.iter().any(|key| key == name.as_ref())
            })
            .filter_map(|(_, value)| value.into_string().ok())
            .flat_map(|value| value.lines().map(str::to_owned).collect::<Vec<_>>())
            .filter(|value| !value.is_empty())
    }

    fn for_gate(command: &Command, allow_sensitive: &[String]) -> Self {
        if allow_sensitive.is_empty() {
            return Self::for_process();
        }
        let mut values: Vec<_> = command
            .get_envs()
            .filter(|(name, _)| {
                name.to_str()
                    .is_some_and(|key| allow_sensitive.iter().any(|item| item == key))
            })
            .filter_map(|(_, value)| value)
            // Output is retained line by line, including for a value that spans lines.
            .flat_map(|value| {
                value
                    .to_string_lossy()
                    .lines()
                    .filter(|line| line.len() >= 8)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .chain(Self::process_values(allow_sensitive))
            .collect();
        values.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
        Self { values }
    }

    pub(crate) fn command(&self, command: &std::process::Command) -> Vec<String> {
        let mut args = vec![self.text(&command.get_program().to_string_lossy())];
        let mut hide_next = false;
        for item in command.get_args() {
            let arg = item.to_string_lossy();
            let hide = hide_next;
            hide_next = arg.starts_with('-') && !arg.contains('=') && sensitive(&arg);
            // One argument can contain arbitrary spaces, newlines or a shell script.
            args.push(if hide || sensitive(&arg) {
                "[redacted]".to_owned()
            } else {
                self.text(&arg)
            });
        }
        args
    }

    pub(crate) fn contains_value(&self, text: &str) -> bool {
        self.values
            .iter()
            .any(|value| text.contains(value.as_str()))
    }

    pub(crate) fn text(&self, input: &str) -> String {
        let mut state = RedactionState::default();
        input
            .split_inclusive('\n')
            .map(|line| self.line(line, &mut state))
            .collect()
    }

    fn line(&self, input: &str, state: &mut RedactionState) -> String {
        let key = state.keys.scan(input.as_bytes(), 0);
        state.keys.begin = None;
        // Hide known values first. Masking a field could leave only a part of one to match.
        let mut known = input.trim_end_matches('\n').to_owned();
        for value in &self.values {
            known = known.replace(value, "[redacted]");
        }
        let body = mask_url_user_info(&known);
        let lower = body.to_ascii_lowercase();
        let mut line = if state.value.is_some() || sensitive(&lower) || state.folded {
            mask_fields(&body, state)
        } else {
            body.into_owned()
        };
        if key || provider_token(&lower) || lower.contains("bearer ") {
            "[redacted]".clone_into(&mut line);
        }
        if input.ends_with('\n') {
            line.push('\n');
        }
        line
    }
}

fn mask_url_user_info(text: &str) -> Cow<'_, str> {
    let mut output = String::new();
    let mut copied = 0;
    for (index, _) in text.match_indices("://") {
        let scheme = text[..index]
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '.'))
            .next()
            .unwrap_or_default();
        if !scheme.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        let start = index + 3;
        let authority = text[start..]
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"'))
            .next()
            .unwrap_or_default();
        if let Some(at) = authority.rfind('@') {
            output.push_str(&text[copied..start]);
            output.push_str("[redacted]");
            copied = start + at;
        }
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    output.push_str(&text[copied..]);
    Cow::Owned(output)
}

fn name_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '-')
}

fn file_extension(rest: &str) -> bool {
    let Some(extension) = rest.strip_prefix('.') else {
        return false;
    };
    // A dotted field such as secret.value=... still carries a value.
    let suffix = extension
        .trim_start_matches(|ch| name_char(ch) || ch == '.')
        .trim_start();
    extension.starts_with(char::is_alphanumeric)
        && !suffix.starts_with('=')
        && suffix
            .strip_prefix(':')
            .is_none_or(|location| location.starts_with(|ch: char| ch.is_ascii_digit()))
}

fn starts_duration(text: &str) -> bool {
    let duration = if let Some(rest) = text.strip_prefix('(') {
        let Some((time, _)) = rest.split_once(')') else {
            return false;
        };
        time
    } else {
        text.split_whitespace().next().unwrap_or_default()
    };
    ["ms", "s", "µs", "us", "ns"].iter().any(|unit| {
        duration.strip_suffix(unit).is_some_and(|number| {
            number.starts_with(|c: char| c.is_ascii_digit())
                && number.trim_end().parse::<f64>().is_ok()
        })
    })
}

#[derive(Clone, Copy)]
enum ValueKind {
    Assignment,
    Field,
    Word,
}

// Return the text starting at the value. Leave qualified test names alone.
fn next_value(mut text: &str) -> Option<(&str, ValueKind)> {
    while let Some(start) = text.find(name_char) {
        let word = &text[start..];
        let end = word.find(|ch| !name_char(ch)).unwrap_or(word.len());
        let (name, rest) = word.split_at(end);
        if !sensitive(name) || rest.starts_with("::") {
            text = rest;
            continue;
        }
        let tail = rest.strip_prefix(['\'', '"']).unwrap_or(rest).trim_start();
        if let Some(value) = tail.strip_prefix(['=', ':']) {
            let kind =
                if tail.starts_with('=') && !name.to_ascii_lowercase().contains("authorization") {
                    ValueKind::Assignment
                } else {
                    ValueKind::Field
                };
            return Some((value.trim_start(), kind));
        }
        // A quoted field name can include dots or spaces.
        if text[..start].ends_with('"')
            && let Some((_, suffix)) = rest.split_once('"')
            && let Some(value) = suffix.trim_start().strip_prefix(':')
        {
            return Some((value.trim_start(), ValueKind::Field));
        }
        // The sensitive word may itself be part of another field's value.
        let prefix = text[..start].trim_end_matches(['\'', '"']).trim_end();
        if prefix.ends_with('=') || prefix.ends_with("\":") {
            return Some((text[prefix.len()..].trim_start(), ValueKind::Field));
        }
        text = rest;
        if name.starts_with('-') {
            return Some((rest.trim_start(), ValueKind::Field));
        }
        if tail.is_empty()
            || tail.starts_with("...")
            || tail.starts_with("panicked at ")
            || rest.starts_with(", ")
            || file_extension(rest)
            || starts_duration(tail)
        {
            continue;
        }
        if rest.starts_with(char::is_whitespace) {
            // Let a following field or option consume its own value.
            let end = tail.find(|ch| !name_char(ch)).unwrap_or(tail.len());
            let (next, suffix) = tail.split_at(end);
            if sensitive(next)
                && (next.starts_with('-') || suffix.trim_start().starts_with(['=', ':']))
            {
                continue;
            }
            return Some((tail, ValueKind::Word));
        }
        return Some((rest, ValueKind::Field));
    }
    None
}

fn mask_fields(mut text: &str, state: &mut RedactionState) -> String {
    let mut output = String::new();
    // An indented line can continue a header or a block value.
    let folded = state.folded && text.starts_with([' ', '\t']);
    state.folded = false;
    loop {
        let mut kind = ValueKind::Field;
        if state.value.is_none() {
            let Some((value, form)) = next_value(text) else {
                output.push_str(text);
                break;
            };
            let prefix = &text[..text.len() - value.len()];
            kind = form;
            output.push_str(prefix);
            text = value;
        }
        state.folded |= !matches!(kind, ValueKind::Word);
        output.push_str("[redacted]");
        let Some(end) = state.value.get_or_insert_default().end(text, kind) else {
            break;
        };
        state.value = None;
        text = &text[end..];
    }
    if folded {
        state.folded = true;
        return "[redacted]".to_owned();
    }
    output
}

// A quoted string or a JSON container can span several lines of output.
#[derive(Default)]
struct Value {
    quote: Option<char>,
    depth: usize,
}

impl Value {
    fn end(&mut self, text: &str, kind: ValueKind) -> Option<usize> {
        if self.quote.is_none() && self.depth == 0 {
            let start = text.trim_start();
            if start.is_empty() {
                return None;
            }
            if !start.starts_with(['"', '\'', '[', '{']) {
                if matches!(kind, ValueKind::Word)
                    && let Some(end) = text.find(char::is_whitespace)
                {
                    return Some(end);
                }
                // Spaces may be part of a credential. Only resume at another
                // assignment, never inside a header or a padded token.
                if matches!(kind, ValueKind::Assignment)
                    && let Some(end) = start.find(char::is_whitespace)
                {
                    let next = start[end..].trim_start();
                    if let Some((name, value)) = next.split_once('=')
                        && !name.is_empty()
                        && name.chars().all(name_char)
                        && !value.is_empty()
                        && !value.starts_with('=')
                        && !start[..end].ends_with('\\')
                    {
                        return Some(text.len() - start.len() + end);
                    }
                }
                return (!start.trim_end().ends_with('\\')).then_some(text.len());
            }
        }
        let mut chars = text.char_indices();
        while let Some((index, ch)) = chars.next() {
            if let Some(quote) = self.quote {
                if ch == '\\' {
                    chars.next();
                } else if ch == quote {
                    self.quote = None;
                }
            } else {
                match ch {
                    '"' | '\'' => self.quote = Some(ch),
                    '[' | '{' => self.depth += 1,
                    ']' | '}' => self.depth -= 1,
                    _ => continue,
                }
            }
            if self.quote.is_none() && self.depth == 0 {
                let end = index + ch.len_utf8();
                let rest = &text[end..];
                return Some(
                    if rest.starts_with(char::is_whitespace) || rest.starts_with([',', '}', ']']) {
                        end
                    } else {
                        text.len()
                    },
                );
            }
        }
        None
    }
}

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase().replace('-', "_");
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

pub(crate) fn provider_prefix(word: &str) -> Option<&'static str> {
    ["sk-", "ghp_", "github_pat_", "xoxb-", "akia", "asia"]
        .into_iter()
        .find(|prefix| word.starts_with(*prefix))
}

fn provider_token(text: &str) -> bool {
    text.split(|ch| !name_char(ch)).any(|word| {
        let word = word.trim_start_matches(['-', '_']);
        provider_prefix(word).is_some() || crate::secret_scan::product_token(word)
    })
}

pub(crate) struct GateCheck<'a> {
    pub(crate) command: Vec<String>,
    pub(crate) started_at: u64,
    pub(crate) finished_at: u64,
    pub(crate) duration_ms: u64,
    pub(crate) stdout: Output<'a>,
    stderr: Output<'a>,
    redactor: Redactor,
    pub(crate) status: Result<std::process::ExitStatus, crate::supervisor::ExecutionError>,
}

impl<'a> GateCheck<'a> {
    pub(crate) fn run(
        command: Command,
        stdout_kind: StdoutKind,
        timeout: std::time::Duration,
        cancel: &std::sync::atomic::AtomicBool,
        scanner: Scanner<'a>,
    ) -> Self {
        Self::run_with_sensitive(command, stdout_kind, timeout, cancel, scanner, &[])
    }

    pub(crate) fn run_with_sensitive(
        command: Command,
        stdout_kind: StdoutKind,
        timeout: std::time::Duration,
        cancel: &std::sync::atomic::AtomicBool,
        scanner: Scanner<'a>,
        allow_sensitive: &[String],
    ) -> Self {
        use std::time::{Instant, SystemTime, UNIX_EPOCH};

        let timestamp = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| {
                    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
                })
        };
        let redactor = Redactor::for_gate(&command, allow_sensitive);
        let argv = redactor.command(&command);
        let started_at = timestamp();
        let start = Instant::now();
        let report = match stdout_kind {
            StdoutKind::Diagnostic => None,
            StdoutKind::OrcargoReport => Some(ReportBuffer::default()),
        };
        let mut stdout = Output {
            scan: Some((scanner, "stdout")),
            report,
            ..Output::default()
        };
        let mut stderr = Output {
            scan: Some((scanner, "stderr")),
            ..Output::default()
        };
        let status = crate::supervisor::capture_gate(
            crate::provider::Invocation {
                command,
                stdin: Vec::new(),
            },
            timeout,
            cancel,
            &redactor,
            &mut stdout,
            &mut stderr,
        );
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

    pub(crate) fn diagnostics(&mut self) -> Result<(String, bool), ScanError> {
        for output in [&mut self.stdout, &mut self.stderr] {
            if !output.pending.is_empty() || output.overlong {
                output.append_line(&self.redactor);
            }
            if let Some(error) = output.finding.take() {
                return Err(error);
            }
        }
        let report_cut = self.stdout.exceeds_limit();
        let (stdout, stdout_truncated) = std::mem::take(&mut self.stdout).excerpt(&self.redactor);
        let (stderr, stderr_truncated) = std::mem::take(&mut self.stderr).excerpt(&self.redactor);
        Ok((
            format!("[stdout]\n{stdout}\n[stderr]\n{stderr}"),
            report_cut || stdout_truncated || stderr_truncated,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::{EDGE, Output, ReadState, Redactor};

    #[test]
    fn gate_masks_only_value_lines_at_least_eight_bytes_long() {
        let mut command = Command::new("fixture");
        command.env("FIXTURE_TOKEN", "orchards\r\nsprouts\néééé\n");
        let redactor = Redactor::for_gate(&command, &["FIXTURE_TOKEN".to_owned()]);
        assert_eq!(
            redactor.text("orchards\nsprouts\néééé\n"),
            "[redacted]\nsprouts\n[redacted]\n"
        );
    }

    #[test]
    fn preserves_failure_names_locations_and_timings() {
        let redactor = Redactor { values: Vec::new() };
        for failure in [
            "test auth::rejects_expired_token ... FAILED\nthread 'auth::rejects_expired_token' panicked at src/token.rs:42:5",
            " FAIL  tests/password.test.ts > rejects expired token 12ms\n  ❯ tests/password.test.ts:28:7",
            "1) Tests\\AuthTest::testRejectsInvalidPassword\nFailed asserting that false is true.\n/app/tests/PasswordTest.php:37",
            "  1) [chromium] › tests/secret.spec.ts:18:3 › rejects missing secret (3 ms)",
            "  × rejects old password 0.02s at tests/password.test.ts:12:9",
            "expected struct Token, found String",
            "@app/web:test: FAIL src/login.test.ts",
            "vitest@3.0.0: failed",
            "@scope/pkg: build failed",
        ] {
            assert_eq!(redactor.text(failure), failure);
        }
    }

    #[test]
    fn masks_url_user_info_without_losing_the_host_or_context() {
        let redactor = Redactor { values: Vec::new() };
        assert_eq!(
            redactor.text(
                "failed https://token:canary@host:443/path and git+ssh://user@repo/src retry=2"
            ),
            "failed https://[redacted]@host:443/path and git+ssh://[redacted]@repo/src retry=2",
        );
        assert_eq!(
            redactor.text("GET https://host/@scope/pkg?owner=a@b failed"),
            "GET https://host/@scope/pkg?owner=a@b failed",
        );
        assert_eq!(
            redactor.text("GET https://user:canary@host/path?token=canary"),
            "GET https://[redacted]@host/path?token=[redacted]",
        );
    }

    #[test]
    fn masks_one_word_after_a_bare_name_only() {
        let redactor = Redactor { values: Vec::new() };
        assert_eq!(
            redactor.text("token canary rejected at src/token.rs:42:5"),
            "token [redacted] rejected at src/token.rs:42:5",
        );
        assert_eq!(
            redactor.text("password 12ms-canary failed"),
            "password [redacted] failed",
        );
        for line in [
            "password=12ms canary",
            "token: 0.02s canary",
            "--secret first canary",
            "password 'first canary' failed",
            "password 12ms TOKEN=canary",
            "token --password canary",
            "token PASSWORD: canary",
            "token SECRET=\"first canary\"",
            "secret.value=canary",
            r#"{"secret.value": "canary"}"#,
            r#"{"secret phrase": "canary"}"#,
            "https://user:it's-canary@host/path",
        ] {
            assert!(!redactor.text(line).contains("canary"), "{line}");
        }
    }

    #[test]
    fn keeps_test_names_and_context_around_masked_fields() {
        let redactor = Redactor { values: Vec::new() };
        for line in [
            "test rejects_expired_token ... FAILED\n",
            "test auth::password_reset::rejects_bad_secret ... FAILED",
            "thread 'tests::validates_credentials' panicked at src/lib.rs:42",
        ] {
            assert_eq!(redactor.text(line), line);
        }
        for line in [
            "failed TOKEN=canary retry=2",
            "failed PaSsWoRd : 'two canary words' retry=2",
            r#"failed {"password": "escaped \"canary\"", "retry": 2}"#,
            "failed --password=canary --retry=2",
            "failed --Api-Key 'a canary' --retry=2",
            "failed SECRET=canary TOKEN=canary retry=2",
        ] {
            let log = redactor.text(line);
            assert!(log.contains("failed") && log.contains("retry"), "{log}");
            assert!(
                log.contains("[redacted]") && !log.contains("canary"),
                "{log}"
            );
        }
    }

    #[test]
    fn masks_credentials_even_in_ambiguous_diagnostics() {
        let redactor = Redactor {
            values: vec!["env-canary".to_owned()],
        };
        for line in [
            "PASSWORD=first canary last",
            "PASSWORD=\"first\"canary",
            "value=canary-secret",
            r#"{"field":"canary-token"}"#,
            "password canary",
            "API_KEY canary",
            "client_secret canary",
            "X-Api-Key: canary",
            "Authorization: Bearer canary",
            "proxy-authorization: Basic canary==",
            "Authorization: Digest username=\"canary\", response=\"canary\"",
            "AUTHORIZATION=Digest username=\"canary\", response=\"canary\"",
            "Authorization: Bearer\n  canary",
            "TOKEN=Bearer canary==",
            "curl -H 'Authorization: Bearer canary' url",
            "https://token:canary@host/path",
            "https://user:canary@host/path?token=other",
            "DATABASE_URL=postgres://user:canary@host/db",
            "GET /?access_token=canary&limit=5",
            r#"{"client_secret":{"value":"canary"}}"#,
            r#"{"secret":["canary", "more-canary"]}"#,
            "echo 'TOKEN=canary' >&2",
            "test rejects_token ... FAILED ghp_canary",
            "test rejects_token ... FAILED id=ghp_canary",
            "test rejects_token ... FAILED env-canary",
            "ToKeN=\"first\ncanary\nlast\"",
            "ToKeN=first\\\ncanary",
            "{\"password\": [\n  \"canary\",\n  {\"part\": \"canary\"}\n]}",
            "password:\n  canary",
            "--password canary",
        ] {
            let log = redactor.text(line);
            assert!(!log.contains("canary"), "{log}");
        }
    }

    #[test]
    fn hides_a_known_value_that_contains_a_sensitive_word() {
        let redactor = Redactor {
            values: vec!["canary token phrase canary".to_owned()],
        };
        let log = redactor.text("login failed: canary token phrase canary (retry 2)");
        assert_eq!(log, "login failed: [redacted] (retry 2)");
    }

    #[test]
    fn masks_whole_argument_values_in_receipts() {
        let redactor = Redactor { values: Vec::new() };
        let mut command = std::process::Command::new("runner");
        command.args([
            "--PaSsWoRd",
            "first canary\nsecond canary",
            "--token=first canary",
            "--api-key",
            "-canary",
            "--verbose",
        ]);
        let args = redactor.command(&command);
        assert_eq!(args.len(), 7);
        assert_eq!(args.first().map(String::as_str), Some("runner"));
        assert_eq!(args.last().map(String::as_str), Some("--verbose"));
        assert!(!args.join(" ").contains("canary"));
    }

    #[test]
    fn tracks_private_keys_and_quoted_values_across_reads() -> std::io::Result<()> {
        let redactor = Redactor { values: Vec::new() };
        let padding = "x".repeat(EDGE + 8192 - 8);
        for fixture in [
            format!("{padding}-----BEGIN CERTIFICATE-----\n"),
            format!("{padding}-----BEGIN RSA PRIVATE KEY----- -----END RSA PRIVATE KEY-----\n"),
            format!(
                "{padding}-----BEGIN EC PRIVATE KEY-----\ncanary\n{padding}-----END EC PRIVATE KEY-----\n"
            ),
            "secret='start\ncanary\nend'\n".to_owned(),
        ] {
            let mut output = Output::default();
            let fixture = format!("{fixture}test rejects_token ... FAILED\n");
            let mut input = fixture.as_bytes();
            while !matches!(output.read(&mut input, &redactor)?, ReadState::End) {}
            let (log, _) = output.excerpt(&redactor);
            assert!(!log.contains("canary"), "{log}");
            assert!(log.contains("test rejects_token ... FAILED"), "{log}");
        }
        Ok(())
    }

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
            super::Scanner::default(),
        );
        assert!(matches!(check.status, Err(ExecutionError::OutputLimit)));
    }
}
