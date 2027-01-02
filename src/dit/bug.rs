use std::cell::OnceCell;
use std::sync::{Arc, atomic::AtomicBool};

use super::{DitError, Search, Store, Tracker, proposal_handle};
use crate::secret_scan::Scanner;

// Only the dedicated watcher thread opts in. A stuck tracker must not prevent
// the next incident's evidence from ever being collected.
thread_local! {
    static CANCEL:OnceCell<Arc<AtomicBool>>=const{OnceCell::new()};
}

pub(super) fn bounded() -> bool {
    CANCEL.with(|slot| slot.get().is_some())
}

pub(super) fn capture(
    child: std::process::Command,
    command: &'static str,
) -> Result<Vec<u8>, DitError> {
    CANCEL.with(|slot| {
        let out = crate::supervisor::capture(
            child,
            std::time::Duration::from_secs(30),
            slot.get().ok_or(DitError::Checkout)?,
        )
        .map_err(|_| std::io::Error::other("tracker unavailable"))?;
        if !out.status.success() {
            return Err(DitError::Failed {
                command,
                status: out.status,
            });
        }
        Ok(out.stdout)
    })
}

impl Tracker<'_> {
    pub(crate) fn bound_worker(cancel: &Arc<AtomicBool>) {
        CANCEL.with(|slot| {
            slot.get_or_init(|| Arc::clone(cancel));
        });
    }

    // The caller holds the workspace mutation lock through identity verification.
    pub(crate) fn backlog_bug(
        &self,
        store: &Store,
        marker: &str,
        title: &str,
        body: &str,
        urgent: bool,
    ) -> anyhow::Result<String> {
        let hits = self.search_issues(marker)?;
        anyhow::ensure!(hits.len() <= 1, "ambiguous bug marker");
        if let Some((handle, _)) = hits.into_iter().next() {
            return Ok(handle);
        }
        store.check_schedule()?;
        let scanner = Scanner::default();
        scanner.check("bug title", title)?;
        scanner.check("bug body", body)?;
        let mut args = vec!["new", "--kind", "bug", "--status", "backlog"];
        if urgent {
            args.extend(["-P", "p0"]);
        }
        args.extend(["--body", body, title]);
        let output = self.invoke(None, "issue", &args)?;
        store.created_issue(crate::limits::clock(&store.connection)?)?;
        Ok(proposal_handle(std::str::from_utf8(&output)?)?)
    }
}
