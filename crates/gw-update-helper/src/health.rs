//! Waiting for the component's reports in its spool: `health.json` naming a version and
//! confirmed after a given time, and `restore.json` for a database snapshot.
//!
//! The spool is reopened (with every link and owner check) on each poll, so a spool the
//! service replaced is never read through an old handle. A health wait ends at its deadline;
//! a restore wait has no deadline while the component's process keeps running, because a
//! large PostgreSQL restore can take long.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gw_update::Version;
use gw_update::records::{HealthReport, Record, RestoreReport};
use jiff::Timestamp;

use crate::platform::Platform;
use crate::spool::{SpoolDir, SpoolPolicy};

/// How long to wait and how often to look.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Deadline for a health confirmation.
    pub health_timeout: Duration,
    /// Poll interval.
    pub poll: Duration,
    /// How long the component may stay stopped during a restore before the restore counts
    /// as failed (it may be restarting).
    pub restore_stopped_grace: Duration,
}

impl Timing {
    /// Production timing with `health_timeout`.
    pub fn with_health_timeout(health_timeout: Duration) -> Self {
        Self {
            health_timeout,
            poll: Duration::from_secs(1),
            restore_stopped_grace: Duration::from_secs(60),
        }
    }
}

/// How a wait ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wait<T> {
    /// The report arrived.
    Reported(T),
    /// The health deadline passed.
    TimedOut,
    /// The component stopped during a restore.
    ComponentStopped,
    /// The helper was asked to stop; the attempt stays open for recover mode.
    Cancelled,
}

/// Polls one component's spool.
pub struct Watcher<'a> {
    /// The spool path.
    pub spool: &'a Path,
    /// Its policy.
    pub policy: &'a SpoolPolicy,
    /// Timing.
    pub timing: Timing,
    /// Set when the helper must stop.
    pub cancel: &'a Arc<AtomicBool>,
}

impl Watcher<'_> {
    fn read<R: Record>(&self) -> Option<R> {
        let spool = SpoolDir::open(self.spool, self.policy).ok()?;
        let file = spool.open_untrusted(R::FILE_NAME).ok()??;
        R::from_reader(file).ok()
    }

    fn sleep(&self) -> bool {
        if self.cancel.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(self.timing.poll);
        !self.cancel.load(Ordering::SeqCst)
    }

    /// Waits for `health.json` naming `version` with `confirmed_at` after `since`.
    pub fn health(&self, version: &Version, since: Timestamp) -> Wait<HealthReport> {
        let deadline = Instant::now() + self.timing.health_timeout;
        loop {
            if let Some(report) = self.read::<HealthReport>()
                && report.version.cmp_precedence(version).is_eq()
                && report.confirmed_at > since
            {
                return Wait::Reported(report);
            }
            if Instant::now() >= deadline {
                return Wait::TimedOut;
            }
            if !self.sleep() {
                return Wait::Cancelled;
            }
        }
    }

    /// Waits for `restore.json` for `snapshot_sha256` with `restored_at` after `since`, with
    /// no deadline while the component runs.
    pub fn restore(
        &self,
        snapshot_sha256: &str,
        since: Timestamp,
        platform: &dyn Platform,
    ) -> Wait<RestoreReport> {
        let mut stopped_since: Option<Instant> = None;
        loop {
            if let Some(report) = self.read::<RestoreReport>()
                && report.snapshot_sha256 == snapshot_sha256
                && report.restored_at > since
            {
                return Wait::Reported(report);
            }
            if platform.component_running().unwrap_or(false) {
                stopped_since = None;
            } else {
                let at = *stopped_since.get_or_insert_with(Instant::now);
                if at.elapsed() >= self.timing.restore_stopped_grace {
                    return Wait::ComponentStopped;
                }
            }
            if !self.sleep() {
                return Wait::Cancelled;
            }
        }
    }
}
