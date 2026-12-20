//! The persistent session with the server over `wss://<server>/woven/v1/ws`.
//!
//! [`start`] runs a supervisor task that loads the identity, opens TLS 1.3 with the client
//! certificate and the stored CA bundle as the only roots, says `hello`, and waits for
//! `welcome` or `reject`. While a session is up it sends `heartbeat` (with the running
//! command ids) and a WebSocket ping every interval, whatever else is happening; any frame
//! from the server, pongs included, proves the server is alive, and silence for
//! `missed_heartbeats` intervals ends the session.
//!
//! After a session ends or an attempt fails it waits with [`Backoff`] (reset once a session
//! lasted [`backoff::RESET_AFTER`]) and tries again. A `reject` of kind `revoked` ends the
//! supervisor for good; `update_required` is retried hourly. A renewal task replaces the
//! certificate when due and makes the session reconnect with it.
//!
//! The rest of Woven talks to the session through a [`ConnectionHandle`]:
//!
//! - [`ConnectionHandle::events`] delivers [`SessionEvent`]s: `Connected` with the `welcome`,
//!   every inbound `command` and `busy` frame tagged with its session, and `Disconnected`.
//! - [`FrameSender::send`] writes an `ack`, `progress`, `result` or `event` frame on the
//!   current session and resolves once the frame was written to the socket, telling which
//!   session carried it; while no session is up it fails with [`SendError::NotConnected`].
//!   Frames are paced below the server's inbound rate.
//! - [`FrameSender::set_running`] sets the command ids listed in every heartbeat.
//! - [`ConnectionHandle::state`] and the optional status file expose the connection state,
//!   which `gw-woven diagnose` prints.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use gw_protocol::envelope::{Body, Envelope, Hello, Reject, RejectReason, Welcome};
use gw_protocol::event::Heartbeat;
use gw_protocol::limits::{MAX_FRAME_BYTES, MAX_LIST_ITEMS};
use gw_protocol::listener::WS_PATH;
use gw_protocol::version::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, sleep, timeout};
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::backoff::{self, Backoff};
use super::renew::{self, Renewal};
use super::{ConnError, HostFacts, Identity, tls, unix_secs, woven_version};
use crate::keystore::Keystore;

/// File in the state directory where the service records its connection state.
pub const STATUS_FILE_NAME: &str = "connection.json";
/// Heartbeat interval used when the server does not ask for a shorter one.
pub const HEARTBEAT: Duration = Duration::from_secs(15);
/// Heartbeat intervals without any frame from the server before the session is dropped.
pub const MISSED_HEARTBEATS: u32 = 3;
/// Time to open TCP and TLS, and separately to complete the WebSocket upgrade.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Time the server has to answer `hello`.
pub const WELCOME_TIMEOUT: Duration = Duration::from_secs(10);
/// Wait between attempts while the server requires a newer Woven.
pub const UPDATE_RETRY: Duration = Duration::from_hours(1);
/// Wait after a failed renewal.
pub const RENEW_RETRY: Duration = Duration::from_mins(15);
/// Longest sleep of the renewal task before it re-reads the certificate.
pub const RENEW_CHECK: Duration = Duration::from_hours(1);
/// Frames per second sent from [`FrameSender`]; half the server's inbound limit, so a
/// replayed backlog never trips it.
pub const SEND_RATE: u32 = 100;
/// Time a single frame write may take.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Time allowed for the closing frame.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Frames waiting for the session.
const OUTGOING_QUEUE: usize = 256;
/// Session events waiting for the consumer.
const EVENT_QUEUE: usize = 256;
/// Unusable frames from the server tolerated per session.
const MAX_BAD_FRAMES: u32 = 16;
/// Longest server close reason kept, in characters.
const MAX_REASON_CHARS: usize = 120;

type Ws = WebSocketStream<TlsStream<TcpStream>>;
type Sink = SplitSink<Ws, Message>;
type Stream = SplitStream<Ws>;

/// Timing and limits of the connection.
#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    /// Longest heartbeat interval; the server's `heartbeat_secs` applies when shorter.
    pub heartbeat: Duration,
    /// Intervals without a frame from the server before the session is dropped.
    pub missed_heartbeats: u32,
    /// First reconnect delay ceiling.
    pub backoff_base: Duration,
    /// Largest reconnect delay ceiling.
    pub backoff_cap: Duration,
    /// A session lasting this long resets the backoff.
    pub reset_after: Duration,
    /// Limit for TCP plus TLS, and for the WebSocket upgrade.
    pub connect_timeout: Duration,
    /// Limit for the answer to `hello`.
    pub welcome_timeout: Duration,
    /// Wait between attempts while an update is required.
    pub update_retry: Duration,
    /// Wait after a failed renewal.
    pub renew_retry: Duration,
    /// Longest sleep of the renewal task.
    pub renew_check: Duration,
    /// Frames per second accepted from [`FrameSender`].
    pub send_rate: u32,
    /// Where the connection state is written for `diagnose`; `None` keeps it in memory.
    pub status_file: Option<PathBuf>,
    /// Optional features announced in `hello`.
    pub capabilities: Vec<String>,
    /// How the update helper's last attempt ended, mirrored in `hello`.
    pub update_outcome: Option<gw_protocol::envelope::UpdateOutcome>,
    /// Versions the update helper failed or rolled back, mirrored in `hello`.
    pub failed_versions: Vec<String>,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            heartbeat: HEARTBEAT,
            missed_heartbeats: MISSED_HEARTBEATS,
            backoff_base: backoff::BASE,
            backoff_cap: backoff::CAP,
            reset_after: backoff::RESET_AFTER,
            connect_timeout: CONNECT_TIMEOUT,
            welcome_timeout: WELCOME_TIMEOUT,
            update_retry: UPDATE_RETRY,
            renew_retry: RENEW_RETRY,
            renew_check: RENEW_CHECK,
            send_rate: SEND_RATE,
            status_file: None,
            capabilities: Vec::new(),
            update_outcome: None,
            failed_versions: Vec::new(),
        }
    }
}

/// A session the server welcomed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    /// Session number, counting up from 1 within this process.
    pub session: u64,
    /// The server's `welcome`.
    pub welcome: Welcome,
}

/// What the connection tells the rest of Woven.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// A session started; replay held results now.
    Connected(SessionInfo),
    /// A `command`, `busy` or `receipt` frame arrived on `session`.
    Frame {
        /// The session it arrived on.
        session: u64,
        /// The decoded, validated frame.
        envelope: Box<Envelope>,
    },
    /// The session ended.
    Disconnected {
        /// The session.
        session: u64,
        /// Why, for logs.
        reason: String,
    },
}

/// A frame written to the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delivery {
    /// The session that carried it.
    pub session: u64,
    /// The frame's envelope id.
    pub frame_id: Uuid,
}

/// Why a frame was not written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// No session is up; keep the frame and send it after the next `Connected`.
    #[error("not connected to the server")]
    NotConnected,
    /// The session ended before or while the frame was written; it may not have arrived.
    #[error("the session ended before the frame was written")]
    SessionEnded,
    /// Only `ack`, `progress`, `result` and `event` frames go through the sender.
    #[error("this message is not sent by Woven through the sender")]
    NotWovenMessage,
    /// The frame breaks a protocol limit and will never be sent.
    #[error("invalid frame: {0}")]
    Invalid(String),
}

/// How the connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionEnd {
    /// The stop token was cancelled.
    Stopped,
    /// The server revoked the host; Woven does not reconnect until it is enrolled again.
    Revoked,
}

/// The connection state, as published on [`ConnectionHandle::state`] and in the status file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnState {
    /// Not started yet.
    Starting,
    /// An attempt is in progress.
    Connecting {
        /// Attempt number since the last success.
        attempt: u32,
    },
    /// A session is up.
    Connected {
        /// The session number.
        session: u64,
        /// The server's release.
        server_version: String,
        /// The heartbeat interval in use, in seconds.
        heartbeat_secs: u64,
    },
    /// Waiting before the next attempt.
    Waiting {
        /// Failed attempts since the last success.
        attempt: u32,
        /// The delay ceiling, in milliseconds.
        ceiling_ms: u64,
        /// The drawn delay, in milliseconds.
        delay_ms: u64,
        /// Why the last attempt or session failed.
        reason: String,
    },
    /// The server requires a newer Woven; retried every `retry_secs`.
    UpdateRequired {
        /// The oldest release the server accepts.
        min_version: String,
        /// Seconds between attempts.
        retry_secs: u64,
    },
    /// The host was revoked; enroll it again.
    Revoked,
    /// Stopped.
    Stopped,
}

/// One status file record: the state and when it was entered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusRecord {
    /// Unix seconds when the state was entered.
    pub at: i64,
    /// The state.
    #[serde(flatten)]
    pub state: ConnState,
}

impl StatusRecord {
    /// Read the status file; `None` when it is missing or unreadable.
    pub fn read(path: &Path) -> Option<Self> {
        let text = std::fs::read(path).ok()?;
        serde_json::from_slice(&text).ok()
    }

    fn write(&self, path: &Path) -> std::io::Result<()> {
        let text = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, text)?;
        std::fs::rename(&temp, path)
    }
}

/// Sends frames on the current session. Cheap to clone.
#[derive(Debug, Clone)]
pub struct FrameSender {
    tx: mpsc::Sender<Outgoing>,
    running: Arc<watch::Sender<Vec<Uuid>>>,
    reconnect: Arc<Notify>,
}

impl FrameSender {
    /// Write `body` on the current session; resolves once it was written to the socket.
    pub async fn send(&self, body: Body) -> Result<Delivery, SendError> {
        self.send_frame(body, None).await
    }

    /// Like [`FrameSender::send`], marking the frame as the answer to frame `correlation_id`.
    pub async fn send_reply(
        &self,
        correlation_id: Uuid,
        body: Body,
    ) -> Result<Delivery, SendError> {
        self.send_frame(body, Some(correlation_id)).await
    }

    async fn send_frame(
        &self,
        body: Body,
        correlation_id: Option<Uuid>,
    ) -> Result<Delivery, SendError> {
        if !matches!(
            body,
            Body::Ack(_) | Body::Progress(_) | Body::Result(_) | Body::Event(_)
        ) {
            return Err(SendError::NotWovenMessage);
        }
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Outgoing {
                body,
                correlation_id,
                reply,
            })
            .await
            .map_err(|_| SendError::NotConnected)?;
        answer.await.unwrap_or(Err(SendError::SessionEnded))
    }

    /// Set the command ids listed in every heartbeat (at most 1024 are sent).
    pub fn set_running(&self, ids: Vec<Uuid>) {
        self.running.send_replace(ids);
    }

    /// End the current session and connect again at once, for example after the identity
    /// files changed.
    pub fn reconnect(&self) {
        self.reconnect.notify_one();
    }
}

/// The running connection.
#[derive(Debug)]
pub struct ConnectionHandle {
    /// Session events, in order.
    pub events: mpsc::Receiver<SessionEvent>,
    /// Sends frames on the current session.
    pub sender: FrameSender,
    /// The current state.
    pub state: watch::Receiver<ConnState>,
    /// The supervisor; ends after the stop token is cancelled or the host was revoked.
    pub task: JoinHandle<ConnectionEnd>,
}

#[derive(Debug)]
struct Outgoing {
    body: Body,
    correlation_id: Option<Uuid>,
    reply: oneshot::Sender<Result<Delivery, SendError>>,
}

/// Start the connection for the identity in `keystore`; it runs until `stop` is cancelled or
/// the host is revoked.
pub fn start(
    keystore: Arc<Keystore>,
    config: ConnectionConfig,
    stop: CancellationToken,
) -> ConnectionHandle {
    let (events_tx, events) = mpsc::channel(EVENT_QUEUE);
    let (tx, outgoing) = mpsc::channel(OUTGOING_QUEUE);
    let (running_tx, running) = watch::channel(Vec::new());
    let (state_tx, state) = watch::channel(ConnState::Starting);
    let reconnect = Arc::new(Notify::new());
    let supervisor = Supervisor {
        keystore,
        config,
        stop,
        events: events_tx,
        outgoing,
        running,
        reconnect: Arc::clone(&reconnect),
        state: state_tx,
        facts: HostFacts::current(),
        session_id: 0,
    };
    ConnectionHandle {
        events,
        sender: FrameSender {
            tx,
            running: Arc::new(running_tx),
            reconnect,
        },
        state,
        task: tokio::spawn(supervisor.run()),
    }
}

/// How one connection attempt ended.
enum Attempt {
    Stopped,
    Revoked,
    Reconnect,
    UpdateRequired(String),
    Failed {
        reason: String,
        connected_for: Option<Duration>,
    },
}

impl Attempt {
    fn failed(reason: impl Into<String>) -> Self {
        Self::Failed {
            reason: reason.into(),
            connected_for: None,
        }
    }
}

/// How a welcomed session ended.
enum SessionEnd {
    Stopped,
    Reconnect,
    Revoked,
    Lost(String),
}

struct Supervisor {
    keystore: Arc<Keystore>,
    config: ConnectionConfig,
    stop: CancellationToken,
    events: mpsc::Sender<SessionEvent>,
    outgoing: mpsc::Receiver<Outgoing>,
    running: watch::Receiver<Vec<Uuid>>,
    reconnect: Arc<Notify>,
    state: watch::Sender<ConnState>,
    facts: HostFacts,
    session_id: u64,
}

impl Supervisor {
    async fn run(mut self) -> ConnectionEnd {
        let keystore = Arc::clone(&self.keystore);
        match tokio::task::spawn_blocking(move || renew::recover(&keystore)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "cannot check for an interrupted renewal"),
            Err(error) => tracing::warn!(%error, "renewal recovery task failed"),
        }
        let renewals = self.stop.child_token();
        let renewer = tokio::spawn(renew_loop(
            Arc::clone(&self.keystore),
            self.config.clone(),
            renewals.clone(),
            Arc::clone(&self.reconnect),
        ));
        let end = self.supervise().await;
        renewals.cancel();
        let _ = renewer.await;
        self.publish(match end {
            ConnectionEnd::Stopped => ConnState::Stopped,
            ConnectionEnd::Revoked => ConnState::Revoked,
        });
        end
    }

    fn publish(&self, state: ConnState) {
        if let Some(path) = &self.config.status_file {
            let record = StatusRecord {
                at: unix_secs(SystemTime::now()),
                state: state.clone(),
            };
            if let Err(error) = record.write(path) {
                tracing::debug!(%error, path = %path.display(), "cannot write the connection status file");
            }
        }
        self.state.send_replace(state);
    }

    async fn supervise(&mut self) -> ConnectionEnd {
        let mut backoff = Backoff::new(self.config.backoff_base, self.config.backoff_cap);
        loop {
            if self.stop.is_cancelled() {
                return ConnectionEnd::Stopped;
            }
            self.publish(ConnState::Connecting {
                attempt: backoff.attempts() + 1,
            });
            let reason = match self.attempt().await {
                Attempt::Stopped => return ConnectionEnd::Stopped,
                Attempt::Revoked => {
                    tracing::error!(
                        "the server revoked this host; Woven stops connecting until it is enrolled again with a new token"
                    );
                    return ConnectionEnd::Revoked;
                }
                Attempt::Reconnect => {
                    backoff.reset();
                    continue;
                }
                Attempt::UpdateRequired(min_version) => {
                    tracing::warn!(
                        %min_version,
                        retry_secs = self.config.update_retry.as_secs(),
                        "the server requires a newer Woven; retrying later"
                    );
                    self.publish(ConnState::UpdateRequired {
                        min_version,
                        retry_secs: self.config.update_retry.as_secs(),
                    });
                    if !self.wait(self.config.update_retry).await {
                        return ConnectionEnd::Stopped;
                    }
                    continue;
                }
                Attempt::Failed {
                    reason,
                    connected_for,
                } => {
                    if connected_for.is_some_and(|up| up >= self.config.reset_after) {
                        backoff.reset();
                    }
                    reason
                }
            };
            let delay = backoff.next_delay();
            tracing::warn!(
                attempt = delay.attempt,
                delay_ms = delay.delay.as_millis(),
                reason = %reason,
                "no session with the server; retrying"
            );
            self.publish(ConnState::Waiting {
                attempt: delay.attempt,
                ceiling_ms: millis(delay.ceiling),
                delay_ms: millis(delay.delay),
                reason,
            });
            if !self.wait(delay.delay).await {
                return ConnectionEnd::Stopped;
            }
        }
    }

    /// Wait `delay` while no session is up, answering queued frames with `NotConnected`.
    /// `false` when stopped.
    async fn wait(&mut self, delay: Duration) -> bool {
        let until = sleep(delay);
        tokio::pin!(until);
        loop {
            tokio::select! {
                biased;
                () = self.stop.cancelled() => return false,
                () = self.reconnect.notified() => return true,
                () = &mut until => return true,
                Some(out) = self.outgoing.recv() => {
                    let _ = out.reply.send(Err(SendError::NotConnected));
                }
            }
        }
    }

    fn hello(&self) -> Hello {
        Hello {
            woven_version: woven_version(),
            protocol_min: MIN_PROTOCOL_VERSION,
            protocol_max: PROTOCOL_VERSION,
            os: self.facts.os.clone(),
            arch: self.facts.arch.clone(),
            hostname: self.facts.hostname.clone(),
            capabilities: self.config.capabilities.clone(),
            update_outcome: self.config.update_outcome.clone(),
            failed_versions: self.config.failed_versions.clone(),
        }
    }

    async fn attempt(&mut self) -> Attempt {
        let identity = match load_identity(&self.keystore).await {
            Ok(identity) => identity,
            Err(error) => return Attempt::failed(error.to_string()),
        };
        let (server, config) = match (identity.server.url(), identity.client_config()) {
            (Ok(server), Ok(config)) => (server, config),
            (Err(error), _) => return Attempt::failed(error.to_string()),
            (_, Err(error)) => return Attempt::failed(error.to_string()),
        };
        drop(identity);
        let stream = tokio::select! {
            () = self.stop.cancelled() => return Attempt::Stopped,
            stream = tls::connect(&server, Arc::new(config), self.config.connect_timeout) => match stream {
                Ok(stream) => stream,
                Err(error) => return Attempt::failed(error.to_string()),
            },
        };
        let ws_config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME_BYTES))
            .max_frame_size(Some(MAX_FRAME_BYTES));
        let upgrade = tokio_tungstenite::client_async_with_config(
            server.wss(WS_PATH),
            stream,
            Some(ws_config),
        );
        let ws = match timeout(self.config.connect_timeout, upgrade).await {
            Ok(Ok((ws, _))) => ws,
            Ok(Err(tungstenite::Error::Http(response))) => {
                return Attempt::failed(upgrade_refused(response.status().as_u16()));
            }
            Ok(Err(error)) => return Attempt::failed(format!("WebSocket upgrade failed: {error}")),
            Err(_) => return Attempt::failed("WebSocket upgrade timed out"),
        };
        let (mut sink, mut stream) = ws.split();
        let hello = envelope(PROTOCOL_VERSION, 1, None, Body::Hello(self.hello()));
        if let Err(reason) = write(&mut sink, &hello).await {
            return Attempt::failed(reason);
        }
        let welcome = match self.await_welcome(&mut stream, hello.id).await {
            Ok(welcome) => welcome,
            Err(attempt) => {
                close(&mut sink, "woven giving up").await;
                return attempt;
            }
        };
        self.session_id += 1;
        let session = self.session_id;
        let interval = heartbeat_interval(&welcome, self.config.heartbeat);
        tracing::info!(
            session,
            server_version = %welcome.server_version,
            protocol = welcome.protocol,
            "connected to the server"
        );
        self.publish(ConnState::Connected {
            session,
            server_version: welcome.server_version.clone(),
            heartbeat_secs: interval.as_secs().max(1),
        });
        let started = Instant::now();
        let _ = self
            .events
            .send(SessionEvent::Connected(SessionInfo {
                session,
                welcome: welcome.clone(),
            }))
            .await;
        let end = self
            .session(session, &mut sink, &mut stream, &welcome, interval)
            .await;
        let (reason, attempt) = match end {
            SessionEnd::Stopped => {
                close(&mut sink, "woven stopping").await;
                ("woven stopping".to_owned(), Attempt::Stopped)
            }
            SessionEnd::Reconnect => {
                close(&mut sink, "woven reconnecting").await;
                ("reconnecting".to_owned(), Attempt::Reconnect)
            }
            SessionEnd::Revoked => ("host revoked".to_owned(), Attempt::Revoked),
            SessionEnd::Lost(reason) => {
                close(&mut sink, "woven reconnecting").await;
                (
                    reason.clone(),
                    Attempt::Failed {
                        reason,
                        connected_for: Some(started.elapsed()),
                    },
                )
            }
        };
        tracing::info!(session, %reason, "session ended");
        let _ = self
            .events
            .send(SessionEvent::Disconnected { session, reason })
            .await;
        attempt
    }

    async fn await_welcome(&self, stream: &mut Stream, hello_id: Uuid) -> Result<Welcome, Attempt> {
        let deadline = sleep(self.config.welcome_timeout);
        tokio::pin!(deadline);
        loop {
            let message = tokio::select! {
                () = self.stop.cancelled() => return Err(Attempt::Stopped),
                () = &mut deadline => return Err(Attempt::failed("no answer to hello in time")),
                message = stream.next() => message,
            };
            let text = match message {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Close(frame))) => {
                    return Err(Attempt::failed(close_text(
                        frame.as_ref(),
                        "before welcome",
                    )));
                }
                Some(Ok(Message::Binary(_))) => {
                    return Err(Attempt::failed(
                        "the server sent a binary frame before welcome",
                    ));
                }
                Some(Ok(_)) => continue,
                Some(Err(error)) => {
                    return Err(Attempt::failed(format!("connection lost: {error}")));
                }
                None => return Err(Attempt::failed("connection closed before welcome")),
            };
            let envelope = Envelope::decode(text.as_str())
                .map_err(|_| Attempt::failed("the server's answer to hello is malformed"))?;
            if envelope.correlation_id.is_some_and(|id| id != hello_id) {
                tracing::debug!("the answer to hello names another frame");
            }
            return match envelope.body {
                Body::Welcome(welcome) => Ok(welcome),
                Body::Reject(Reject { reason }) => Err(match reason {
                    RejectReason::Revoked => Attempt::Revoked,
                    RejectReason::UpdateRequired { min_version } => {
                        Attempt::UpdateRequired(min_version)
                    }
                    RejectReason::Unsupported => Attempt::failed(
                        "the server does not support this Woven's protocol or hello",
                    ),
                }),
                _ => Err(Attempt::failed(
                    "the server answered hello with an unexpected frame",
                )),
            };
        }
    }

    async fn session(
        &mut self,
        session: u64,
        sink: &mut Sink,
        stream: &mut Stream,
        welcome: &Welcome,
        interval: Duration,
    ) -> SessionEnd {
        let window = interval.saturating_mul(self.config.missed_heartbeats.max(1));
        let protocol = welcome.protocol;
        let mut seq = 1u64;
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let deadline = sleep(window);
        tokio::pin!(deadline);
        let mut pacer = Pacer::new(self.config.send_rate, Instant::now());
        let mut bad_frames = 0u32;
        let mut revoked = false;
        let mut senders_gone = false;
        loop {
            let pace = pacer.wait(Instant::now());
            tokio::select! {
                biased;
                () = self.stop.cancelled() => return SessionEnd::Stopped,
                () = self.reconnect.notified() => return SessionEnd::Reconnect,
                () = &mut deadline => {
                    return SessionEnd::Lost(format!(
                        "no frame from the server for {} s",
                        window.as_secs()
                    ));
                }
                message = stream.next() => {
                    deadline.as_mut().reset(Instant::now() + window);
                    match message {
                        Some(Ok(Message::Text(text))) => match Envelope::decode(text.as_str()) {
                            Ok(envelope) => match envelope.body {
                                Body::Command(_) | Body::Busy(_) | Body::Receipt(_) => {
                                    let _ = self.events.send(SessionEvent::Frame { session, envelope: Box::new(envelope) }).await;
                                }
                                Body::Reject(Reject { reason: RejectReason::Revoked }) => revoked = true,
                                _ => bad_frames += 1,
                            },
                            // Frame contents are not logged: they can carry configuration secrets.
                            Err(_) => bad_frames += 1,
                        },
                        Some(Ok(Message::Close(frame))) => return ended(revoked, close_text(frame.as_ref(), "")),
                        Some(Ok(Message::Binary(_))) => bad_frames += 1,
                        Some(Ok(_)) => {}
                        Some(Err(error)) => return ended(revoked, format!("connection lost: {error}")),
                        None => return ended(revoked, "connection closed".to_owned()),
                    }
                    if bad_frames > MAX_BAD_FRAMES {
                        return SessionEnd::Lost("the server sent too many unusable frames".into());
                    }
                }
                _ = ticker.tick() => {
                    seq += 1;
                    let running: Vec<Uuid> = self.running.borrow().iter().take(MAX_LIST_ITEMS).copied().collect();
                    let frame = envelope(protocol, seq, None, Body::Heartbeat(Heartbeat { running }));
                    if let Err(reason) = write(sink, &frame).await {
                        return SessionEnd::Lost(reason);
                    }
                    if let Err(reason) = send_message(sink, Message::Ping(Vec::new().into())).await {
                        return SessionEnd::Lost(reason);
                    }
                }
                out = self.outgoing.recv(), if pace.is_none() && !senders_gone => {
                    let Some(out) = out else {
                        senders_gone = true;
                        continue;
                    };
                    pacer.take();
                    let frame = envelope(protocol, seq + 1, out.correlation_id, out.body);
                    let text = match frame.encode() {
                        Ok(text) => text,
                        Err(error) => {
                            let _ = out.reply.send(Err(SendError::Invalid(error.to_string())));
                            continue;
                        }
                    };
                    seq += 1;
                    match send_message(sink, Message::Text(text.into())).await {
                        Ok(()) => {
                            let _ = out.reply.send(Ok(Delivery { session, frame_id: frame.id }));
                        }
                        Err(reason) => {
                            let _ = out.reply.send(Err(SendError::SessionEnded));
                            return SessionEnd::Lost(reason);
                        }
                    }
                }
                () = sleep(pace.unwrap_or_default()), if pace.is_some() => {}
            }
        }
    }
}

/// The end of a session whose connection closed: revoked when the server said so first.
fn ended(revoked: bool, reason: String) -> SessionEnd {
    if revoked {
        SessionEnd::Revoked
    } else {
        SessionEnd::Lost(reason)
    }
}

/// The interval Woven sends heartbeats at: the server's, unless the configured one is
/// shorter.
fn heartbeat_interval(welcome: &Welcome, configured: Duration) -> Duration {
    Duration::from_secs(u64::from(welcome.heartbeat_secs))
        .min(configured)
        .max(Duration::from_millis(100))
}

fn upgrade_refused(status: u16) -> String {
    match status {
        401 => "the server refused the client certificate (HTTP 401); the host may have been removed or its certificate expired".to_owned(),
        503 => "the server cannot check the host right now (HTTP 503)".to_owned(),
        other => format!("the server refused the session (HTTP {other})"),
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn envelope(v: u16, seq: u64, correlation_id: Option<Uuid>, body: Body) -> Envelope {
    Envelope {
        v,
        id: Uuid::new_v4(),
        correlation_id,
        seq,
        sent_at: now_millis(),
        body,
    }
}

async fn write(sink: &mut Sink, frame: &Envelope) -> Result<(), String> {
    let text = frame
        .encode()
        .map_err(|e| format!("cannot encode a frame: {e}"))?;
    send_message(sink, Message::Text(text.into())).await
}

async fn send_message(sink: &mut Sink, message: Message) -> Result<(), String> {
    match timeout(WRITE_TIMEOUT, sink.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("connection lost: {error}")),
        Err(_) => Err("writing to the server stalled".to_owned()),
    }
}

async fn close(sink: &mut Sink, reason: &'static str) {
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: reason.into(),
    };
    let _ = timeout(CLOSE_TIMEOUT, sink.send(Message::Close(Some(frame)))).await;
}

fn close_text(frame: Option<&CloseFrame>, when: &str) -> String {
    let suffix = if when.is_empty() {
        String::new()
    } else {
        format!(" {when}")
    };
    match frame {
        Some(frame) => {
            let reason: String = frame
                .reason
                .as_str()
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_REASON_CHARS)
                .collect();
            format!(
                "the server closed the session{suffix} ({}): {reason}",
                u16::from(frame.code)
            )
        }
        None => format!("the server closed the session{suffix}"),
    }
}

async fn load_identity(keystore: &Arc<Keystore>) -> Result<Identity, ConnError> {
    let keystore = Arc::clone(keystore);
    tokio::task::spawn_blocking(move || Identity::load(&keystore))
        .await
        .unwrap_or(Err(ConnError::NotEnrolled))
}

/// Renew the client certificate when due, then make the session reconnect with it.
async fn renew_loop(
    keystore: Arc<Keystore>,
    config: ConnectionConfig,
    stop: CancellationToken,
    reconnect: Arc<Notify>,
) {
    loop {
        let wait = match load_identity(&keystore).await {
            Ok(identity) => {
                let due = renew::due_at(&identity.validity);
                match due.duration_since(SystemTime::now()) {
                    Ok(left) if !left.is_zero() => left.min(config.renew_check),
                    _ => match renew::renew(&keystore, &identity).await {
                        Ok(Renewal::Renewed { validity }) => {
                            tracing::info!(
                                valid_until = %super::format_utc(unix_secs(validity.not_after)),
                                "client certificate renewed; reconnecting with it"
                            );
                            reconnect.notify_one();
                            config.renew_check
                        }
                        Ok(Renewal::NotDue) => {
                            tracing::info!(
                                "the server says the certificate is not due for renewal yet"
                            );
                            config.renew_check
                        }
                        Err(error) => {
                            tracing::warn!(%error, "certificate renewal failed; retrying later");
                            config.renew_retry
                        }
                    },
                }
            }
            Err(error) => {
                tracing::debug!(%error, "no usable identity to renew");
                config.renew_retry
            }
        };
        tokio::select! {
            () = stop.cancelled() => return,
            () = sleep(wait) => {}
        }
    }
}

/// Paces outgoing frames: `rate` a second, bursts of one second's worth.
#[derive(Debug)]
struct Pacer {
    rate: f64,
    tokens: f64,
    at: Instant,
}

impl Pacer {
    fn new(rate: u32, at: Instant) -> Self {
        let rate = f64::from(rate.max(1));
        Self {
            rate,
            tokens: rate,
            at,
        }
    }

    /// How long until a frame may go; `None` when one may go now.
    fn wait(&mut self, at: Instant) -> Option<Duration> {
        let elapsed = at.saturating_duration_since(self.at).as_secs_f64();
        self.at = at;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.rate);
        (self.tokens < 1.0).then(|| Duration::from_secs_f64((1.0 - self.tokens) / self.rate))
    }

    fn take(&mut self) {
        self.tokens -= 1.0;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn pacer_allows_a_burst_then_the_rate() {
        let start = Instant::now();
        let mut pacer = Pacer::new(10, start);
        for _ in 0..10 {
            assert_eq!(pacer.wait(start), None);
            pacer.take();
        }
        let wait = pacer.wait(start).unwrap();
        assert!(wait <= Duration::from_millis(100), "{wait:?}");
        assert_eq!(pacer.wait(start + Duration::from_millis(100)), None);
    }

    #[test]
    fn heartbeat_uses_the_shorter_interval() {
        let welcome = Welcome {
            protocol: 1,
            server_version: "0.1.0".into(),
            heartbeat_secs: 15,
            host_id: Uuid::nil(),
            db_restored_since_last_session: false,
        };
        assert_eq!(
            heartbeat_interval(&welcome, HEARTBEAT),
            Duration::from_secs(15)
        );
        assert_eq!(
            heartbeat_interval(&welcome, Duration::from_secs(5)),
            Duration::from_secs(5)
        );
    }

    #[test]
    fn status_records_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connection.json");
        assert!(StatusRecord::read(&path).is_none());
        let record = StatusRecord {
            at: 1_800_000_000,
            state: ConnState::UpdateRequired {
                min_version: "1.2.0".into(),
                retry_secs: 3600,
            },
        };
        record.write(&path).unwrap();
        assert_eq!(StatusRecord::read(&path).unwrap(), record);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"state\": \"update_required\""), "{text}");
    }

    #[test]
    fn close_reasons_are_cleaned() {
        let frame = CloseFrame {
            code: CloseCode::Policy,
            reason: "heartbeat\ntimeout".into(),
        };
        assert_eq!(
            close_text(Some(&frame), ""),
            "the server closed the session (1008): heartbeattimeout"
        );
        assert_eq!(
            close_text(None, "before welcome"),
            "the server closed the session before welcome"
        );
    }

    #[tokio::test]
    async fn only_woven_messages_go_through_the_sender() {
        let (tx, mut rx) = mpsc::channel(1);
        let sender = FrameSender {
            tx,
            running: Arc::new(watch::channel(Vec::new()).0),
            reconnect: Arc::new(Notify::new()),
        };
        let hello = Body::Busy(gw_protocol::event::Busy {
            reason: gw_protocol::event::BusyReason::Maintenance,
            retry_after_secs: 1,
        });
        assert_eq!(sender.send(hello).await, Err(SendError::NotWovenMessage));
        let ack = Body::Ack(gw_protocol::event::Ack {
            command_id: Uuid::nil(),
        });
        let send = tokio::spawn({
            let sender = sender.clone();
            async move { sender.send(ack).await }
        });
        let out = rx.recv().await.unwrap();
        out.reply.send(Err(SendError::NotConnected)).unwrap();
        assert_eq!(send.await.unwrap(), Err(SendError::NotConnected));
    }
}
