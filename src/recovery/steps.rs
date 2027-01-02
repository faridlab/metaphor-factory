//! Choose from evidence only. A missing rollback proof never selects restart.
use super::Step;

#[derive(Clone, Copy)]
pub(crate) struct Change<'a> {
    pub start_ms: u64,
    pub end_ms: u64,
    pub configuration: &'a str,
    pub version: &'a str,
    pub previous: &'a str,
    pub base: &'a str,
    pub migrations: Option<&'a str>,
    pub verified: bool,
    pub last: bool,
}

pub(crate) struct Facts<'a> {
    pub incident: u64,
    pub window: u64,
    pub version: &'a str,
    pub configuration: &'a str,
    pub recent: bool,
    pub pending: bool,
    pub restart: Option<&'a [String]>,
    pub check: bool,
    pub change: Option<Change<'a>>,
}

pub(crate) fn choose(f: &Facts<'_>) -> Result<Step, &'static str> {
    if let Some(d) = f.change {
        let at = f.incident.saturating_mul(1000);
        if at <= d.start_ms {
            return Err("changed-outside");
        }
        if at <= d.end_ms.saturating_add(f.window * 1000) {
            if !d.last {
                return Err("changed-outside");
            }
            if d.configuration != f.configuration {
                return Err("configuration-changed");
            }
            if d.version != f.version {
                return Err("version-changed");
            }
            if !d.verified {
                return Err("previous-unverified");
            }
            if d.previous != d.base {
                return Err("migration-unknown");
            }
            return match d.migrations {
                Some("unchanged") => Ok(Step::Rollback),
                Some("changed") => Err("migration"),
                _ => Err("migration-unknown"),
            };
        }
    }
    if f.recent {
        return Err("changed-outside");
    }
    if f.pending || f.restart.is_none() || !f.check {
        return Err("unclear-cause");
    }
    Ok(Step::Restart)
}
