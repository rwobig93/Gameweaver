//! First-run discovery: start the server once so the game writes its default files, wait for
//! readiness or the configured delay, stop it, and report the files that appeared.
//!
//! The launch goes through the [`Runtime`] like any other start, so the server runs isolated
//! and supervised. The server's configuration is applied afterwards by the server's normal
//! `config_apply`, on top of the files found here.

use std::collections::BTreeSet;
use std::time::Duration;

use gw_common::fs_meta::EntryKind;
use gw_common::paths::{Confined, validate_relative};
use gw_protocol::limits::MAX_LIST_ITEMS;
use tokio::time::Instant;

use super::{DiscoverySpec, InstallError, ProgressSink, RESERVED_DIR};
use crate::runtime::{ActualState, Runtime, launch};
use crate::state::ServerRecord;

/// How often the server's state is looked at while waiting.
const POLL: Duration = Duration::from_millis(250);

/// Deepest directory the file listing descends into.
const MAX_DEPTH: usize = 12;

/// Most entries the listing reads; a game that writes more is not a discovery target.
const MAX_ENTRIES: usize = 50_000;

/// One discovery run.
pub struct Discovery<'a> {
    runtime: &'a dyn Runtime,
    server: &'a ServerRecord,
    spec: &'a DiscoverySpec,
}

impl<'a> Discovery<'a> {
    /// A run for `server` with `spec`.
    pub fn new(
        runtime: &'a dyn Runtime,
        server: &'a ServerRecord,
        spec: &'a DiscoverySpec,
    ) -> Self {
        Self {
            runtime,
            server,
            spec,
        }
    }

    /// Start the server, wait, stop it (unless the spec keeps it running) and return the files
    /// that are new, sorted, relative to the server directory. A server that exits during the
    /// wait ends the wait early; what it wrote still counts.
    pub async fn run(
        &self,
        install: &Confined,
        sink: &dyn ProgressSink,
    ) -> Result<Vec<String>, InstallError> {
        let before = snapshot(install)?;
        self.runtime
            .start(self.server)
            .await
            .map_err(|e| InstallError::Runtime(e.to_string()))?;
        let waited = self.wait(sink).await;
        if self.spec.stop_after || waited.is_err() {
            let graceful = launch::graceful_timeout(self.server);
            self.runtime
                .stop(self.server, graceful)
                .await
                .map_err(|e| InstallError::Runtime(e.to_string()))?;
        }
        waited?;
        let after = snapshot(install)?;
        let mut found: Vec<String> = after.difference(&before).cloned().collect();
        found.truncate(MAX_LIST_ITEMS);
        Ok(found)
    }

    async fn wait(&self, sink: &dyn ProgressSink) -> Result<(), InstallError> {
        let delay = Duration::from_secs(u64::from(self.spec.delay_secs));
        let deadline = Instant::now() + delay;
        sink.report(
            "discovery",
            None,
            &format!(
                "running the server for up to {} s so it writes its default files",
                self.spec.delay_secs
            ),
        )
        .await;
        loop {
            if sink.is_cancelled() {
                return Err(InstallError::Cancelled);
            }
            let state = self
                .runtime
                .status(self.server)
                .await
                .map_err(|e| InstallError::Runtime(e.to_string()))?;
            match state {
                ActualState::Running | ActualState::Stopped | ActualState::Crashed { .. } => {
                    return Ok(());
                }
                ActualState::Starting | ActualState::Stopping => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            tokio::time::sleep(POLL.min(deadline - now)).await;
        }
    }
}

/// The relative paths of the regular files below `install`, without following links and
/// without Woven's reserved directory. Names that are not valid relative paths are left out.
fn snapshot(install: &Confined) -> Result<BTreeSet<String>, InstallError> {
    let mut files = BTreeSet::new();
    let mut pending = vec![(String::new(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = pending.pop() {
        for entry in install.list_dir(&dir)? {
            seen += 1;
            if seen > MAX_ENTRIES {
                return Ok(files);
            }
            let rel = if dir.is_empty() {
                entry.name.clone()
            } else {
                format!("{dir}/{}", entry.name)
            };
            if dir.is_empty() && entry.name.eq_ignore_ascii_case(RESERVED_DIR) {
                continue;
            }
            if validate_relative(&rel).is_err() {
                continue;
            }
            match entry.kind {
                EntryKind::File => {
                    files.insert(rel);
                }
                EntryKind::Dir if depth < MAX_DEPTH => pending.push((rel, depth + 1)),
                _ => {}
            }
        }
    }
    Ok(files)
}
