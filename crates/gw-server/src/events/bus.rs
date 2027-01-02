//! The in-process event bus: one broadcast channel per topic, created on first use, with a
//! sequence number per topic and a short replay buffer for clients that reconnect.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gw_protocol::browser::EventPayload;
use tokio::sync::broadcast;

use super::EventError;
use super::topics::Topic;
use crate::rbac::cache::{self, GrantCache, Invalidation};

/// Events a subscriber may fall behind by before it receives `Lagged`.
pub const DEFAULT_CAPACITY: usize = 1024;
/// Events kept per topic for resuming clients.
pub const DEFAULT_REPLAY: usize = 256;
/// Largest serialized payload; larger ones are dropped when published.
pub const MAX_PAYLOAD_BYTES: usize = 32 * 1024;
/// Topics kept before idle ones are dropped.
const SOFT_TOPIC_LIMIT: usize = 4096;
/// Topics never exceeded; further topics are refused.
const HARD_TOPIC_LIMIT: usize = 65_536;
/// A topic without subscribers is dropped after this long without events.
const IDLE_TOPIC_AGE: Duration = Duration::from_secs(600);

/// One published event with its position in the topic.
#[derive(Debug)]
pub struct Stamped {
    /// Sequence number within the topic, starting at 1.
    pub seq: u64,
    /// What happened.
    pub payload: EventPayload,
}

/// What a new subscriber must do about events it may have missed.
#[derive(Debug)]
pub enum Resume {
    /// Nothing was missed; continue with live events.
    Live,
    /// These events were missed, oldest first; deliver them, then continue live.
    Replay(Vec<Arc<Stamped>>),
    /// The gap cannot be filled; the client must refetch.
    Resync,
}

/// A live subscription to one topic.
#[derive(Debug)]
pub struct Subscription {
    /// Events published after the subscription was taken.
    pub events: broadcast::Receiver<Arc<Stamped>>,
    /// The topic's latest sequence number when the subscription was taken.
    pub seq: u64,
    /// What to do about events before it.
    pub resume: Resume,
}

#[derive(Debug)]
struct ChannelState {
    seq: u64,
    ring: VecDeque<Arc<Stamped>>,
    last_active: Instant,
}

#[derive(Debug)]
struct Channel {
    sender: broadcast::Sender<Arc<Stamped>>,
    state: Mutex<ChannelState>,
}

impl Channel {
    fn state(&self) -> MutexGuard<'_, ChannelState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Typed publish/subscribe within this process.
///
/// Publishing never blocks and never waits for subscribers: each subscriber has its own
/// position in a bounded ring, and one that falls more than `capacity` events behind loses
/// the older ones and learns of it through `Lagged`. Events carry only what every permitted
/// subscriber of the topic may see.
#[derive(Debug)]
pub struct EventBus {
    channels: Mutex<HashMap<String, Arc<Channel>>>,
    capacity: usize,
    replay: usize,
    epoch: String,
    published: AtomicU64,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY, DEFAULT_REPLAY)
    }
}

impl EventBus {
    /// A bus with the default capacities.
    pub fn new() -> Self {
        Self::default()
    }

    /// A bus whose subscribers may lag `capacity` events behind and whose topics replay the
    /// last `replay` events to resuming clients.
    pub fn with_capacity(capacity: usize, replay: usize) -> Self {
        Self {
            channels: Mutex::new(HashMap::new()),
            capacity: capacity.max(1),
            replay,
            epoch: gw_db::new_id(),
            published: AtomicU64::new(0),
        }
    }

    /// Identifies this run of the bus: sequence numbers restart when it changes.
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// How many events were published since start.
    pub fn published(&self) -> u64 {
        self.published.load(Ordering::Relaxed)
    }

    fn channels(&self) -> MutexGuard<'_, HashMap<String, Arc<Channel>>> {
        self.channels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn channel(&self, topic: &Topic) -> Result<Arc<Channel>, EventError> {
        let mut channels = self.channels();
        if let Some(channel) = channels.get(topic.key()) {
            return Ok(Arc::clone(channel));
        }
        if channels.len() >= SOFT_TOPIC_LIMIT {
            channels.retain(|_, c| {
                c.sender.receiver_count() > 0 || c.state().last_active.elapsed() < IDLE_TOPIC_AGE
            });
        }
        if channels.len() >= HARD_TOPIC_LIMIT {
            return Err(EventError::TooManyTopics);
        }
        let channel = Arc::new(Channel {
            sender: broadcast::channel(self.capacity).0,
            state: Mutex::new(ChannelState {
                seq: 0,
                ring: VecDeque::new(),
                last_active: Instant::now(),
            }),
        });
        channels.insert(topic.key().to_owned(), Arc::clone(&channel));
        Ok(channel)
    }

    /// Publish `payload` on `topic`; returns its sequence number.
    ///
    /// Payloads over [`MAX_PAYLOAD_BYTES`] serialized are refused, so a subscriber never
    /// receives a message larger than the protocol allows.
    pub fn publish(&self, topic: &Topic, payload: EventPayload) -> Result<u64, EventError> {
        let size = serde_json::to_vec(&payload).map_or(usize::MAX, |bytes| bytes.len());
        if size > MAX_PAYLOAD_BYTES {
            return Err(EventError::PayloadTooLarge);
        }
        let channel = self.channel(topic)?;
        let mut state = channel.state();
        state.seq += 1;
        state.last_active = Instant::now();
        let event = Arc::new(Stamped {
            seq: state.seq,
            payload,
        });
        if self.replay > 0 {
            if state.ring.len() >= self.replay {
                state.ring.pop_front();
            }
            state.ring.push_back(Arc::clone(&event));
        }
        let seq = state.seq;
        // Sent while the state is locked so subscribers see events in sequence order.
        // Having no subscribers is not an error.
        let _ = channel.sender.send(event);
        drop(state);
        self.published.fetch_add(1, Ordering::Relaxed);
        Ok(seq)
    }

    /// Publish `payload` on `topic` only when somebody subscribed to it before, and then also
    /// while nobody does, so a client that reconnects learns what it missed.
    ///
    /// For topics of short life that hardly anybody looks at: each topic with an event holds a
    /// buffer for a while.
    pub fn publish_known(
        &self,
        topic: &Topic,
        payload: EventPayload,
    ) -> Result<Option<u64>, EventError> {
        if !self.channels().contains_key(topic.key()) {
            return Ok(None);
        }
        self.publish(topic, payload).map(Some)
    }

    /// Subscribe to `topic`. With `since`, the client has processed the topic up to that
    /// sequence number and [`Subscription::resume`] says how to catch it up.
    pub fn subscribe(&self, topic: &Topic, since: Option<u64>) -> Result<Subscription, EventError> {
        let channel = self.channel(topic)?;
        let state = channel.state();
        let events = channel.sender.subscribe();
        let seq = state.seq;
        let resume = match since {
            None => Resume::Live,
            Some(since) if since == seq => Resume::Live,
            Some(since) if since > seq => Resume::Resync,
            Some(since) => match state.ring.front() {
                Some(oldest) if oldest.seq <= since + 1 => Resume::Replay(
                    state
                        .ring
                        .iter()
                        .filter(|e| e.seq > since)
                        .cloned()
                        .collect(),
                ),
                _ => Resume::Resync,
            },
        };
        drop(state);
        Ok(Subscription {
            events,
            seq,
            resume,
        })
    }

    /// Announce that roles or grants changed outside this process's own writers (a restore,
    /// another server instance, a command-line tool): drop the cached grants so the next
    /// check loads them again, and let open connections re-check their subscriptions.
    pub fn access_changed(&self, grants: &GrantCache, what: &Invalidation) {
        cache::invalidate(grants, what);
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::broadcast::error::TryRecvError;

    use super::*;

    fn note(text: &str) -> EventPayload {
        EventPayload::System {
            message: text.into(),
        }
    }

    #[test]
    fn sequence_numbers_are_per_topic_and_monotonic() {
        let bus = EventBus::new();
        let a = Topic::server("a");
        let b = Topic::server("b");
        assert_eq!(bus.publish(&a, note("1")).unwrap(), 1);
        assert_eq!(bus.publish(&a, note("2")).unwrap(), 2);
        assert_eq!(bus.publish(&b, note("1")).unwrap(), 1);
        assert_eq!(bus.subscribe(&a, None).unwrap().seq, 2);
        assert_eq!(bus.published(), 3);
    }

    #[test]
    fn subscribers_get_events_after_subscribing_in_order() {
        let bus = EventBus::new();
        let topic = Topic::system();
        bus.publish(&topic, note("before")).unwrap();
        let mut sub = bus.subscribe(&topic, None).unwrap();
        assert!(matches!(sub.resume, Resume::Live));
        bus.publish(&topic, note("one")).unwrap();
        bus.publish(&topic, note("two")).unwrap();
        assert_eq!(sub.events.try_recv().unwrap().seq, 2);
        assert_eq!(sub.events.try_recv().unwrap().seq, 3);
        assert!(matches!(sub.events.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn a_lagging_subscriber_is_told_instead_of_buffering() {
        let bus = EventBus::with_capacity(4, 0);
        let topic = Topic::system();
        let mut sub = bus.subscribe(&topic, None).unwrap();
        for n in 0..10 {
            bus.publish(&topic, note(&n.to_string())).unwrap();
        }
        assert!(matches!(
            sub.events.try_recv(),
            Err(TryRecvError::Lagged(6))
        ));
        // The oldest events still held are the last four.
        assert_eq!(sub.events.try_recv().unwrap().seq, 7);
    }

    #[test]
    fn resuming_replays_the_gap_or_asks_for_a_resync() {
        let bus = EventBus::with_capacity(16, 3);
        let topic = Topic::system();
        for n in 0..5 {
            bus.publish(&topic, note(&n.to_string())).unwrap();
        }
        // The ring holds seq 3..=5.
        let seqs = |resume: Resume| match resume {
            Resume::Replay(events) => events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            other => panic!("expected a replay, got {other:?}"),
        };
        assert_eq!(
            seqs(bus.subscribe(&topic, Some(2)).unwrap().resume),
            [3, 4, 5]
        );
        assert_eq!(seqs(bus.subscribe(&topic, Some(4)).unwrap().resume), [5]);
        assert!(matches!(
            bus.subscribe(&topic, Some(5)).unwrap().resume,
            Resume::Live
        ));
        assert!(matches!(
            bus.subscribe(&topic, Some(1)).unwrap().resume,
            Resume::Resync
        ));
        assert!(matches!(
            bus.subscribe(&topic, Some(99)).unwrap().resume,
            Resume::Resync
        ));
    }

    #[test]
    fn oversized_payloads_are_refused() {
        let bus = EventBus::new();
        let big = "x".repeat(MAX_PAYLOAD_BYTES + 1);
        assert!(matches!(
            bus.publish(&Topic::system(), note(&big)),
            Err(EventError::PayloadTooLarge)
        ));
        assert_eq!(bus.subscribe(&Topic::system(), None).unwrap().seq, 0);
    }

    #[test]
    fn a_topic_nobody_asked_for_holds_no_buffer() {
        let bus = EventBus::new();
        let topic = Topic::job("run");
        assert_eq!(bus.publish_known(&topic, note("1")).unwrap(), None);
        let sub = bus.subscribe(&topic, None).unwrap();
        assert_eq!(sub.seq, 0);
        assert_eq!(bus.publish_known(&topic, note("2")).unwrap(), Some(1));
        drop(sub);
        // The client is away for a moment and resumes.
        assert_eq!(bus.publish_known(&topic, note("3")).unwrap(), Some(2));
        let resumed = bus.subscribe(&topic, Some(1)).unwrap();
        assert!(matches!(resumed.resume, Resume::Replay(events) if events.len() == 1));
    }

    #[test]
    fn announced_access_changes_clear_the_grant_cache_and_reach_subscribers() {
        let bus = EventBus::new();
        let grants = GrantCache::default();
        let mut feed = grants.subscribe();
        bus.access_changed(&grants, &Invalidation::User("u".into()));
        assert_eq!(feed.try_recv().unwrap(), Invalidation::User("u".into()));
        assert!(matches!(feed.try_recv(), Err(TryRecvError::Empty)));
    }
}
