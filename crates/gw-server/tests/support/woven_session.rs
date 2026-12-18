//! A fake Woven for tests that drive the server over the real Woven listener: it enrolls with
//! a fresh token, connects with its client certificate, says hello and then sends and
//! receives protocol frames.
//!
//! Include it after the auth, authz, harness and Woven support modules:
//!
//! ```ignore
//! #[path = "support/woven_session.rs"]
//! mod woven_session;
//! ```
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use gw_protocol::command::Command;
use gw_protocol::envelope::{Body, Envelope, Hello};
use gw_protocol::event::{Ack, Busy, CommandResult, Heartbeat, Outcome, Progress};
use gw_protocol::version::PROTOCOL_VERSION;
use gw_server::http::tls;
use gw_server::woven::enroll::ENROLL_PATH;
use gw_server::woven::listener::{self, ListenerHandle, WS_PATH};
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use crate::authz::World;
use crate::woven_support::{admin_token, enroll_body, leaf, provider, roots, woven};

type Ws = WebSocketStream<TlsStream<TcpStream>>;

/// How long the fake waits for a frame that should arrive.
pub const WAIT: Duration = Duration::from_secs(10);

/// Start the Woven listener of `world` on 127.0.0.1; returns its port.
pub async fn serve(world: &World) -> (u16, ListenerHandle) {
    tls::install_provider();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let handle = listener::start(world.app.state.clone(), tcp).unwrap();
    (handle.local_addr().port(), handle)
}

/// Stop the listener of `world`.
pub async fn stop(world: &World, handle: ListenerHandle) {
    world.app.state.shutdown.cancel();
    tokio::time::timeout(WAIT, handle.join()).await.unwrap();
}

/// A host enrolled through the enroll route, with its key and trust bundle.
pub struct Identity {
    pub host_id: String,
    cert: CertificateDer<'static>,
    key: Vec<u8>,
    roots: Arc<RootCertStore>,
}

impl Identity {
    /// Enroll a new host from client address `ip` with a fresh Admin token.
    pub async fn enroll(world: &World, ip: u8) -> Self {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let csr = CertificateParams::default()
            .serialize_request(&key)
            .unwrap()
            .pem()
            .unwrap();
        let (token, _) = admin_token(world).await;
        let reply = woven(world, ENROLL_PATH, &enroll_body(&token, &csr), ip, None).await;
        assert!(reply.status.is_success(), "{reply:?}");
        Self {
            host_id: reply.body["host_id"].as_str().unwrap().to_owned(),
            cert: leaf(reply.body["cert_pem"].as_str().unwrap()),
            key: key.serialize_der(),
            roots: roots(reply.body["ca_bundle_pem"].as_str().unwrap()),
        }
    }

    fn client_config(&self) -> rustls::ClientConfig {
        rustls::ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(Arc::clone(&self.roots))
            .with_client_auth_cert(
                vec![self.cert.clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())),
            )
            .unwrap()
    }
}

/// `hello` of a Woven at `version`.
pub fn hello(version: &str) -> Hello {
    Hello {
        woven_version: version.into(),
        protocol_min: 1,
        protocol_max: PROTOCOL_VERSION,
        os: "linux".into(),
        arch: "x86_64".into(),
        hostname: "game-box-1".into(),
        capabilities: Vec::new(),
        update_outcome: None,
        failed_versions: Vec::new(),
    }
}

/// A connected, welcomed Woven session.
pub struct FakeWoven {
    pub host_id: String,
    ws: Ws,
    seq: u64,
}

impl FakeWoven {
    /// Connect as `identity` to the listener on `port`, send `hello` and wait for `welcome`.
    pub async fn connect(port: u16, identity: &Identity, hello: Hello) -> Self {
        let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let stream = TlsConnector::from(Arc::new(identity.client_config()))
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .unwrap();
        let (ws, _) =
            tokio_tungstenite::client_async(format!("wss://localhost:{port}{WS_PATH}"), stream)
                .await
                .unwrap();
        let mut fake = Self {
            host_id: identity.host_id.clone(),
            ws,
            seq: 0,
        };
        fake.send(Body::Hello(hello)).await;
        let welcome = fake.frame(WAIT).await.expect("welcome");
        assert!(matches!(welcome.body, Body::Welcome(_)), "{welcome:?}");
        fake
    }

    /// Send one frame carrying `body`.
    pub async fn send(&mut self, body: Body) {
        self.send_frame(body).await;
    }

    /// Send one frame carrying `body`; returns its envelope id.
    pub async fn send_frame(&mut self, body: Body) -> Uuid {
        self.seq += 1;
        let frame = Envelope {
            v: 1,
            id: Uuid::new_v4(),
            correlation_id: None,
            seq: self.seq,
            sent_at: 0,
            body,
        };
        self.ws
            .send(Message::Text(frame.encode().unwrap().into()))
            .await
            .unwrap();
        frame.id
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

    /// The next frame within `wait`; `None` on silence or a closed connection.
    pub async fn frame(&mut self, wait: Duration) -> Option<Envelope> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let next = tokio::time::timeout_at(deadline, self.ws.next())
                .await
                .ok()??;
            match next {
                Ok(Message::Text(text)) => return Some(Envelope::decode(text.as_str()).unwrap()),
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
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
