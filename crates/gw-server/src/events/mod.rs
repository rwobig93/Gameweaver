//! The event bus behind live updates.
//!
//! Features publish typed events on topics ([`topics`]); the browser WebSocket
//! ([`crate::ws::browser`]) forwards them to subscribers that are allowed to see the topic.
//! The bus lives in one process: every server process has its own, and events do not cross
//! processes.
//!
//! Role and grant changes do not travel as events and never end a session. Changes made
//! through this process invalidate the grant cache directly; changes announced to the bus
//! by other components ([`EventBus::access_changed`]) do the same. Either way the cache's
//! change feed wakes the open sockets, which re-check every subscription through the cache,
//! so a user who loses access stops receiving those topics at once while staying signed in
//! and subscribed to the rest.

pub mod bus;
pub mod topics;

pub use bus::{EventBus, Resume, Stamped, Subscription};
pub use topics::{Access, Resolved, Topic, TopicSpec};

/// Failure to publish or subscribe.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EventError {
    /// The key names no topic or has a malformed id.
    #[error("unknown topic {0:?}")]
    UnknownTopic(String),
    /// The serialized payload exceeds the size a message may have.
    #[error("event payload is too large")]
    PayloadTooLarge,
    /// The bus holds as many topics as it allows.
    #[error("too many topics")]
    TooManyTopics,
}
