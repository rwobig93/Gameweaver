//! One Woven WebSocket session: the `hello` exchange, the read loop with heartbeat deadline,
//! rate limit and handler dispatch, and the write loop that drains the outbound queue.
//!
//! The reader and writer run as separate tasks so a slow handler never stops frames to Woven
//! and a slow socket never stops inbound processing. Either side ends the session through
//! [`SessionHandle::close`]; the first reason wins and decides the close frame.

use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use gw_protocol::envelope::{Body, Envelope, Hello, Reject, RejectReason, Welcome};
use rustls::pki_types::CertificateDer;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::hosts::{PeerRejection, WovenPeer, authenticate_peer};
use super::hub::{
    ErrorStage, HubConfig, Inbound, InboundKind, Outbound, Presence, SendError, WovenHub,
};
use crate::app::AppState;
use crate::auth::{now, timestamp};

/// Time allowed to write the closing frames.
const CLOSE_WRITE: Duration = Duration::from_secs(2);

/// WebSocket close codes the server sends to Woven.
pub mod close_code {
    /// Normal closure: the session was replaced or ended by the server.
    pub const NORMAL: u16 = 1000;
    /// The server is shutting down; reconnect later.
    pub const GOING_AWAY: u16 = 1001;
    /// Woven broke the protocol, a limit or its admission; see the reason text.
    pub const POLICY: u16 = 1008;
    /// The server could not keep up; reconnect with backoff.
    pub const TRY_AGAIN_LATER: u16 = 1013;
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// A newer connection of the same host took over.
    Replaced,
    /// The host was disabled or removed, or its certificate revoked.
    Revoked,
    /// The certificate expired or is no longer known.
    CertificateInvalid,
    /// Woven missed its heartbeats.
    HeartbeatTimeout,
    /// Frames to Woven could not be queued or written within the stall limit.
    OutboundStalled,
    /// Woven sent faster than the inbound rate limit for too long.
    RateLimited,
    /// Woven sent binary frames or too many malformed or misdirected frames.
    ProtocolViolation,
    /// An inbound handler did not keep up.
    HandlerStalled,
    /// The server is shutting down.
    Shutdown,
    /// The server ended the session on request.
    Disconnected,
    /// Woven closed the connection.
    PeerClosed,
    /// The connection failed.
    ConnectionLost,
}

impl CloseReason {
    /// Text for logs, diagnostics, presence events and the close frame.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Replaced => "replaced by a newer connection",
            Self::Revoked => "host revoked",
            Self::CertificateInvalid => "certificate no longer valid",
            Self::HeartbeatTimeout => "heartbeat timeout",
            Self::OutboundStalled => "outbound queue stalled",
            Self::RateLimited => "inbound rate limit exceeded",
            Self::ProtocolViolation => "protocol violation",
            Self::HandlerStalled => "server busy",
            Self::Shutdown => "server shutting down",
            Self::Disconnected => "disconnected by the server",
            Self::PeerClosed => "closed by Woven",
            Self::ConnectionLost => "connection lost",
        }
    }

    /// The close code sent to Woven.
    pub const fn code(self) -> u16 {
        match self {
            Self::Replaced | Self::Disconnected | Self::PeerClosed | Self::ConnectionLost => {
                close_code::NORMAL
            }
            Self::Shutdown => close_code::GOING_AWAY,
            Self::Revoked
            | Self::CertificateInvalid
            | Self::HeartbeatTimeout
            | Self::RateLimited
            | Self::ProtocolViolation => close_code::POLICY,
            Self::OutboundStalled | Self::HandlerStalled => close_code::TRY_AGAIN_LATER,
        }
    }

    /// Whether the end is a failure worth showing as the host's last connection error.
    pub const fn is_fault(self) -> bool {
        !matches!(
            self,
            Self::Replaced | Self::Shutdown | Self::Disconnected | Self::PeerClosed
        )
    }

    /// Whether the connection can still carry a close frame.
    const fn writes_close(self) -> bool {
        !matches!(self, Self::PeerClosed | Self::ConnectionLost)
    }

    /// The reason to close a session whose peer check now fails; `None` when the check could
    /// not run.
    pub fn for_rejection(rejection: PeerRejection) -> Option<Self> {
        match rejection {
            PeerRejection::Revoked | PeerRejection::Disabled => Some(Self::Revoked),
            PeerRejection::Unknown | PeerRejection::Expired => Some(Self::CertificateInvalid),
            PeerRejection::Unavailable => None,
        }
    }
}

/// Who the listener admitted to the WebSocket.
#[derive(Debug, Clone)]
pub enum Admission {
    /// A certificate that maps to an enabled host.
    Peer {
        /// The host and certificate serial.
        peer: WovenPeer,
        /// The leaf certificate, for re-checks during the session.
        certificate: CertificateDer<'static>,
    },
    /// A certificate of this CA whose host is disabled or revoked; it is told so.
    Revoked {
        /// The host named by the certificate.
        host_id: String,
    },
}

impl Admission {
    fn host_id(&self) -> &str {
        match self {
            Self::Peer { peer, .. } => &peer.host_id,
            Self::Revoked { host_id } => host_id,
        }
    }
}

/// The hub's handle on a live session.
#[derive(Debug)]
pub struct SessionHandle {
    id: u64,
    host_id: String,
    certificate: CertificateDer<'static>,
    remote: IpAddr,
    connected_at: String,
    protocol: u16,
    hello: Arc<Hello>,
    tx: mpsc::Sender<Outbound>,
    stall: Duration,
    closed: CancellationToken,
    reason: Mutex<Option<CloseReason>>,
}

impl SessionHandle {
    /// Session id.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The host.
    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub(super) fn certificate(&self) -> &[u8] {
        self.certificate.as_ref()
    }

    pub(super) fn presence(&self) -> Presence {
        Presence {
            session_id: self.id,
            connected_at: self.connected_at.clone(),
            protocol: self.protocol,
            hello: Arc::clone(&self.hello),
            remote: self.remote,
        }
    }

    /// End the session; the first reason given is kept.
    pub fn close(&self, reason: CloseReason) {
        self.reason
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(reason);
        self.closed.cancel();
    }

    fn reason(&self) -> Option<CloseReason> {
        *self.reason.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) async fn queue(&self, out: Outbound) -> Result<(), SendError> {
        match self.tx.send_timeout(out, self.stall).await {
            Ok(()) => Ok(()),
            Err(mpsc::error::SendTimeoutError::Timeout(_)) => {
                self.close(CloseReason::OutboundStalled);
                Err(SendError::Backpressure)
            }
            Err(mpsc::error::SendTimeoutError::Closed(_)) => Err(SendError::NotConnected),
        }
    }

    pub(super) fn try_queue(&self, out: Outbound) -> Result<(), SendError> {
        self.tx.try_send(out).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => SendError::Backpressure,
            mpsc::error::TrySendError::Closed(_) => SendError::NotConnected,
        })
    }
}

type Sink = SplitSink<WebSocket, Message>;
type Stream = SplitStream<WebSocket>;

fn now_millis() -> i64 {
    i64::try_from(now().unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

fn frame(v: u16, seq: u64, out: Outbound) -> Option<Message> {
    let envelope = Envelope {
        v,
        id: out.id,
        correlation_id: out.correlation_id,
        seq,
        sent_at: now_millis(),
        body: out.body,
    };
    match envelope.encode() {
        Ok(text) => Some(Message::Text(text.into())),
        Err(error) => {
            tracing::warn!(%error, "dropping a frame for Woven that does not encode");
            None
        }
    }
}

async fn send_close(sink: &mut Sink, code: u16, reason: &'static str) {
    let close = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    let _ = timeout(CLOSE_WRITE, sink.send(close)).await;
}

/// How the wait for `hello` ended without one.
enum NoHello {
    /// The connection closed or failed.
    Gone,
    /// Nothing arrived in time.
    Timeout,
    /// The server is shutting down.
    Shutdown,
    /// A frame arrived that is not a valid `hello`; the id is known when it parsed.
    Invalid(Option<Uuid>),
}

async fn first_frame(
    stream: &mut Stream,
    limit: Duration,
    shutdown: &CancellationToken,
) -> Result<(Uuid, Hello), NoHello> {
    let deadline = Instant::now() + limit;
    loop {
        let message = tokio::select! {
            () = shutdown.cancelled() => return Err(NoHello::Shutdown),
            () = tokio::time::sleep_until(deadline) => return Err(NoHello::Timeout),
            message = stream.next() => message,
        };
        match message {
            Some(Ok(Message::Text(text))) => {
                return match Envelope::decode(text.as_str()) {
                    Ok(Envelope {
                        id,
                        body: Body::Hello(hello),
                        ..
                    }) => Ok((id, hello)),
                    Ok(envelope) => Err(NoHello::Invalid(Some(envelope.id))),
                    Err(_) => Err(NoHello::Invalid(None)),
                };
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Binary(_))) => return Err(NoHello::Invalid(None)),
            Some(Ok(Message::Close(_)) | Err(_)) | None => return Err(NoHello::Gone),
        }
    }
}

fn reject_text(reason: &RejectReason) -> String {
    match reason {
        RejectReason::UpdateRequired { min_version } => {
            format!("rejected: Woven must update to {min_version} or later")
        }
        RejectReason::Revoked => "rejected: host revoked".to_owned(),
        RejectReason::Unsupported => "rejected: unsupported protocol or hello".to_owned(),
    }
}

/// Answer `hello` with a rejection and close.
async fn reject(
    sink: &mut Sink,
    hub: &WovenHub,
    config: &HubConfig,
    host_id: &str,
    hello_id: Option<Uuid>,
    reason: RejectReason,
) {
    hub.record_error(host_id, ErrorStage::Handshake, &reject_text(&reason));
    let mut out = Outbound::new(Body::Reject(Reject {
        reason: reason.clone(),
    }));
    out.correlation_id = hello_id;
    if let Some(message) = frame(config.protocol_max, 1, out) {
        let _ = timeout(CLOSE_WRITE, sink.send(message)).await;
    }
    let code = if matches!(reason, RejectReason::Revoked) {
        close_code::POLICY
    } else {
        close_code::NORMAL
    };
    send_close(sink, code, "rejected").await;
}

/// Run the session of an upgraded connection until it ends.
pub(super) async fn run(state: AppState, socket: WebSocket, admission: Admission, remote: IpAddr) {
    let Ok(woven) = state.woven() else {
        return;
    };
    let hub = Arc::clone(woven.hub());
    let config = hub.config();
    let (mut sink, mut stream) = socket.split();
    let host_id = admission.host_id().to_owned();
    let (hello_id, hello) =
        match first_frame(&mut stream, config.hello_timeout, &state.shutdown).await {
            Ok(first) => first,
            Err(NoHello::Gone) => {
                hub.record_error(&host_id, ErrorStage::Handshake, "closed before hello");
                return;
            }
            Err(NoHello::Shutdown) => {
                send_close(&mut sink, close_code::GOING_AWAY, "server shutting down").await;
                return;
            }
            Err(NoHello::Timeout) => {
                hub.record_error(&host_id, ErrorStage::Handshake, "no hello in time");
                send_close(&mut sink, close_code::POLICY, "hello timeout").await;
                return;
            }
            Err(NoHello::Invalid(id)) => {
                let reason = if matches!(admission, Admission::Revoked { .. }) {
                    RejectReason::Revoked
                } else {
                    RejectReason::Unsupported
                };
                reject(&mut sink, &hub, &config, &host_id, id, reason).await;
                return;
            }
        };
    let (peer, certificate) = match admission {
        Admission::Peer { peer, certificate } => (peer, certificate),
        Admission::Revoked { .. } => {
            reject(
                &mut sink,
                &hub,
                &config,
                &host_id,
                Some(hello_id),
                RejectReason::Revoked,
            )
            .await;
            return;
        }
    };
    let protocol = match config.negotiate(&hello) {
        Ok(protocol) => protocol,
        Err(refusal) => {
            reject(
                &mut sink,
                &hub,
                &config,
                &host_id,
                Some(hello_id),
                refusal.reason,
            )
            .await;
            return;
        }
    };
    let Ok(host_uuid) = Uuid::parse_str(&peer.host_id) else {
        tracing::error!(host = %peer.host_id, "host id is not a UUID");
        reject(
            &mut sink,
            &hub,
            &config,
            &host_id,
            Some(hello_id),
            RejectReason::Unsupported,
        )
        .await;
        return;
    };
    let welcome = Outbound::new(Body::Welcome(Welcome {
        protocol,
        server_version: env!("CARGO_PKG_VERSION").to_owned(),
        heartbeat_secs: config.heartbeat_secs,
        host_id: host_uuid,
        db_restored_since_last_session: false,
    }))
    .reply_to(hello_id);
    let (tx, rx) = mpsc::channel(config.outbound_queue.max(1));
    // Queued before the session is visible, so it precedes every frame other modules send.
    if tx.try_send(welcome).is_err() {
        return;
    }
    let handle = Arc::new(SessionHandle {
        id: hub.next_session_id(),
        host_id: peer.host_id,
        certificate,
        remote,
        connected_at: timestamp(now()),
        protocol,
        hello: Arc::new(hello),
        tx,
        stall: config.stall_limit,
        closed: CancellationToken::new(),
        reason: Mutex::new(None),
    });
    hub.register(&handle);
    tracing::info!(host = %handle.host_id, session = handle.id, %remote, "woven session started");
    let writer = tokio::spawn(write_loop(sink, rx, Arc::clone(&handle)));
    // A revocation announced between the listener's check and the registration has found no
    // session to close, so the host is checked once more now that it is registered.
    if let Ok(db) = state.db()
        && let Err(rejection) = authenticate_peer(db, handle.certificate(), now()).await
        && let Some(reason) = CloseReason::for_rejection(rejection)
    {
        handle.close(reason);
    }
    hub.touch_last_seen(&handle.host_id).await;
    let reason = read_loop(&mut stream, &hub, &handle, &config, &state.shutdown).await;
    handle.close(reason);
    let reason = handle.reason().unwrap_or(reason);
    hub.unregister(&handle, reason);
    let _ = writer.await;
    hub.touch_last_seen(&handle.host_id).await;
    tracing::info!(host = %handle.host_id, session = handle.id, reason = reason.as_str(), "woven session ended");
}

async fn write_loop(mut sink: Sink, mut rx: mpsc::Receiver<Outbound>, handle: Arc<SessionHandle>) {
    let mut seq = 0u64;
    loop {
        let out = tokio::select! {
            biased;
            () = handle.closed.cancelled() => break,
            out = rx.recv() => match out {
                Some(out) => out,
                None => break,
            },
        };
        seq += 1;
        let Some(message) = frame(handle.protocol, seq, out) else {
            continue;
        };
        match timeout(handle.stall, sink.send(message)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                handle.close(CloseReason::ConnectionLost);
                break;
            }
            Err(_) => {
                handle.close(CloseReason::OutboundStalled);
                break;
            }
        }
    }
    let reason = handle.reason().unwrap_or(CloseReason::ConnectionLost);
    if !reason.writes_close() {
        return;
    }
    if reason == CloseReason::Revoked {
        let revoked = Outbound::new(Body::Reject(Reject {
            reason: RejectReason::Revoked,
        }));
        if let Some(message) = frame(handle.protocol, seq + 1, revoked) {
            let _ = timeout(CLOSE_WRITE, sink.send(message)).await;
        }
    }
    send_close(&mut sink, reason.code(), reason.as_str()).await;
}

/// Inbound rate limit: a token bucket that throttles a session above its rate and reports
/// how long it has been throttled without pause.
#[derive(Debug)]
struct TokenBucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    at: Instant,
    throttled_since: Option<Instant>,
}

impl TokenBucket {
    fn new(rate: u32, burst: u32, at: Instant) -> Self {
        let burst = f64::from(burst.max(1));
        Self {
            rate: f64::from(rate.max(1)),
            burst,
            tokens: burst,
            at,
            throttled_since: None,
        }
    }

    /// Take a token at `at`; the wait before the frame may be processed when none is left.
    fn take(&mut self, at: Instant) -> Option<Duration> {
        let elapsed = at.saturating_duration_since(self.at).as_secs_f64();
        self.at = at;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            self.throttled_since = None;
            return None;
        }
        self.throttled_since.get_or_insert(at);
        let wait = (1.0 - self.tokens) / self.rate;
        self.tokens -= 1.0;
        Some(Duration::from_secs_f64(wait))
    }

    fn throttled_for(&self, at: Instant) -> Duration {
        self.throttled_since
            .map_or(Duration::ZERO, |since| at.saturating_duration_since(since))
    }
}

async fn read_loop(
    stream: &mut Stream,
    hub: &WovenHub,
    handle: &SessionHandle,
    config: &HubConfig,
    shutdown: &CancellationToken,
) -> CloseReason {
    let window = config.heartbeat_window();
    let deadline = tokio::time::sleep(window);
    tokio::pin!(deadline);
    let mut bucket = TokenBucket::new(config.inbound_rate, config.inbound_burst, Instant::now());
    let mut bad_frames = 0u32;
    loop {
        let message = tokio::select! {
            biased;
            () = handle.closed.cancelled() => return handle.reason().unwrap_or(CloseReason::Disconnected),
            () = shutdown.cancelled() => return CloseReason::Shutdown,
            () = &mut deadline => return CloseReason::HeartbeatTimeout,
            message = stream.next() => message,
        };
        let Some(Ok(message)) = message else {
            return CloseReason::ConnectionLost;
        };
        let at = Instant::now();
        if let Some(wait) = bucket.take(at) {
            if bucket.throttled_for(at) > config.abuse_after {
                return CloseReason::RateLimited;
            }
            tokio::select! {
                biased;
                () = handle.closed.cancelled() => return handle.reason().unwrap_or(CloseReason::Disconnected),
                () = shutdown.cancelled() => return CloseReason::Shutdown,
                () = sleep(wait) => {}
            }
        }
        let text = match message {
            Message::Text(text) => text,
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Binary(_) => return CloseReason::ProtocolViolation,
            Message::Close(_) => return CloseReason::PeerClosed,
        };
        let decoded = Envelope::decode(text.as_str());
        let Some((kind, envelope)) = decoded
            .ok()
            .and_then(|e| InboundKind::of(&e.body).map(|kind| (kind, e)))
        else {
            // Frame contents are not logged: they can carry console output or file data.
            bad_frames += 1;
            tracing::debug!(host = %handle.host_id, "dropping a malformed or misdirected frame from Woven");
            if bad_frames > config.max_bad_frames {
                return CloseReason::ProtocolViolation;
            }
            continue;
        };
        if kind == InboundKind::Heartbeat {
            deadline.as_mut().reset(Instant::now() + window);
            hub.touch_last_seen(&handle.host_id).await;
        }
        let inbound = Arc::new(Inbound {
            host_id: handle.host_id.clone(),
            session_id: handle.id,
            envelope,
        });
        if hub
            .dispatch(kind, inbound, config.stall_limit)
            .await
            .is_err()
        {
            return CloseReason::HandlerStalled;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_allows_a_burst_then_throttles_to_the_rate() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new(10, 5, start);
        for _ in 0..5 {
            assert_eq!(bucket.take(start), None);
        }
        let wait = bucket.take(start).unwrap();
        assert!(wait <= Duration::from_millis(100), "{wait:?}");
        assert_eq!(
            bucket.throttled_for(start + Duration::from_secs(3)),
            Duration::from_secs(3)
        );
        // A pause long enough to refill ends the throttled stretch.
        assert_eq!(bucket.take(start + Duration::from_secs(1)), None);
        assert_eq!(
            bucket.throttled_for(start + Duration::from_secs(2)),
            Duration::ZERO
        );
    }

    #[test]
    fn close_reasons_map_to_codes_and_faults() {
        assert_eq!(CloseReason::Shutdown.code(), close_code::GOING_AWAY);
        assert_eq!(CloseReason::HeartbeatTimeout.code(), close_code::POLICY);
        assert_eq!(
            CloseReason::HandlerStalled.code(),
            close_code::TRY_AGAIN_LATER
        );
        assert!(CloseReason::HeartbeatTimeout.is_fault());
        assert!(!CloseReason::Replaced.is_fault());
        assert_eq!(
            CloseReason::for_rejection(PeerRejection::Disabled),
            Some(CloseReason::Revoked)
        );
        assert_eq!(CloseReason::for_rejection(PeerRejection::Unavailable), None);
    }
}
