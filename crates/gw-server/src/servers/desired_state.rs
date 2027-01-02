//! Desired running state of game servers and its delivery to Woven.
//!
//! The server owns whether each game server should run. [`DesiredStates`] sends a host the desired state of
//! all its servers as `desired_state_sync` commands when the host connects, and again when a
//! desired state changes while the host is online. Woven stores it and reconciles on its own,
//! also while this server is unreachable; changes made while a host is offline reach it with
//! the sync on its next connection.
//!
//! The game server feature stores the desired state and supplies it through a
//! [`DesiredStateSource`] registered at startup; it calls [`DesiredStates::changed`] after
//! a user starts or stops a server. Without a source nothing is sent.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use gw_db::DbError;
use gw_db::repo::commands::CommandRow;
use gw_protocol::command::{CommandKind, DesiredServer};
use gw_protocol::limits::MAX_LIST_ITEMS;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::woven::commands::{CommandActor, CommandError, CommandService, NewCommand};
use crate::woven::hub::WovenHub;

/// Actor name the sync commands are queued under.
pub const SYNC_ACTOR: &str = "desired_state";

/// Boxed future of a [`DesiredStateSource`].
pub type SourceFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<DesiredServer>, DbError>> + Send + 'a>>;

/// Where the desired state of a host's servers is read from.
pub trait DesiredStateSource: Send + Sync + fmt::Debug {
    /// The desired state of every game server assigned to host `host_id`.
    fn host_servers<'a>(&'a self, host_id: &'a str) -> SourceFuture<'a>;
}

/// Sends desired state to Woven hosts.
pub struct DesiredStates {
    commands: Arc<CommandService>,
    hub: Arc<WovenHub>,
    source: RwLock<Option<Arc<dyn DesiredStateSource>>>,
    generation: AtomicU64,
}

impl fmt::Debug for DesiredStates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesiredStates").finish_non_exhaustive()
    }
}

impl DesiredStates {
    /// Deliver through `commands` to the hosts `hub` tracks.
    pub fn new(commands: Arc<CommandService>, hub: Arc<WovenHub>) -> Self {
        Self {
            commands,
            hub,
            source: RwLock::new(None),
            generation: AtomicU64::new(0),
        }
    }

    /// Read desired state from `source`, replacing any earlier one.
    pub fn register_source(&self, source: Arc<dyn DesiredStateSource>) {
        *self.source.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
    }

    fn source(&self) -> Option<Arc<dyn DesiredStateSource>> {
        self.source
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Unix milliseconds, never repeating or going back while this process runs, so Woven can
    /// tell a late sync from a newer one.
    fn next_generation(&self) -> u64 {
        let now = u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(0);
        let mut current = self.generation.load(Ordering::Relaxed);
        loop {
            let next = now.max(current + 1);
            match self.generation.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return next,
                Err(seen) => current = seen,
            }
        }
    }

    /// Queue the desired state of every server on `host_id`, split into commands of at most
    /// the protocol's list limit. Returns the queued commands; none without a source or
    /// without servers.
    pub async fn sync_host(&self, host_id: &str) -> Result<Vec<CommandRow>, CommandError> {
        let Some(source) = self.source() else {
            return Ok(Vec::new());
        };
        // Taken before the read: two syncs can run at once, and a state read before a change must
        // not pass for newer than the one read after it.
        let generation = self.next_generation();
        let servers = source.host_servers(host_id).await?;
        let mut rows = Vec::new();
        for servers in servers.chunks(MAX_LIST_ITEMS) {
            let kind = CommandKind::DesiredStateSync {
                servers: servers.to_vec(),
                generation,
            };
            let new = NewCommand::new(host_id, kind, CommandActor::System(SYNC_ACTOR));
            rows.push(self.commands.enqueue(new).await?);
        }
        Ok(rows)
    }

    /// A desired state on `host_id` changed: send the host its desired state now if it is
    /// online. An offline host gets it when it connects.
    pub async fn changed(&self, host_id: &str) -> Result<Vec<CommandRow>, CommandError> {
        if !self.hub.is_online(host_id) {
            return Ok(Vec::new());
        }
        self.sync_host(host_id).await
    }

    /// Send every host its desired state when it connects, until `shutdown` fires.
    pub fn start(self: Arc<Self>, shutdown: CancellationToken) -> JoinHandle<()> {
        let mut presence = self.hub.subscribe_presence();
        tokio::spawn(async move {
            loop {
                let hosts = tokio::select! {
                    () = shutdown.cancelled() => break,
                    change = presence.recv() => match change {
                        Ok(change) if change.online => vec![change.host_id],
                        Ok(_) => continue,
                        Err(broadcast::error::RecvError::Lagged(_)) => self.hub.online_hosts(),
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                };
                for host in hosts {
                    if let Err(error) = self.sync_host(&host).await {
                        tracing::warn!(%error, host = %host, "cannot queue the desired state for a host");
                    }
                }
            }
        })
    }
}
