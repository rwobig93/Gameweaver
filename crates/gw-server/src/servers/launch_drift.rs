//! Detects hosts whose launch values differ from the server's, and pushes them again.
//!
//! Woven lists a hash of the launch values it holds for each server in its inventory, which it
//! reports on every connection and on request. When the hash is missing or differs from the
//! one the server computes from its own data (a reinstalled Woven, a restored `woven.db`, a
//! lost command), one `launch_values_set` is queued, at most once per [`REPUSH_INTERVAL`] per
//! server. The hash is derived from passwords: it is compared in constant time and never
//! logged or stored.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gw_protocol::envelope::Body;
use gw_protocol::event::Event;
use gw_protocol::launch::hashes_match;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::service::ServerService;
use crate::woven::commands::CommandActor;
use crate::woven::hub::{Inbound, InboundKind};

/// Shortest time between two drift pushes for one server.
pub const REPUSH_INTERVAL: Duration = Duration::from_secs(60);

/// Name of the actor that queues drift pushes.
pub const ACTOR: &str = "launch_values";

/// Remembers when each server last got a drift push.
#[derive(Debug, Default)]
pub struct DriftThrottle {
    last: Mutex<HashMap<String, Instant>>,
}

impl DriftThrottle {
    /// Whether server `id` may be pushed now; records the time when it may.
    pub fn admit(&self, id: &str) -> bool {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let at = Instant::now();
        last.retain(|_, seen| at.duration_since(*seen) < REPUSH_INTERVAL);
        if last.contains_key(id) {
            return false;
        }
        last.insert(id.to_owned(), at);
        true
    }
}

/// Compare the launch values hashes of an inventory with the server's own and push the sets
/// that differ.
pub async fn on_inventory(service: &ServerService, throttle: &DriftThrottle, inbound: &Inbound) {
    let Body::Event(Event::Inventory(inventory)) = &inbound.envelope.body else {
        return;
    };
    for installed in &inventory.servers {
        let id = installed.server_id.to_string();
        let Ok(row) = service.find(&id).await else {
            continue;
        };
        if row.host_id != inbound.host_id || !ServerService::has_files(&row) {
            continue;
        }
        let Ok(expected) = service.launch_hash(&row).await else {
            continue;
        };
        let current = installed
            .launch_values_hash
            .as_deref()
            .is_some_and(|reported| hashes_match(reported, &expected));
        if current || !throttle.admit(&id) {
            continue;
        }
        service
            .push_launch_values_as(CommandActor::System(ACTOR), &row)
            .await;
    }
}

/// Handle inventories until `shutdown` fires.
pub fn start(service: Arc<ServerService>, shutdown: CancellationToken) -> JoinHandle<()> {
    let mut inventories = service
        .woven
        .hub()
        .subscribe_inbound(InboundKind::Inventory);
    tokio::spawn(async move {
        let throttle = DriftThrottle::default();
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                frame = inventories.recv() => {
                    let Some(frame) = frame else { break };
                    on_inventory(&service, &throttle, &frame).await;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_server_is_pushed_once_per_interval() {
        let throttle = DriftThrottle::default();
        assert!(throttle.admit("a"));
        assert!(!throttle.admit("a"));
        assert!(throttle.admit("b"));
        tokio::time::advance(REPUSH_INTERVAL.saturating_sub(Duration::from_secs(1))).await;
        assert!(!throttle.admit("a"));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(throttle.admit("a"));
    }
}
