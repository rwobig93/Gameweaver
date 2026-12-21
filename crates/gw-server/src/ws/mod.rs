//! WebSocket endpoints.
//!
//! [`browser`] is the multiplexed socket of the web UI. [`SocketHub`] bounds how many
//! connections the server holds, in total and per account, and carries the limits every
//! socket follows.

pub mod browser;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub use browser::routes;

/// Limits applied to every browser socket.
#[derive(Debug, Clone)]
pub struct SocketLimits {
    /// Connections open at once.
    pub max_connections: usize,
    /// Connections open at once per account.
    pub max_per_user: usize,
    /// A connection that sends nothing for this long is closed.
    pub idle_timeout: Duration,
    /// How often a connection re-checks its session and subscriptions without being told of
    /// a change; this bounds how long changes made in another process take to apply.
    pub recheck_interval: Duration,
    /// Extra time every periodic check takes; zero outside tests that need a slow check.
    pub recheck_stall: Duration,
    /// A message that cannot be written within this time ends the connection.
    pub write_timeout: Duration,
    /// Events queued per connection between the bus and the socket.
    pub queue: usize,
}

impl Default for SocketLimits {
    fn default() -> Self {
        Self {
            max_connections: 1024,
            max_per_user: 16,
            idle_timeout: Duration::from_secs(gw_protocol::browser::IDLE_TIMEOUT_SECS),
            recheck_interval: Duration::from_secs(15),
            recheck_stall: Duration::ZERO,
            write_timeout: Duration::from_secs(15),
            queue: 64,
        }
    }
}

/// Why a connection was not admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The server holds as many connections as it allows.
    Server,
    /// The account holds as many connections as it may.
    Account,
}

#[derive(Debug, Default)]
struct Counts {
    total: usize,
    per_user: HashMap<String, usize>,
}

/// Admission control and limits for browser sockets.
#[derive(Debug)]
pub struct SocketHub {
    limits: SocketLimits,
    counts: Mutex<Counts>,
}

impl Default for SocketHub {
    fn default() -> Self {
        Self::new(SocketLimits::default())
    }
}

impl SocketHub {
    /// A hub enforcing `limits`.
    pub fn new(limits: SocketLimits) -> Self {
        Self {
            limits,
            counts: Mutex::new(Counts::default()),
        }
    }

    /// The limits sockets follow.
    pub fn limits(&self) -> &SocketLimits {
        &self.limits
    }

    /// Connections currently open.
    pub fn open(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total
    }

    /// Admit a connection of `user_id`; the permit releases the slot when dropped.
    pub fn admit(self: &Arc<Self>, user_id: &str) -> Result<ConnectionPermit, Refusal> {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.total >= self.limits.max_connections {
            return Err(Refusal::Server);
        }
        let held = counts.per_user.entry(user_id.to_owned()).or_default();
        if *held >= self.limits.max_per_user {
            return Err(Refusal::Account);
        }
        *held += 1;
        counts.total += 1;
        Ok(ConnectionPermit {
            hub: Arc::clone(self),
            user_id: user_id.to_owned(),
        })
    }
}

/// An admitted connection; dropping it frees the slot.
#[derive(Debug)]
pub struct ConnectionPermit {
    hub: Arc<SocketHub>,
    user_id: String,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        let mut counts = self
            .hub
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        counts.total = counts.total.saturating_sub(1);
        if let Some(held) = counts.per_user.get_mut(&self.user_id) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.per_user.remove(&self.user_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_is_bounded_in_total_and_per_account() {
        let hub = Arc::new(SocketHub::new(SocketLimits {
            max_connections: 3,
            max_per_user: 2,
            ..SocketLimits::default()
        }));
        let a1 = hub.admit("a").unwrap();
        let _a2 = hub.admit("a").unwrap();
        assert_eq!(hub.admit("a").unwrap_err(), Refusal::Account);
        let _b = hub.admit("b").unwrap();
        assert_eq!(hub.admit("c").unwrap_err(), Refusal::Server);
        assert_eq!(hub.open(), 3);
        drop(a1);
        assert_eq!(hub.open(), 2);
        assert!(hub.admit("c").is_ok());
    }
}
