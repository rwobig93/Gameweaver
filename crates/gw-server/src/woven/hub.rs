//! The session hub: which hosts have a live Woven session, how other modules reach them and
//! hear from them, and why a host is offline.
//!
//! - [`WovenHub::send`] and [`WovenHub::try_send`] queue a `command` or `busy` frame on the
//!   host's session; the session stamps the protocol version, sequence number and send time.
//! - [`WovenHub::subscribe_inbound`] hands every inbound frame of one [`InboundKind`] to a
//!   handler. Delivery is lossless: a handler that does not take a frame within the stall
//!   limit ends the session, and Woven resends from its outbox after reconnecting. Frames
//!   from Woven's outbox are answered with a `receipt` once every handler is done with
//!   them (see [`Inbound`]); until then Woven keeps them.
//! - Presence is session-based: a host is online while its session is registered. Changes
//!   are published on the `host:{id}` topic and on [`WovenHub::subscribe_presence`].
//! - [`WovenHub::last_error`] keeps the last connection failure per host for diagnostics;
//!   failures that cannot be tied to a host are kept by peer address.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_db::{Db, DbError};
use gw_protocol::browser::EventPayload;
use gw_protocol::envelope::{Body, Hello, Reject, RejectReason};
use gw_protocol::event::Event;
use gw_protocol::limits::{Validate, ValidationError};
use gw_protocol::version::{
    MIN_PROTOCOL_RELEASE, MIN_PROTOCOL_VERSION, MIN_WOVEN_VERSION, PROTOCOL_VERSION,
};
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::hosts::authenticate_peer;
use super::session::{CloseReason, Receipts, SessionHandle};
use crate::auth::{now, timestamp};
use crate::events::{EventBus, Topic};

/// Seconds between Woven heartbeats, sent in `welcome`.
pub const HEARTBEAT_SECS: u32 = 15;
/// Heartbeats a session may miss before the host is offline.
pub const MISSED_HEARTBEATS: u32 = 3;
/// `hosts.last_seen_at` is written at most this often per host.
pub const LAST_SEEN_INTERVAL: Duration = Duration::from_mins(1);
/// Frames queued per session toward Woven.
pub const OUTBOUND_QUEUE: usize = 256;
/// Frames queued per inbound handler.
pub const INBOUND_QUEUE: usize = 1024;
/// How long a full queue or a blocked write may last before the session is closed.
pub const STALL_LIMIT: Duration = Duration::from_secs(10);
/// Time Woven has to send `hello` after the upgrade.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Inbound frames per second a session may sustain.
pub const INBOUND_RATE: u32 = 200;
/// Inbound frames a session may send at once above [`INBOUND_RATE`].
pub const INBOUND_BURST: u32 = 400;
/// A session throttled without pause for this long is closed as abusive.
pub const ABUSE_AFTER: Duration = Duration::from_secs(10);
/// Malformed or misdirected frames a session may send before it is closed.
pub const MAX_BAD_FRAMES: u32 = 16;
/// How often every live session's certificate and host are checked again.
pub const RECHECK_INTERVAL: Duration = Duration::from_mins(5);
/// Hosts whose last connection error is kept.
const MAX_ERROR_HOSTS: usize = 10_000;
/// Connection failures kept that could not be tied to a host.
const MAX_UNATTRIBUTED: usize = 64;
/// Longest stored failure reason, in characters.
const MAX_REASON_CHARS: usize = 200;
/// Presence changes a slow subscriber may fall behind by.
const PRESENCE_BUFFER: usize = 256;

/// Limits and version policy of Woven sessions. Changes apply to sessions that start after
/// [`WovenHub::set_config`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubConfig {
    /// Seconds between Woven heartbeats.
    pub heartbeat_secs: u32,
    /// Heartbeats a session may miss before it is closed.
    pub missed_heartbeats: u32,
    /// Time Woven has to send `hello`.
    pub hello_timeout: Duration,
    /// Frames queued per session toward Woven.
    pub outbound_queue: usize,
    /// How long a full queue, a blocked write or a blocked handler may last.
    pub stall_limit: Duration,
    /// Inbound frames per second a session may sustain.
    pub inbound_rate: u32,
    /// Inbound frames a session may send at once.
    pub inbound_burst: u32,
    /// Continuous throttling after which the session is closed.
    pub abuse_after: Duration,
    /// Bad frames tolerated per session.
    pub max_bad_frames: u32,
    /// Oldest protocol version accepted.
    pub protocol_min: u16,
    /// Newest protocol version spoken.
    pub protocol_max: u16,
    /// Oldest Woven release accepted, a semantic version.
    pub min_woven_version: String,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            heartbeat_secs: HEARTBEAT_SECS,
            missed_heartbeats: MISSED_HEARTBEATS,
            hello_timeout: HELLO_TIMEOUT,
            outbound_queue: OUTBOUND_QUEUE,
            stall_limit: STALL_LIMIT,
            inbound_rate: INBOUND_RATE,
            inbound_burst: INBOUND_BURST,
            abuse_after: ABUSE_AFTER,
            max_bad_frames: MAX_BAD_FRAMES,
            protocol_min: MIN_PROTOCOL_VERSION,
            protocol_max: PROTOCOL_VERSION,
            min_woven_version: MIN_WOVEN_VERSION.to_owned(),
        }
    }
}

impl HubConfig {
    /// How long a session lives without a heartbeat.
    pub fn heartbeat_window(&self) -> Duration {
        Duration::from_secs(u64::from(self.heartbeat_secs) * u64::from(self.missed_heartbeats))
    }

    /// The protocol version for a Woven that speaks `hello`'s range and release, or the
    /// rejection to send. A Woven whose newest protocol or release is too old must update;
    /// one that only speaks newer protocols, or a malformed range, is unsupported.
    pub fn negotiate(&self, hello: &Hello) -> Result<u16, Reject> {
        let reject = |reason| Err(Reject { reason });
        let (min, max) = (hello.protocol_min, hello.protocol_max);
        if min == 0 || min > max || min > self.protocol_max {
            return reject(RejectReason::Unsupported);
        }
        let update = |min_version: &str| RejectReason::UpdateRequired {
            min_version: min_version.to_owned(),
        };
        if max < self.protocol_min {
            // The floor may be lower than the first release that speaks an accepted protocol.
            let floor = &self.min_woven_version;
            let below =
                semver_cmp(floor, MIN_PROTOCOL_RELEASE).is_none_or(std::cmp::Ordering::is_lt);
            return reject(update(if below { MIN_PROTOCOL_RELEASE } else { floor }));
        }
        if semver_cmp(&hello.woven_version, &self.min_woven_version)
            .is_none_or(std::cmp::Ordering::is_lt)
        {
            return reject(update(&self.min_woven_version));
        }
        Ok(max.min(self.protocol_max))
    }
}

/// Compare two semantic versions by precedence; `None` when either does not parse.
pub fn semver_cmp(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    fn parts(text: &str) -> Option<([u64; 3], Option<&str>)> {
        if !gw_protocol::version::is_semver(text) {
            return None;
        }
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut numbers = [0u64; 3];
        for (slot, part) in numbers.iter_mut().zip(core.split('.')) {
            *slot = part.parse().ok()?;
        }
        Some((numbers, pre))
    }
    let (a_core, a_pre) = parts(a)?;
    let (b_core, b_pre) = parts(b)?;
    let core = a_core.cmp(&b_core);
    if core != Ordering::Equal {
        return Some(core);
    }
    Some(match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let mut a_ids = a.split('.');
            let mut b_ids = b.split('.');
            loop {
                match (a_ids.next(), b_ids.next()) {
                    (None, None) => break Ordering::Equal,
                    (None, Some(_)) => break Ordering::Less,
                    (Some(_), None) => break Ordering::Greater,
                    (Some(x), Some(y)) => {
                        let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => x.cmp(y),
                        };
                        if order != Ordering::Equal {
                            break order;
                        }
                    }
                }
            }
        }
    })
}

/// A frame for Woven. The session adds the protocol version, sequence number and send time.
#[derive(Debug, Clone, PartialEq)]
pub struct Outbound {
    /// Frame id.
    pub id: Uuid,
    /// The frame this one answers, if any.
    pub correlation_id: Option<Uuid>,
    /// The message.
    pub body: Body,
}

impl Outbound {
    /// A frame carrying `body` with a fresh id.
    pub fn new(body: Body) -> Self {
        Self {
            id: Uuid::new_v4(),
            correlation_id: None,
            body,
        }
    }

    /// Mark the frame as the answer to frame `id`.
    #[must_use]
    pub fn reply_to(mut self, id: Uuid) -> Self {
        self.correlation_id = Some(id);
        self
    }
}

/// Why a frame was not queued.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// The host has no live session.
    #[error("the host is not connected")]
    NotConnected,
    /// The session's queue stayed full; the session was closed.
    #[error("the host's queue is full")]
    Backpressure,
    /// Only `command` and `busy` frames go to Woven through the hub.
    #[error("this message is not sent to Woven")]
    NotServerMessage,
    /// The message breaks a protocol limit.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
}

/// Inbound frame kinds a handler can subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InboundKind {
    /// `ack`.
    Ack,
    /// `progress`.
    Progress,
    /// `result`.
    Result,
    /// `heartbeat`; the hub also uses it for presence.
    Heartbeat,
    /// `event` of kind `server_state`.
    ServerState,
    /// `event` of kind `console_lines` or `console_mark`.
    ConsoleLines,
    /// `event` of kind `host_metrics`.
    HostMetrics,
    /// `event` of kind `server_metrics`.
    ServerMetrics,
    /// `event` of kind `inventory`.
    Inventory,
    /// `event` of kind `log`.
    Log,
}

impl InboundKind {
    /// The kind of an inbound body; `None` for bodies Woven never sends.
    pub fn of(body: &Body) -> Option<Self> {
        Some(match body {
            Body::Ack(_) => Self::Ack,
            Body::Progress(_) => Self::Progress,
            Body::Result(_) => Self::Result,
            Body::Heartbeat(_) => Self::Heartbeat,
            Body::Event(event) => match event {
                Event::ServerState { .. } => Self::ServerState,
                Event::ConsoleLines { .. } | Event::ConsoleMark { .. } => Self::ConsoleLines,
                Event::HostMetrics(_) => Self::HostMetrics,
                Event::ServerMetrics(_) => Self::ServerMetrics,
                Event::Inventory(_) => Self::Inventory,
                Event::Log { .. } => Self::Log,
            },
            Body::Hello(_)
            | Body::Welcome(_)
            | Body::Reject(_)
            | Body::Command(_)
            | Body::Busy(_)
            | Body::Receipt(_) => return None,
        })
    }
}

impl InboundKind {
    /// Whether frames of this kind come from Woven's outbox and are answered with a
    /// `receipt`; `ack` and `heartbeat` are not kept by Woven and need none.
    pub const fn receipted(self) -> bool {
        !matches!(self, Self::Ack | Self::Heartbeat)
    }
}

/// One inbound frame and the session it arrived on. The host id comes from the client
/// certificate, never from the frame.
///
/// Frames Woven keeps in its outbox are receipted once every handler that received the
/// frame has dropped it, so a handler drops it only after what it carried is stored, or
/// after deciding to ignore it. A handler that could not take the frame (a database error,
/// ingest closed) calls [`Inbound::withhold`]; Woven then sends it again. A handler must not
/// keep the frame after handling it, or the receipt waits with it.
#[derive(Debug)]
pub struct Inbound {
    /// The sending host.
    pub host_id: String,
    /// The session, as in [`Presence::session_id`].
    pub session_id: u64,
    /// The decoded, validated frame.
    pub envelope: gw_protocol::envelope::Envelope,
    receipts: Option<Arc<Receipts>>,
    withheld: AtomicBool,
}

impl Inbound {
    pub(super) fn new(
        host_id: String,
        session_id: u64,
        envelope: gw_protocol::envelope::Envelope,
        receipts: Option<Arc<Receipts>>,
    ) -> Self {
        Self {
            host_id,
            session_id,
            envelope,
            receipts,
            withheld: AtomicBool::new(false),
        }
    }

    /// Do not receipt this frame: it was not handled, and Woven sends it again.
    pub fn withhold(&self) {
        self.withheld.store(true, Ordering::Relaxed);
    }

    /// Whether a handler withheld the receipt.
    pub fn is_withheld(&self) -> bool {
        self.withheld.load(Ordering::Relaxed)
    }
}

impl Drop for Inbound {
    fn drop(&mut self) {
        if let Some(receipts) = &self.receipts
            && !self.is_withheld()
        {
            receipts.push(self.envelope.id);
        }
    }
}

/// A live session as other modules see it.
#[derive(Debug, Clone)]
pub struct Presence {
    /// Session id, unique within this process.
    pub session_id: u64,
    /// When the session was welcomed, RFC 3339 UTC.
    pub connected_at: String,
    /// The negotiated protocol version.
    pub protocol: u16,
    /// What Woven reported in `hello`: version, capabilities, update outcome.
    pub hello: Arc<Hello>,
    /// The TCP peer.
    pub remote: IpAddr,
}

/// A session started or ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceChange {
    /// The host.
    pub host_id: String,
    /// The session.
    pub session_id: u64,
    /// Whether the session started.
    pub online: bool,
    /// Why it ended.
    pub reason: Option<&'static str>,
}

/// Where a connection failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorStage {
    /// The TLS handshake.
    Tls,
    /// The certificate check after the handshake.
    Certificate,
    /// The `hello` exchange.
    Handshake,
    /// A welcomed session ended abnormally.
    Session,
}

/// The last connection failure of a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionError {
    /// When, RFC 3339 UTC.
    pub at: String,
    /// Where.
    pub stage: ErrorStage,
    /// Why, safe to show to anyone who can view the host.
    pub reason: String,
}

/// A connection failure that could not be tied to a host, such as a TLS handshake without a
/// certificate this server issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnattributedError {
    /// When, RFC 3339 UTC.
    pub at: String,
    /// The TCP peer.
    pub peer: IpAddr,
    /// Why.
    pub reason: String,
}

#[derive(Debug, Default)]
struct Registry {
    sessions: HashMap<String, Arc<SessionHandle>>,
    errors: HashMap<String, (u64, ConnectionError)>,
    error_seq: u64,
    unattributed: VecDeque<UnattributedError>,
    last_seen: HashMap<String, Instant>,
}

type InboundSenders = HashMap<InboundKind, Vec<mpsc::Sender<Arc<Inbound>>>>;

/// Live Woven sessions and their routing.
#[derive(Debug)]
pub struct WovenHub {
    db: Db,
    events: Arc<EventBus>,
    registry: Mutex<Registry>,
    inbound: Mutex<InboundSenders>,
    presence: broadcast::Sender<PresenceChange>,
    config: Mutex<Arc<HubConfig>>,
    next_session: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn clip(reason: &str) -> String {
    reason.chars().take(MAX_REASON_CHARS).collect()
}

impl WovenHub {
    /// A hub that writes presence to `db` and publishes it on `events`.
    pub fn new(db: Db, events: Arc<EventBus>) -> Self {
        Self {
            db,
            events,
            registry: Mutex::default(),
            inbound: Mutex::default(),
            presence: broadcast::channel(PRESENCE_BUFFER).0,
            config: Mutex::new(Arc::new(HubConfig::default())),
            next_session: AtomicU64::new(1),
        }
    }

    /// The limits and policy new sessions follow.
    pub fn config(&self) -> Arc<HubConfig> {
        Arc::clone(&lock(&self.config))
    }

    /// Replace the limits and policy; sessions already running keep theirs.
    pub fn set_config(&self, config: HubConfig) {
        *lock(&self.config) = Arc::new(config);
    }

    /// Whether `host_id` has a live session.
    pub fn is_online(&self, host_id: &str) -> bool {
        lock(&self.registry).sessions.contains_key(host_id)
    }

    /// The live session of `host_id`.
    pub fn presence(&self, host_id: &str) -> Option<Presence> {
        lock(&self.registry)
            .sessions
            .get(host_id)
            .map(|s| s.presence())
    }

    /// Hosts with a live session.
    pub fn online_hosts(&self) -> Vec<String> {
        lock(&self.registry).sessions.keys().cloned().collect()
    }

    fn session(&self, host_id: &str) -> Option<Arc<SessionHandle>> {
        lock(&self.registry).sessions.get(host_id).cloned()
    }

    fn check_outbound(out: &Outbound) -> Result<(), SendError> {
        match &out.body {
            Body::Command(_) | Body::Busy(_) => Ok(out.body.validate()?),
            _ => Err(SendError::NotServerMessage),
        }
    }

    /// Queue `out` on the session of `host_id`, waiting while the queue is full. A queue that
    /// stays full for the stall limit closes the session.
    pub async fn send(&self, host_id: &str, out: Outbound) -> Result<(), SendError> {
        Self::check_outbound(&out)?;
        let session = self.session(host_id).ok_or(SendError::NotConnected)?;
        session.queue(out).await
    }

    /// Queue `out` on the session of `host_id` without waiting. A full queue is
    /// [`SendError::Backpressure`] but does not close the session.
    pub fn try_send(&self, host_id: &str, out: Outbound) -> Result<(), SendError> {
        Self::check_outbound(&out)?;
        let session = self.session(host_id).ok_or(SendError::NotConnected)?;
        session.try_queue(out)
    }

    /// Close the live session of `host_id`, if any; `true` when there was one.
    pub fn disconnect(&self, host_id: &str, reason: CloseReason) -> bool {
        match self.session(host_id) {
            Some(session) => {
                session.close(reason);
                true
            }
            None => false,
        }
    }

    /// Close every live session.
    pub fn close_all(&self, reason: CloseReason) {
        let sessions: Vec<_> = lock(&self.registry).sessions.values().cloned().collect();
        for session in sessions {
            session.close(reason);
        }
    }

    /// Receive every inbound frame of `kind`. Several handlers may subscribe to one kind;
    /// each gets every frame. Drop the receiver to unsubscribe. A frame is receipted to
    /// Woven only after every subscriber dropped it, so a subscriber reads promptly and drops
    /// each frame once handled (see [`Inbound`]).
    pub fn subscribe_inbound(&self, kind: InboundKind) -> mpsc::Receiver<Arc<Inbound>> {
        let (tx, rx) = mpsc::channel(INBOUND_QUEUE);
        let mut inbound = lock(&self.inbound);
        let senders = inbound.entry(kind).or_default();
        senders.retain(|s| !s.is_closed());
        senders.push(tx);
        rx
    }

    /// Sessions starting and ending, for modules that act on connect such as dispatch.
    pub fn subscribe_presence(&self) -> broadcast::Receiver<PresenceChange> {
        self.presence.subscribe()
    }

    /// The last connection failure of `host_id`.
    pub fn last_error(&self, host_id: &str) -> Option<ConnectionError> {
        lock(&self.registry)
            .errors
            .get(host_id)
            .map(|(_, e)| e.clone())
    }

    /// Recent connection failures that could not be tied to a host, oldest first.
    pub fn unattributed_errors(&self) -> Vec<UnattributedError> {
        lock(&self.registry).unattributed.iter().cloned().collect()
    }

    /// Record a connection failure of `host_id`.
    pub(super) fn record_error(&self, host_id: &str, stage: ErrorStage, reason: &str) {
        let error = ConnectionError {
            at: timestamp(now()),
            stage,
            reason: clip(reason),
        };
        let mut registry = lock(&self.registry);
        if registry.errors.len() >= MAX_ERROR_HOSTS && !registry.errors.contains_key(host_id) {
            let oldest = registry
                .errors
                .iter()
                .min_by_key(|(_, (seq, _))| *seq)
                .map(|(id, _)| id.clone());
            if let Some(oldest) = oldest {
                registry.errors.remove(&oldest);
            }
        }
        registry.error_seq += 1;
        let seq = registry.error_seq;
        registry.errors.insert(host_id.to_owned(), (seq, error));
    }

    /// Record a connection failure from `peer` that names no host.
    pub(super) fn record_unattributed(&self, peer: IpAddr, reason: &str) {
        let mut registry = lock(&self.registry);
        if registry.unattributed.len() >= MAX_UNATTRIBUTED {
            registry.unattributed.pop_front();
        }
        registry.unattributed.push_back(UnattributedError {
            at: timestamp(now()),
            peer,
            reason: clip(reason),
        });
    }

    pub(super) fn next_session_id(&self) -> u64 {
        self.next_session.fetch_add(1, Ordering::Relaxed)
    }

    /// Make `session` the live session of its host, closing the one it replaces, and
    /// announce it.
    pub(super) fn register(&self, session: &Arc<SessionHandle>) {
        let previous = lock(&self.registry)
            .sessions
            .insert(session.host_id().to_owned(), Arc::clone(session));
        if let Some(previous) = previous {
            previous.close(CloseReason::Replaced);
        }
        self.announce(session.host_id(), session.id(), true, None);
    }

    /// Remove `session` if it is still its host's live session and announce the end; `false`
    /// when a newer session had replaced it.
    pub(super) fn unregister(&self, session: &SessionHandle, reason: CloseReason) -> bool {
        let removed = {
            let mut registry = lock(&self.registry);
            let current = registry
                .sessions
                .get(session.host_id())
                .is_some_and(|s| s.id() == session.id());
            if current {
                registry.sessions.remove(session.host_id());
            }
            current
        };
        if reason.is_fault() {
            self.record_error(session.host_id(), ErrorStage::Session, reason.as_str());
        }
        if removed {
            self.announce(
                session.host_id(),
                session.id(),
                false,
                Some(reason.as_str()),
            );
        }
        removed
    }

    fn announce(&self, host_id: &str, session_id: u64, online: bool, reason: Option<&'static str>) {
        let payload = EventPayload::HostPresence {
            online,
            at: timestamp(now()),
            reason: reason.map(str::to_owned),
        };
        if let Err(error) = self.events.publish(&Topic::host(host_id), payload) {
            tracing::debug!(%error, host = %host_id, "cannot publish host presence");
        }
        let _ = self.presence.send(PresenceChange {
            host_id: host_id.to_owned(),
            session_id,
            online,
            reason,
        });
    }

    /// Hand `inbound` to every handler of `kind`; `Err` when one did not take it within
    /// `stall`.
    pub(super) async fn dispatch(
        &self,
        kind: InboundKind,
        inbound: Arc<Inbound>,
        stall: Duration,
    ) -> Result<(), ()> {
        let senders: Vec<_> = {
            let mut handlers = lock(&self.inbound);
            match handlers.get_mut(&kind) {
                Some(senders) => {
                    senders.retain(|s| !s.is_closed());
                    senders.clone()
                }
                None => return Ok(()),
            }
        };
        for sender in senders {
            // A handler that went away between the snapshot and the send is skipped.
            if tokio::time::timeout(stall, sender.send(Arc::clone(&inbound)))
                .await
                .is_err()
            {
                // A handler never got the frame, so it must not be receipted.
                inbound.withhold();
                return Err(());
            }
        }
        Ok(())
    }

    /// Write `hosts.last_seen_at` for `host_id` unless it was written less than
    /// [`LAST_SEEN_INTERVAL`] ago.
    pub(super) async fn touch_last_seen(&self, host_id: &str) {
        {
            let mut registry = lock(&self.registry);
            let at = Instant::now();
            if registry
                .last_seen
                .get(host_id)
                .is_some_and(|last| at.duration_since(*last) < LAST_SEEN_INTERVAL)
            {
                return;
            }
            registry.last_seen.insert(host_id.to_owned(), at);
        }
        match SqlHostRepo::new(self.db.clone())
            .set_last_seen(host_id, &timestamp(now()))
            .await
        {
            Ok(()) | Err(DbError::NotFound) => {}
            Err(error) => {
                tracing::warn!(%error, host = %host_id, "cannot record when a host was last seen");
            }
        }
    }

    /// Check every live session's certificate and host again and close those no longer
    /// admitted.
    pub async fn recheck(&self) {
        let sessions: Vec<_> = lock(&self.registry).sessions.values().cloned().collect();
        for session in sessions {
            if let Err(rejection) = authenticate_peer(&self.db, session.certificate(), now()).await
                && let Some(reason) = CloseReason::for_rejection(rejection)
            {
                session.close(reason);
            }
        }
    }

    /// Close sessions of revoked hosts as they are announced, re-check every session
    /// periodically and after missed announcements, until `shutdown` fires.
    pub async fn watch(
        self: Arc<Self>,
        mut revocations: broadcast::Receiver<String>,
        shutdown: CancellationToken,
    ) {
        let mut recheck = tokio::time::interval(RECHECK_INTERVAL);
        recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        recheck.tick().await;
        let mut announcements = true;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                revoked = revocations.recv(), if announcements => match revoked {
                    Ok(host_id) => {
                        self.disconnect(&host_id, CloseReason::Revoked);
                        lock(&self.registry).last_seen.remove(&host_id);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => self.recheck().await,
                    Err(broadcast::error::RecvError::Closed) => announcements = false,
                },
                _ = recheck.tick() => self.recheck().await,
            }
        }
    }

    /// Wait until no session is registered, for at most `limit`.
    pub async fn drain(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while !lock(&self.registry).sessions.is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use super::*;

    fn hello(min: u16, max: u16, version: &str) -> Hello {
        Hello {
            woven_version: version.into(),
            protocol_min: min,
            protocol_max: max,
            os: "linux".into(),
            arch: "x86_64".into(),
            hostname: "box".into(),
            capabilities: Vec::new(),
            update_outcome: None,
            failed_versions: Vec::new(),
        }
    }

    #[test]
    fn default_negotiation_matches_the_protocol_crate() {
        let config = HubConfig::default();
        for (min, max) in [(1, 1), (1, 5), (0, 1), (3, 2), (PROTOCOL_VERSION + 1, 9)] {
            assert_eq!(
                config.negotiate(&hello(min, max, "0.1.0")),
                gw_protocol::version::negotiate(min, max),
                "{min}..={max}"
            );
        }
    }

    #[test]
    fn old_protocols_and_releases_must_update() {
        let config = HubConfig {
            protocol_min: 2,
            protocol_max: 3,
            min_woven_version: "1.2.0".into(),
            ..HubConfig::default()
        };
        let update = Err(Reject {
            reason: RejectReason::UpdateRequired {
                min_version: "1.2.0".into(),
            },
        });
        assert_eq!(config.negotiate(&hello(1, 1, "1.2.0")), update);
        assert_eq!(config.negotiate(&hello(1, 2, "1.2.0-rc.1")), update);
        assert_eq!(config.negotiate(&hello(1, 9, "1.2.0")), Ok(3));
        assert_eq!(
            config
                .negotiate(&hello(4, 4, "2.0.0"))
                .map_err(|r| r.reason),
            Err(RejectReason::Unsupported)
        );
    }

    #[test]
    fn semver_precedence() {
        let cases = [
            ("1.0.0", "1.0.0", Ordering::Equal),
            ("1.0.0+build", "1.0.0", Ordering::Equal),
            ("1.0.0-alpha", "1.0.0", Ordering::Less),
            ("1.0.0-alpha", "1.0.0-alpha.1", Ordering::Less),
            ("1.0.0-alpha.1", "1.0.0-alpha.beta", Ordering::Less),
            ("1.0.0-beta.2", "1.0.0-beta.11", Ordering::Less),
            ("1.0.0-rc.1", "1.0.0-beta", Ordering::Greater),
            ("1.10.0", "1.9.9", Ordering::Greater),
            ("0.0.1", "0.0.0", Ordering::Greater),
        ];
        for (a, b, expected) in cases {
            assert_eq!(semver_cmp(a, b), Some(expected), "{a} vs {b}");
        }
        assert_eq!(semver_cmp("x", "1.0.0"), None);
    }

    #[test]
    fn only_server_messages_are_sent() {
        let busy = Body::Busy(gw_protocol::event::Busy {
            reason: gw_protocol::event::BusyReason::Maintenance,
            retry_after_secs: 5,
        });
        assert_eq!(WovenHub::check_outbound(&Outbound::new(busy)), Ok(()));
        let ack = Body::Ack(gw_protocol::event::Ack {
            command_id: Uuid::nil(),
        });
        assert_eq!(
            WovenHub::check_outbound(&Outbound::new(ack)),
            Err(SendError::NotServerMessage)
        );
    }

    #[test]
    fn inbound_kinds_cover_woven_messages_only() {
        let heartbeat = Body::Heartbeat(gw_protocol::event::Heartbeat {
            running: Vec::new(),
        });
        assert_eq!(InboundKind::of(&heartbeat), Some(InboundKind::Heartbeat));
        let hello = Body::Hello(hello(PROTOCOL_VERSION, PROTOCOL_VERSION, "0.1.0"));
        assert_eq!(InboundKind::of(&hello), None);
    }
}
