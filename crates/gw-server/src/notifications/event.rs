//! The events people can be notified about, and the event a feature reports.

use gw_protocol::browser::NotificationLevel;
use serde::{Deserialize, Serialize};

/// What happened. Features report one of these through
/// [`Dispatcher::dispatch`](super::dispatch::Dispatcher::dispatch).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// A game server stopped without being asked to.
    ServerCrashed,
    /// A game server is running but stopped answering.
    ServerStalled,
    /// A newer version of a game, mod or Gameweaver is available.
    UpdateAvailable,
    /// A backup failed, or it lacks files that should be in it.
    BackupFailed,
    /// A host lost its connection.
    HostOffline,
    /// A long-running activity failed.
    ActivityFailed,
}

impl EventKind {
    /// Every event type, in the order the UI lists them.
    pub const ALL: [Self; 6] = [
        Self::ServerCrashed,
        Self::ServerStalled,
        Self::UpdateAvailable,
        Self::BackupFailed,
        Self::HostOffline,
        Self::ActivityFailed,
    ];

    /// The stored and wire id.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ServerCrashed => "server_crashed",
            Self::ServerStalled => "server_stalled",
            Self::UpdateAvailable => "update_available",
            Self::BackupFailed => "backup_failed",
            Self::HostOffline => "host_offline",
            Self::ActivityFailed => "activity_failed",
        }
    }

    /// Whether the event is about an entity somebody owns; only those reach a personal
    /// channel.
    pub const fn has_entity_owner(self) -> bool {
        !matches!(self, Self::UpdateAvailable)
    }

    /// The name shown to people.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ServerCrashed => "Server crashed",
            Self::ServerStalled => "Server stalled",
            Self::UpdateAvailable => "Update available",
            Self::BackupFailed => "Backup failed",
            Self::HostOffline => "Host offline",
            Self::ActivityFailed => "Activity failed",
        }
    }

    /// The event type with `id`.
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }
}

/// An event to announce: stored in-app for each recipient and queued for every channel and
/// subscriber that wants its kind.
#[derive(Debug, Clone)]
pub struct NotifyEvent {
    /// What happened.
    pub kind: EventKind,
    /// Severity.
    pub level: NotificationLevel,
    /// One-line summary.
    pub title: String,
    /// Longer text; may be empty.
    pub body: String,
    /// In-app path to open, such as `/servers/<id>`.
    pub link: Option<String>,
}

/// The event as kept in the delivery queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredEvent {
    /// The event type id.
    pub kind: String,
    /// Severity.
    pub level: String,
    /// One-line summary.
    pub title: String,
    /// Longer text.
    pub body: String,
    /// In-app path.
    pub link: Option<String>,
}

impl From<&NotifyEvent> for StoredEvent {
    fn from(event: &NotifyEvent) -> Self {
        Self {
            kind: event.kind.id().to_owned(),
            level: event.level.as_str().to_owned(),
            title: event.title.clone(),
            body: event.body.clone(),
            link: event.link.clone(),
        }
    }
}
