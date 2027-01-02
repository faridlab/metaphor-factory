//! Human-readable DIT messages. Keep the marker on a line by itself.
use std::fmt::Write as _;

use anyhow::{Context, Result};
use rusqlite::Connection;

use super::{Job, excerpts};

pub(super) fn utc(db: &Connection, seconds: i64) -> rusqlite::Result<String> {
    db.query_row(
        "SELECT datetime(?1,'unixepoch') || ' UTC'",
        [seconds],
        |r| r.get(0),
    )
}

pub(super) fn signals(
    db: &Connection,
    details: &super::super::state::Incident,
    body: &mut String,
) -> Result<()> {
    for (name, signal) in &details.signals {
        let latest = if let Some(peak) = signal.peak {
            format!(
                "rate {} (limit {}), peak {peak}",
                signal.value["rate"], signal.value["maximum"]
            )
        } else if let Some(code) = signal.value["exit"].as_i64() {
            format!("exit {code}")
        } else {
            "alert active".into()
        };
        writeln!(
            body,
            "Signal  {name}, first {}, last {}, count {}, latest {latest}",
            utc(db, signal.first)?,
            utc(db, signal.last)?,
            signal.count
        )?;
    }
    Ok(())
}

impl Job {
    pub(super) fn body(&self, db: &Connection) -> Result<String> {
        let mut body = format!(
            "{}\n\nFactory measurements for {}\nStarted  {}\nOpened  {}\n",
            self.marker,
            self.target,
            utc(db, self.details.started_at)?,
            utc(db, self.details.opened_at)?
        );
        signals(db, &self.details, &mut body)?;
        let receipt = &self.deployment;
        if let Some(summary) = receipt.as_str() {
            writeln!(body, "Last Factory deployment  {summary}")?;
        } else {
            writeln!(
                body,
                "Last Factory deployment  {} to {}, {}, started {}",
                receipt["before"]
                    .as_str()
                    .context("missing previous version")?,
                receipt["after"].as_str().context("missing release")?,
                receipt["state"]
                    .as_str()
                    .context("missing deployment state")?,
                utc(
                    db,
                    receipt["started_ms"]
                        .as_i64()
                        .context("missing deployment time")?
                        / 1000
                )?
            )?;
        }
        for (name, text) in excerpts(db, self.id)? {
            writeln!(
                body,
                "Evidence {name}  {} bytes  SHA-256 {}",
                text.len(),
                crate::prompts::digest(text.as_bytes())
            )?;
        }
        Ok(body)
    }

    pub(super) fn closure(&self, db: &Connection, at: i64) -> Result<String> {
        let recovery = if let Some(reason) = &self.reason {
            format!("Reason  {reason}")
        } else {
            format!(
                "Recovered  {}",
                utc(
                    db,
                    self.details.recovered_at.context("missing recovery time")?
                )?
            )
        };
        Ok(format!(
            "{recovery}\nReturns  {}\nClosed  {}",
            self.details.returns,
            utc(db, at)?
        ))
    }
}
