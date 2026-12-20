//! Tells a host's owner and the accounts watching it when the host goes offline.
//!
//! A host is offline when its session ends. The notice waits for a grace period so a
//! reconnect after a restart or a network blip stays quiet, and it is sent once per loss: the
//! host has to come back before it can be announced offline again. Sessions the server ends on
//! purpose (shutdown, revoked, disconnect request) are not announced.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gw_db::Db;
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_protocol::browser::NotificationLevel;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::app::AppState;
use crate::email::EmailService;
use crate::events::EventBus;
use crate::notifications::Notifier;
use crate::notifications::audience::Recipients;
use crate::notifications::dispatch::Dispatcher;
use crate::notifications::event::{EventKind, NotifyEvent};
use crate::woven::hub::{PresenceChange, WovenHub};

/// How long a host stays offline before its owner is told.
pub const OFFLINE_GRACE: Duration = Duration::from_mins(2);

/// Session ends that are not a host going missing.
const INTENDED: [&str; 3] = [
    "server shutting down",
    "host revoked",
    "disconnected by the server",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Watch {
    /// Offline; the notice is due when the timer of this generation fires.
    Armed(u64),
    /// The notice was sent; waiting for the host to return.
    Told,
}

/// Watches host presence and announces losses.
#[derive(Debug)]
pub struct HostOfflineNotices {
    db: Db,
    hub: Arc<WovenHub>,
    events: Arc<EventBus>,
    email: Option<Arc<EmailService>>,
    grace: Duration,
    watch: Mutex<(u64, HashMap<String, Watch>)>,
}

impl HostOfflineNotices {
    /// The watcher; `email` is absent when the server runs without it.
    pub fn new(
        db: Db,
        hub: Arc<WovenHub>,
        events: Arc<EventBus>,
        email: Option<Arc<EmailService>>,
    ) -> Self {
        Self {
            db,
            hub,
            events,
            email,
            grace: OFFLINE_GRACE,
            watch: Mutex::default(),
        }
    }

    /// Wait `grace` before announcing a loss.
    #[must_use]
    pub fn grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// Follow presence until `shutdown` fires.
    pub fn start(self: Arc<Self>, shutdown: CancellationToken) -> JoinHandle<()> {
        let mut presence = self.hub.subscribe_presence();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    change = presence.recv() => match change {
                        Ok(change) => self.on_change(&change, &shutdown),
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
        })
    }

    fn on_change(self: &Arc<Self>, change: &PresenceChange, shutdown: &CancellationToken) {
        let mut guard = self.watch.lock().unwrap_or_else(PoisonError::into_inner);
        if change.online {
            guard.1.remove(&change.host_id);
            return;
        }
        if change
            .reason
            .is_some_and(|reason| INTENDED.contains(&reason))
        {
            guard.1.remove(&change.host_id);
            return;
        }
        guard.0 += 1;
        let generation = guard.0;
        guard
            .1
            .insert(change.host_id.clone(), Watch::Armed(generation));
        drop(guard);
        let (this, host, shutdown) = (Arc::clone(self), change.host_id.clone(), shutdown.clone());
        tokio::spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => {}
                () = tokio::time::sleep(this.grace) => this.due(&host, generation).await,
            }
        });
    }

    async fn due(&self, host_id: &str, generation: u64) {
        {
            let mut guard = self.watch.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.1.get(host_id) != Some(&Watch::Armed(generation))
                || self.hub.is_online(host_id)
            {
                return;
            }
            guard.1.insert(host_id.to_owned(), Watch::Told);
        }
        if let Err(error) = self.announce(host_id).await {
            tracing::warn!(%error, host = %host_id, "cannot announce an offline host");
        }
    }

    async fn announce(&self, host_id: &str) -> Result<(), gw_db::DbError> {
        let host = match SqlHostRepo::new(self.db.clone()).get(host_id).await {
            Ok(host) if host.enabled => host,
            Ok(_) | Err(gw_db::DbError::NotFound) => return Ok(()),
            Err(other) => return Err(other),
        };
        let audience = Recipients::new(self.db.clone()).host(&host).await?;
        let event = NotifyEvent {
            kind: EventKind::HostOffline,
            level: NotificationLevel::Warning,
            title: format!("Host {} is offline", host.name),
            body: "Woven lost its connection to the server.".to_owned(),
            link: Some(format!("/hosts/{}", host.id)),
        };
        let dispatcher = Dispatcher::new(
            self.db.clone(),
            Notifier::new(self.db.clone(), Arc::clone(&self.events)),
            self.email.clone(),
        );
        audience.announce(&dispatcher, &event).await;
        Ok(())
    }
}

/// Start announcing offline hosts; call once the email service is attached. `None` without
/// the database or the Woven state.
pub fn start(state: &AppState) -> Option<JoinHandle<()>> {
    let notices = HostOfflineNotices::new(
        state.db.clone()?,
        Arc::clone(state.woven.as_ref()?.hub()),
        Arc::clone(&state.events),
        state.email.clone(),
    );
    Some(Arc::new(notices).start(state.shutdown.clone()))
}
