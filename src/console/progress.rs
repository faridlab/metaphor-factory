//! Display committed steps without making the runner depend on its observer.
use std::collections::BTreeSet;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use metaphor_factory::{
    audit::{AttemptAudit, AuditEvent},
    presence::Settings,
    run::{RunId, RunStatus},
    store::Store,
};

use super::{Config, printable, show_usage};

const POLL: Duration = Duration::from_millis(200);

pub(crate) struct Monitor {
    stop: Sender<()>,
    drained: Receiver<()>,
}

impl Monitor {
    pub(crate) fn start(store: &Store, config: &Config, id: RunId, console: bool) -> Option<Self> {
        let after = console.then_some(0);
        let mut view = View::new(store, id, after).ok();
        let path = config.database_path();
        let approval = config.approval.clone();
        let limits = store.limit_settings();
        // A stalled observer must not hold the process-wide stderr lock.
        let mut output = std::fs::File::from(io::stderr().as_fd().try_clone_to_owned().ok()?);
        let (stop, done) = mpsc::channel();
        let (finished, drained) = mpsc::channel();
        thread::Builder::new()
            .spawn(move || {
                let mut reader = None;
                let mut ending = false;
                let mut retries = 0;
                loop {
                    if reader.is_none() {
                        reader = Store::open_for_read(&path)
                            .ok()
                            .map(|db| db.with_limit_settings(limits.clone()));
                    }
                    if view.is_none()
                        && let Some(db) = &reader
                    {
                        view = View::new(db, id, after).ok();
                    }
                    if let (Some(db), Some(view)) = (&reader, &mut view) {
                        let mut lines = Vec::new();
                        match view.page(db, approval.as_ref(), &mut lines) {
                            Ok(page) => {
                                let _ = output.write_all(&lines);
                                if matches!(page, Page::More) {
                                    continue;
                                }
                                if ending {
                                    break;
                                }
                            }
                            Err(_) => reader = None,
                        }
                    }
                    if ending {
                        retries += 1;
                        if retries > 5 {
                            break;
                        }
                        thread::sleep(Duration::from_millis(25));
                    } else {
                        ending = !matches!(done.recv_timeout(POLL), Err(RecvTimeoutError::Timeout));
                    }
                }
                let _ = finished.send(());
            })
            .ok()?;
        Some(Self { stop, drained })
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        // A full stderr pipe or a busy database must never hold the worker open.
        let _ = self.drained.recv_timeout(Duration::from_millis(500));
    }
}

pub(super) fn follow(
    config: &Config,
    id: RunId,
    after: i64,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let store = config.configure_limits(Store::open_for_read(&config.database_path())?);
    let mut view = View::new(&store, id, Some(after))?;
    loop {
        match view.page(&store, config.approval.as_ref(), out)? {
            Page::More => (),
            Page::Active => thread::sleep(POLL),
            Page::Done => return Ok(()),
        }
    }
}

enum Page {
    More,
    Active,
    Done,
}

struct View {
    id: RunId,
    console: bool,
    previous: Option<(RunStatus, bool)>,
    after: i64,
    started: i64,
    open: BTreeSet<i64>,
}

impl View {
    fn new(store: &Store, id: RunId, cursor: Option<i64>) -> anyhow::Result<Self> {
        let (after, started, pending) = store.progress_cursor(id, cursor)?;
        Ok(Self {
            id,
            console: cursor.is_some(),
            previous: None,
            after,
            started,
            open: pending.then_some(started).into_iter().collect(),
        })
    }

    fn status(
        &mut self,
        store: &Store,
        approval: Option<&Settings>,
        out: &mut impl Write,
    ) -> anyhow::Result<Page> {
        let audit = store.audit_with_presence(self.id, approval)?;
        let status = audit.run.status;
        let baseline = store.baseline_open(&audit.run)?;
        if self.previous != Some((status, baseline)) {
            let suffix = if baseline { " (baseline)" } else { "" };
            writeln!(
                out,
                "Run {}  {}{suffix}",
                self.id.get(),
                super::status::label(&audit)
            )?;
            if let Some(stop) = audit.stop {
                writeln!(out, "{}", printable(&stop.to_string()))?;
            }
            self.previous = Some((status, baseline));
        }
        Ok(
            if matches!(
                status,
                RunStatus::Registered
                    | RunStatus::Implementing
                    | RunStatus::Checking
                    | RunStatus::Cancelling
                    | RunStatus::Reviewing
            ) {
                Page::Active
            } else {
                Page::Done
            },
        )
    }

    fn page(
        &mut self,
        store: &Store,
        approval: Option<&Settings>,
        out: &mut impl Write,
    ) -> anyhow::Result<Page> {
        let status = if self.console {
            self.status(store, approval, out)?
        } else {
            Page::Active
        };
        let (events, attempts) = store.progress_page(self.id, self.after)?;
        let full = events.len() == 64;
        for event in &events {
            // Workflow events use the preceding attempt's ID, even on resume.
            let step = format_step(event);
            let mut round = None;
            for attempt in attempts.iter().take_while(|a| a.id <= event.attempt) {
                self.attempt(out, attempt, attempt.id < event.attempt || step.is_some())?;
                if attempt.id == event.attempt {
                    round = attempt.round;
                }
            }
            if self.console {
                let summary = if event.name == "slot_cleanup_pending" {
                    ""
                } else {
                    event.summary.as_deref().unwrap_or_default()
                };
                let suffix = step.as_ref().map_or("", |s| s.suffix.as_str());
                writeln!(
                    out,
                    "{}  {}  attempt {}  {}  {}  {}  {}{suffix}",
                    event.id,
                    printable(&event.observed_at),
                    event.attempt,
                    printable(&event.stage),
                    printable(&event.source),
                    printable(&event.name),
                    printable(summary)
                )?;
                if matches!(
                    event.name.as_str(),
                    "provider_completed" | "provider_failed"
                ) && let Some(attempt) = attempts.iter().find(|a| a.id == event.attempt)
                {
                    show_usage(out, attempt)?;
                }
            } else if let Some(step) = step {
                self.line(out, round, &step.text)?;
            }
            self.after = event.id;
        }
        // Even a completely silent provider has an attempt row. Don't jump
        // ahead of earlier gates that might still be on the next page.
        if !full {
            for attempt in &attempts {
                self.attempt(out, attempt, true)?;
            }
        }
        out.flush()?;
        Ok(if full { Page::More } else { status })
    }

    fn attempt(
        &mut self,
        out: &mut impl Write,
        attempt: &AttemptAudit,
        finish: bool,
    ) -> io::Result<()> {
        let role = match attempt.role.as_deref() {
            Some("implement") => "implement",
            Some("review") => "review",
            Some("compatibility") => "compatibility",
            Some("plan") => "plan",
            Some("report") => "report",
            _ => "provider",
        };
        if attempt.id > self.started {
            self.line(out, attempt.round, &format!("{role} attempt started"))?;
            self.started = attempt.id;
            self.open.insert(attempt.id);
        }
        if finish && attempt.finished_at.is_some() && self.open.remove(&attempt.id) {
            let result = match attempt.status.as_str() {
                "completed" => "completed",
                "failed" => "failed",
                "cancelled" => "cancelled",
                "timed_out" => "timed out",
                "interrupted" => "interrupted",
                "not_started" => "not started",
                _ => "finished",
            };
            let elapsed = attempt
                .duration_seconds
                .map_or_else(String::new, |s| format!(" in {s}s"));
            self.line(
                out,
                attempt.round,
                &format!("{role} attempt {result}{elapsed}"),
            )?;
        }
        Ok(())
    }

    fn line(&self, out: &mut impl Write, round: Option<u8>, text: &str) -> io::Result<()> {
        let prefix = round.map_or_else(String::new, |n| format!("round {n}: "));
        writeln!(out, "run {}: {prefix}{text}", self.id.get())
    }
}

struct Step {
    text: String,
    suffix: String,
}

fn seconds(ms: i64) -> String {
    let tenths = ms.saturating_add(50) / 100;
    format!("{}.{}s", tenths / 10, tenths % 10)
}

fn format_step(event: &AuditEvent) -> Option<Step> {
    let mut suffix = String::new();
    let text = match event.name.as_str() {
        "gate_started" | "baseline_started" | "gate_finished" | "baseline_finished" => {
            let kind = if event.stage == "baseline" {
                "baseline gate"
            } else {
                "gate"
            };
            let name = printable(event.summary.as_deref().unwrap_or("unnamed"));
            let name = name.as_str();
            let name = match event.result.as_deref() {
                Some("reused") => name.strip_suffix(" (reused)").unwrap_or(name),
                Some("skipped") => name.strip_suffix(" (skipped)").unwrap_or(name),
                _ => name,
            };
            let action = if event.name.ends_with("_started") {
                "started".to_owned()
            } else if let Some(
                result @ ("passed" | "failed" | "unavailable" | "skipped" | "reused" | "cancelled"
                | "timed out" | "error"),
            ) = event.result.as_deref()
            {
                let elapsed = event
                    .duration_ms
                    .map_or_else(String::new, |ms| format!(" in {}", seconds(ms)));
                let action = format!("{result}{elapsed}");
                suffix = format!("  {action}");
                action
            } else {
                "finished".to_owned()
            };
            format!("{kind} {name} {action}")
        }
        "resource_wait" => format!(
            "waiting: {}",
            printable(event.summary.as_deref().unwrap_or("shared resource"))
        ),
        "resource_acquired" => {
            let elapsed = event
                .duration_ms
                .map_or_else(String::new, |ms| format!(" after {}", seconds(ms)));
            let action = format!("resource wait ended{elapsed}");
            suffix.clone_from(&action);
            action
        }
        "slot_cleanup_pending" => "slot cleanup pending".into(),
        "approval_requested" => "approval requested".into(),
        "review_pass_stored" => "review pass saved".into(),
        "review_pass_reused" => "saved review pass reused".into(),
        "review_pass_discarded" => "saved review pass discarded".into(),
        "review_passes_closed" => "saved review passes closed".into(),
        _ => return None,
    };
    Some(Step { text, suffix })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_filters_labels_and_omits_provider_and_cleanup_details() -> anyhow::Result<()> {
        let mut event = AuditEvent {
            version: 1,
            run: "1".parse()?,
            stage: "implement".into(),
            source: "canary".into(),
            summary: Some("/example/canary".into()),
            id: 1,
            attempt: 1,
            name: String::new(),
            observed_at: String::new(),
            result: None,
            duration_ms: None,
        };
        for name in [
            "provider_completed",
            "editing",
            "reading",
            "mcp_call",
            "error",
            "agent",
        ] {
            event.name = name.into();
            assert!(format_step(&event).is_none());
        }
        for name in ["slot_cleanup_pending", "approval_requested"] {
            event.name = name.into();
            assert!(!format_step(&event).unwrap().text.contains("canary"));
        }
        event.name = "gate_started".into();
        event.summary = Some("unit/integration\\sm\u{202e}oke\u{1b}".into());
        assert_eq!(
            format_step(&event).unwrap().text,
            "gate unit/integration\\smoke started"
        );
        event.name = "resource_wait".into();
        event.summary = Some("build/test pool\u{202e} busy\u{1b}".into());
        assert_eq!(
            format_step(&event).unwrap().text,
            "waiting: build/test pool busy"
        );
        event.summary = None;
        assert_eq!(
            format_step(&event).unwrap().text,
            "waiting: shared resource"
        );
        assert_eq!(seconds(41_200), "41.2s");
        Ok(())
    }
}
