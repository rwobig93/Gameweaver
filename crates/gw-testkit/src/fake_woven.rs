//! A fake Woven: a protocol client for tests that drive the server's Woven listener. It dials
//! with any trust roots and client certificate (including forged ones), says any `hello`
//! (spoofed versions and protocol ranges included), sends well-formed or raw frames and
//! reports how the server answered or closed.
//!
//! Helpers that a working session needs (`connect`, `send`, `command`) panic on failure, as a
//! test assertion would; the `try_` and `dial` calls return errors for tests that expect the
//! server to refuse or cut the connection.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use gw_protocol::command::Command;
use gw_protocol::envelope::{Body, Envelope, Hello, RejectReason, Welcome};
use gw_protocol::event::{Ack, Busy, CommandResult, Heartbeat, Outcome, Progress};
use gw_protocol::listener::WS_PATH;
use gw_protocol::version::PROTOCOL_VERSION;
use rustls::RootCertStore;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{self, Message};
use uuid::Uuid;

use crate::pki::Leaf;

type Ws = WebSocketStream<TlsStream<TcpStream>>;

/// How long the fake waits for a frame that should arrive.
pub const WAIT: Duration = Duration::from_secs(10);

/// What the fake trusts and presents: trust roots for the listener certificate and an
/// optional client certificate.
#[derive(Debug, Clone)]
pub struct Credentials {
    roots: Arc<RootCertStore>,
    client: Option<Leaf>,
}

impl Credentials {
    /// Trust the CA certificates in `bundle_pem` and present no client certificate.
    pub fn from_bundle_pem(bundle_pem: &str) -> Self {
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(bundle_pem.as_bytes()) {
            roots.add(cert.unwrap()).unwrap();
        }
        Self {
            roots: Arc::new(roots),
            client: None,
        }
    }

    /// The same trust, presenting `client`.
    #[must_use]
    pub fn with_client(&self, client: Leaf) -> Self {
        Self {
            roots: Arc::clone(&self.roots),
            client: Some(client),
        }
    }

    /// The client certificate presented, if any.
    pub fn client(&self) -> Option<&Leaf> {
        self.client.as_ref()
    }

    /// TLS 1.3 only, as Woven connects.
    pub fn client_config(&self) -> rustls::ClientConfig {
        let builder = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(Arc::clone(&self.roots));
        match &self.client {
            Some(leaf) => builder
                .with_client_auth_cert(vec![leaf.cert.clone()], leaf.key())
                .unwrap(),
            None => builder.with_no_client_auth(),
        }
    }
}

/// Why dialling the listener failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialError {
    /// TCP or the TLS handshake failed.
    Tls(String),
    /// The WebSocket upgrade was answered with this HTTP status.
    Http(u16),
    /// The upgrade failed otherwise.
    WebSocket(String),
}

/// What arrived from the server.
#[derive(Debug)]
pub enum Received {
    /// A text frame that decodes.
    Frame(Box<Envelope>),
    /// The connection ended: the close code and reason, when a close frame came.
    Closed {
        /// The close code.
        code: Option<u16>,
        /// The close reason.
        reason: String,
    },
    /// Nothing within the wait.
    Silent,
}

/// How the `hello` exchange ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Handshake {
    /// The session started.
    Welcome(Welcome),
    /// The server refused it.
    Reject(RejectReason),
    /// The connection ended without an answer.
    Closed,
}

/// `hello` of a Woven at `version` speaking every protocol up to the current one.
pub fn hello(version: &str) -> Hello {
    hello_range(1, PROTOCOL_VERSION, version)
}

/// `hello` of a Woven at `version` speaking protocols `min..=max`.
pub fn hello_range(min: u16, max: u16, version: &str) -> Hello {
    Hello {
        woven_version: version.into(),
        protocol_min: min,
        protocol_max: max,
        os: "linux".into(),
        arch: "x86_64".into(),
        hostname: "game-box-1".into(),
        capabilities: Vec::new(),
        update_outcome: None,
        failed_versions: Vec::new(),
    }
}

/// A Woven connection to the listener on 127.0.0.1.
pub struct FakeWoven {
    ws: Ws,
    seq: u64,
    host_id: Option<String>,
}

impl std::fmt::Debug for FakeWoven {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeWoven")
            .field("seq", &self.seq)
            .field("host_id", &self.host_id)
            .finish_non_exhaustive()
    }
}

/// Open TCP and TLS to the listener on 127.0.0.1:`port`, for raw HTTP requests. With TLS 1.3
/// a refused client certificate may only show on the first read or write.
pub async fn open_tls(
    port: u16,
    credentials: &Credentials,
) -> std::io::Result<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
    TlsConnector::from(Arc::new(credentials.client_config()))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
}

impl FakeWoven {
    /// Open TLS and upgrade to the Woven WebSocket on `port`, without saying `hello`.
    pub async fn dial(port: u16, credentials: &Credentials) -> Result<Self, DialError> {
        let stream = open_tls(port, credentials)
            .await
            .map_err(|e| DialError::Tls(e.to_string()))?;
        match tokio_tungstenite::client_async(format!("wss://localhost:{port}{WS_PATH}"), stream)
            .await
        {
            Ok((ws, _)) => Ok(Self {
                ws,
                seq: 0,
                host_id: None,
            }),
            Err(tungstenite::Error::Http(response)) => {
                Err(DialError::Http(response.status().as_u16()))
            }
            Err(other) => Err(DialError::WebSocket(other.to_string())),
        }
    }

    /// Dial, send `hello` and wait for `welcome`; panics when the session does not start.
    pub async fn connect(port: u16, credentials: &Credentials, hello: Hello) -> Self {
        let mut fake = Self::dial(port, credentials).await.unwrap();
        match fake.handshake(hello).await {
            Handshake::Welcome(_) => fake,
            other => panic!("expected welcome, got {other:?}"),
        }
    }

    /// Send `hello` and wait for the answer to it.
    pub async fn handshake(&mut self, hello: Hello) -> Handshake {
        let id = self.send_frame(Body::Hello(hello)).await;
        loop {
            match self.receive(WAIT).await {
                Received::Frame(frame) if frame.correlation_id == Some(id) => {
                    return match frame.body {
                        Body::Welcome(welcome) => {
                            self.host_id = Some(welcome.host_id.to_string());
                            Handshake::Welcome(welcome)
                        }
                        Body::Reject(reject) => Handshake::Reject(reject.reason),
                        other => panic!("unexpected answer to hello: {other:?}"),
                    };
                }
                Received::Frame(_) => {}
                Received::Closed { .. } => return Handshake::Closed,
                Received::Silent => panic!("no answer to hello in time"),
            }
        }
    }

    /// The host id from `welcome`.
    pub fn host_id(&self) -> Option<&str> {
        self.host_id.as_deref()
    }

    /// A frame carrying `body` with the next sequence number.
    pub fn envelope(&mut self, body: Body) -> Envelope {
        self.seq += 1;
        Envelope {
            v: 1,
            id: Uuid::new_v4(),
            correlation_id: None,
            seq: self.seq,
            sent_at: 0,
            body,
        }
    }

    /// Send one frame carrying `body`; panics when it cannot be written.
    pub async fn send(&mut self, body: Body) {
        self.send_frame(body).await;
    }

    /// Send one frame carrying `body`; returns its envelope id.
    pub async fn send_frame(&mut self, body: Body) -> Uuid {
        let frame = self.envelope(body);
        self.try_send_text(frame.encode().unwrap()).await.unwrap();
        frame.id
    }

    /// Send any text as one WebSocket message.
    pub async fn try_send_text(&mut self, text: String) -> Result<(), tungstenite::Error> {
        self.ws.send(Message::Text(text.into())).await
    }

    /// Send any bytes as one binary WebSocket message.
    pub async fn try_send_binary(&mut self, bytes: Vec<u8>) -> Result<(), tungstenite::Error> {
        self.ws.send(Message::Binary(bytes.into())).await
    }

    /// The next frame or the close within `wait`.
    pub async fn receive(&mut self, wait: Duration) -> Received {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let Ok(next) = tokio::time::timeout_at(deadline, self.ws.next()).await else {
                return Received::Silent;
            };
            match next {
                Some(Ok(Message::Text(text))) => {
                    return Received::Frame(Box::new(Envelope::decode(text.as_str()).unwrap()));
                }
                Some(Ok(Message::Close(frame))) => {
                    return Received::Closed {
                        code: frame.as_ref().map(|f| u16::from(f.code)),
                        reason: frame.map_or_else(String::new, |f| f.reason.to_string()),
                    };
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => {
                    return Received::Closed {
                        code: None,
                        reason: String::new(),
                    };
                }
            }
        }
    }

    /// Skip frames until the connection ends within `wait`; the close code and reason, or
    /// `None` when it stayed open.
    pub async fn closed(&mut self, wait: Duration) -> Option<(Option<u16>, String)> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.receive(left).await {
                Received::Frame(_) => {}
                Received::Closed { code, reason } => return Some((code, reason)),
                Received::Silent => return None,
            }
        }
    }

    /// The next frame within `wait`; `None` on silence or a closed connection.
    pub async fn frame(&mut self, wait: Duration) -> Option<Envelope> {
        match self.receive(wait).await {
            Received::Frame(frame) => Some(*frame),
            Received::Closed { .. } | Received::Silent => None,
        }
    }

    /// Frame ids named by `receipt` frames within `wait`, skipping other frames.
    pub async fn receipts_within(&mut self, wait: Duration) -> Vec<Uuid> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut ids = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.frame(left).await {
                Some(Envelope {
                    body: Body::Receipt(receipt),
                    ..
                }) => ids.extend(receipt.ids),
                Some(_) => {}
                None => return ids,
            }
        }
    }

    /// Wait until receipts named every frame of `ids`, skipping other frames; panics when
    /// they do not in time.
    pub async fn receipted(&mut self, ids: &[Uuid]) {
        let deadline = tokio::time::Instant::now() + WAIT;
        let mut missing: Vec<Uuid> = ids.to_vec();
        while !missing.is_empty() {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let Body::Receipt(receipt) = self.frame(left).await.expect("a receipt").body {
                missing.retain(|id| !receipt.ids.contains(id));
            }
        }
    }

    /// The next `busy` frame within `wait`, skipping other frames.
    pub async fn busy_within(&mut self, wait: Duration) -> Option<Busy> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let Body::Busy(busy) = self.frame(left).await?.body {
                return Some(busy);
            }
        }
    }

    /// The next `command` frame; panics when none arrives in time.
    pub async fn command(&mut self) -> Command {
        self.command_within(WAIT).await.expect("a command")
    }

    /// The next `command` frame within `wait`, skipping other frames.
    pub async fn command_within(&mut self, wait: Duration) -> Option<Command> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if let Body::Command(command) = self.frame(left).await?.body {
                return Some(command);
            }
        }
    }

    /// Acknowledge command `id`.
    pub async fn ack(&mut self, id: Uuid) {
        self.send(Body::Ack(Ack { command_id: id })).await;
    }

    /// Report progress of command `id`.
    pub async fn progress(&mut self, id: Uuid, phase: &str, percent: Option<u8>) {
        self.send(Body::Progress(Progress {
            command_id: id,
            phase: phase.into(),
            percent,
            message: format!("{phase} going"),
        }))
        .await;
    }

    /// Report the end of command `id`.
    pub async fn result(&mut self, id: Uuid, outcome: Outcome) {
        self.send(Body::Result(CommandResult {
            command_id: id,
            outcome,
            data: None,
        }))
        .await;
    }

    /// Send a heartbeat listing `running`.
    pub async fn heartbeat(&mut self, running: Vec<Uuid>) {
        self.send(Body::Heartbeat(Heartbeat { running })).await;
    }

    /// Close the connection.
    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}
