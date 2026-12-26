//! The Woven listener over real TLS: client certificate enforcement, the hello exchange,
//! presence, heartbeats, replacement, revocation and frames through the session hub.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{authz, harness, woven_support};

use std::sync::Arc;
use std::time::Duration;

use authz::World;
use axum::http::StatusCode;
use futures_util::{SinkExt, StreamExt};
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_db::repo::woven_certs::{SqlWovenCertRepo, WovenCertRepo};
use gw_protocol::browser::EventPayload;
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::envelope::{Body, Envelope, Hello, RejectReason};
use gw_protocol::event::{CommandResult, Event, Heartbeat, LogLevel, Outcome};
use gw_protocol::version::{MIN_PROTOCOL_RELEASE, PROTOCOL_VERSION};
use gw_server::auth::{now, timestamp};
use gw_server::events::Topic;
use gw_server::http::tls;
use gw_server::woven::enroll::ENROLL_PATH;
use gw_server::woven::hub::{ErrorStage, HubConfig, InboundKind, Outbound, PresenceChange};
use gw_server::woven::listener::{self, ListenerHandle, WS_PATH};
use harness::with_each_backend;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    PKCS_ECDSA_P256_SHA256,
};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{self, Message};
use uuid::Uuid;
use woven_support::{admin_token, enroll_body, leaf, provider, rig, roots, woven};

type Ws = WebSocketStream<TlsStream<TcpStream>>;

const WAIT: Duration = Duration::from_secs(10);

/// A host enrolled through the enroll route, with its key.
struct Enrolled {
    host_id: String,
    cert: CertificateDer<'static>,
    key: Vec<u8>,
    roots: Arc<RootCertStore>,
}

impl Enrolled {
    fn identity(&self) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        (
            self.cert.clone(),
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone())),
        )
    }
}

async fn enroll(world: &World, ip: u8) -> Enrolled {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let csr = CertificateParams::default()
        .serialize_request(&key)
        .unwrap()
        .pem()
        .unwrap();
    let (token, _) = admin_token(world).await;
    let reply = woven(world, ENROLL_PATH, &enroll_body(&token, &csr), ip, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    Enrolled {
        host_id: reply.body["host_id"].as_str().unwrap().to_owned(),
        cert: leaf(reply.body["cert_pem"].as_str().unwrap()),
        key: key.serialize_der(),
        roots: roots(reply.body["ca_bundle_pem"].as_str().unwrap()),
    }
}

fn client_config(
    roots: Arc<RootCertStore>,
    identity: Option<(CertificateDer<'static>, PrivateKeyDer<'static>)>,
    tls12_only: bool,
) -> rustls::ClientConfig {
    let versions: &[&rustls::SupportedProtocolVersion] = if tls12_only {
        &[&rustls::version::TLS12]
    } else {
        &[&rustls::version::TLS13]
    };
    let builder = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(versions)
        .unwrap()
        .with_root_certificates(roots);
    match identity {
        Some((cert, key)) => builder.with_client_auth_cert(vec![cert], key).unwrap(),
        None => builder.with_no_client_auth(),
    }
}

async fn tls(port: u16, config: rustls::ClientConfig) -> std::io::Result<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
    TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
}

async fn connect(port: u16, config: rustls::ClientConfig) -> Result<Ws, String> {
    let stream = tls(port, config).await.map_err(|e| e.to_string())?;
    match tokio_tungstenite::client_async(format!("wss://localhost:{port}{WS_PATH}"), stream).await
    {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::Error::Http(response)) => Err(format!("http {}", response.status())),
        Err(other) => Err(other.to_string()),
    }
}

async fn connect_as(port: u16, host: &Enrolled) -> Ws {
    connect(
        port,
        client_config(Arc::clone(&host.roots), Some(host.identity()), false),
    )
    .await
    .unwrap()
}

fn hello(min: u16, max: u16, version: &str) -> Hello {
    Hello {
        woven_version: version.into(),
        protocol_min: min,
        protocol_max: max,
        os: "linux".into(),
        arch: "x86_64".into(),
        hostname: "game-box-1".into(),
        capabilities: vec!["console".into()],
        update_outcome: None,
        failed_versions: Vec::new(),
    }
}

fn envelope(seq: u64, body: Body) -> Envelope {
    Envelope {
        v: 1,
        id: Uuid::new_v4(),
        correlation_id: None,
        seq,
        sent_at: 0,
        body,
    }
}

async fn send(ws: &mut Ws, frame: &Envelope) {
    ws.send(Message::Text(frame.encode().unwrap().into()))
        .await
        .unwrap();
}

/// Send `hello` and return its id.
async fn say_hello(ws: &mut Ws, hello: Hello) -> Uuid {
    let frame = envelope(1, Body::Hello(hello));
    send(ws, &frame).await;
    frame.id
}

enum Received {
    Frame(Box<Envelope>),
    Closed(Option<u16>, String),
}

async fn receive(ws: &mut Ws) -> Received {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                return Received::Frame(Box::new(Envelope::decode(text.as_str()).unwrap()));
            }
            Some(Ok(Message::Close(frame))) => {
                return Received::Closed(
                    frame.as_ref().map(|f| u16::from(f.code)),
                    frame.map_or_else(String::new, |f| f.reason.to_string()),
                );
            }
            Some(Ok(_)) => {}
            Some(Err(_)) | None => return Received::Closed(None, String::new()),
        }
    }
}

async fn frame(ws: &mut Ws) -> Envelope {
    match tokio::time::timeout(WAIT, receive(ws)).await.unwrap() {
        Received::Frame(frame) => *frame,
        Received::Closed(code, reason) => panic!("closed ({code:?}, {reason}) instead of a frame"),
    }
}

async fn closed(ws: &mut Ws) -> (Option<u16>, String) {
    loop {
        match tokio::time::timeout(WAIT, receive(ws)).await.unwrap() {
            Received::Frame(_) => {}
            Received::Closed(code, reason) => return (code, reason),
        }
    }
}

/// Connect, say hello and expect `welcome`.
async fn welcomed(port: u16, host: &Enrolled) -> Ws {
    let mut ws = connect_as(port, host).await;
    let id = say_hello(&mut ws, hello(1, PROTOCOL_VERSION, "0.1.0")).await;
    let welcome = frame(&mut ws).await;
    assert_eq!(welcome.correlation_id, Some(id));
    assert!(matches!(welcome.body, Body::Welcome(_)), "{welcome:?}");
    ws
}

async fn rejected(port: u16, host: &Enrolled, hello: Hello) -> RejectReason {
    let mut ws = connect_as(port, host).await;
    let id = say_hello(&mut ws, hello).await;
    let reply = frame(&mut ws).await;
    assert_eq!(reply.correlation_id, Some(id));
    let Body::Reject(reject) = reply.body else {
        panic!("expected a rejection, got {reply:?}");
    };
    closed(&mut ws).await;
    reject.reason
}

async fn serve(world: &World) -> (u16, ListenerHandle) {
    tls::install_provider();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let handle = listener::start(world.app.state.clone(), tcp).unwrap();
    (handle.local_addr().port(), handle)
}

async fn stop(world: &World, handle: ListenerHandle) {
    world.app.state.shutdown.cancel();
    tokio::time::timeout(WAIT, handle.join()).await.unwrap();
}

fn hub(world: &World) -> Arc<gw_server::woven::hub::WovenHub> {
    Arc::clone(world.app.state.woven().unwrap().hub())
}

async fn presence_change(
    rx: &mut broadcast::Receiver<PresenceChange>,
    online: bool,
) -> PresenceChange {
    loop {
        let change = rx.recv().await.unwrap();
        if change.online == online {
            return change;
        }
    }
}

async fn disable_host(world: &World, host_id: &str) {
    let (repo, id) = (SqlHostRepo::new(world.db().clone()), host_id.to_owned());
    world
        .db()
        .tx(move |tx| Box::pin(async move { repo.set_enabled_in(tx, &id, false).await }))
        .await
        .unwrap();
}

async fn revoke_certs(world: &World, host_id: &str) {
    let (repo, id, at) = (
        SqlWovenCertRepo::new(world.db().clone()),
        host_id.to_owned(),
        timestamp(now()),
    );
    world
        .db()
        .tx(move |tx| Box::pin(async move { repo.revoke_host_in(tx, &id, &at).await.map(|_| ()) }))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_socket_needs_a_certificate_and_enrollment_does_not() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = enroll(&world, 1).await;
        let (port, handle) = serve(&world).await;

        let anonymous = || client_config(Arc::clone(&host.roots), None, false);
        assert_eq!(connect(port, anonymous()).await.err().as_deref(), Some("http 401 Unauthorized"));

        // Enrollment over the real listener, without a client certificate.
        let (token, _) = admin_token(&world).await;
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let csr = CertificateParams::default()
            .serialize_request(&key)
            .unwrap()
            .pem()
            .unwrap();
        let body = enroll_body(&token, &csr).to_string();
        let mut stream = tls(port, anonymous()).await.unwrap();
        let request = format!(
            "POST {ENROLL_PATH} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");

        // No TLS 1.2 and no plain HTTP on this port.
        let tls12 = client_config(Arc::clone(&host.roots), Some(host.identity()), true);
        assert!(connect(port, tls12).await.is_err());
        let mut plain = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        plain
            .write_all(b"GET /woven/v1/ws HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut reply = Vec::new();
        let _ = tokio::time::timeout(WAIT, plain.read_to_end(&mut reply)).await;
        assert!(!String::from_utf8_lossy(&reply).contains("HTTP/1.1"));

        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_from_another_ca_is_refused() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = enroll(&world, 2).await;
        let (port, handle) = serve(&world).await;

        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "Gameweaver Woven CA");
        let issuer = Issuer::new(ca_params, ca_key);
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, host.host_id.as_str());
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let forged = params.signed_by(&key, &issuer).unwrap();
        let identity = (
            forged.der().clone(),
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        );

        let result = connect(
            port,
            client_config(Arc::clone(&host.roots), Some(identity), false),
        )
        .await;
        assert!(result.is_err(), "a foreign certificate was accepted");
        let hub = hub(&world);
        assert!(!hub.is_online(&host.host_id));
        // The name in an unverified certificate is not trusted, so the failure is kept by
        // address rather than against the host it names.
        assert_eq!(hub.last_error(&host.host_id), None);
        let failures = hub.unattributed_errors();
        assert!(
            failures
                .iter()
                .any(|f| f.reason.starts_with("TLS handshake failed")),
            "{failures:?}"
        );

        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_valid_certificate_is_welcomed_and_frames_flow() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = enroll(&world, 3).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        let mut presence = hub.subscribe_presence();
        let mut heartbeats = hub.subscribe_inbound(InboundKind::Heartbeat);
        let mut bus = world
            .app
            .state
            .events
            .subscribe(&Topic::host(&host.host_id), None)
            .unwrap();

        let mut ws = connect_as(port, &host).await;
        let hello_id = say_hello(&mut ws, hello(1, PROTOCOL_VERSION, "0.1.0")).await;
        let welcome = frame(&mut ws).await;
        assert_eq!(welcome.correlation_id, Some(hello_id));
        assert_eq!(welcome.seq, 1);
        let Body::Welcome(welcome) = welcome.body else {
            panic!("expected welcome");
        };
        assert_eq!(welcome.protocol, PROTOCOL_VERSION);
        assert_eq!(welcome.heartbeat_secs, 15);
        assert_eq!(welcome.host_id.to_string(), host.host_id);

        let online = presence_change(&mut presence, true).await;
        assert_eq!(online.host_id, host.host_id);
        assert!(hub.is_online(&host.host_id));
        let seen = hub.presence(&host.host_id).unwrap();
        assert_eq!(seen.hello.woven_version, "0.1.0");
        assert_eq!(seen.session_id, online.session_id);
        let event = tokio::time::timeout(WAIT, bus.events.recv()).await.unwrap().unwrap();
        assert!(
            matches!(event.payload, EventPayload::HostPresence { online: true, .. }),
            "{event:?}"
        );

        // Server to Woven through the hub.
        let command_id = Uuid::new_v4();
        let command = Body::Command(Command {
            command_id,
            lease_secs: 60,
            attempt: 1,
            kind: CommandKind::InventoryRefresh,
        });
        hub.send(&host.host_id, Outbound::new(command)).await.unwrap();
        let received = frame(&mut ws).await;
        assert_eq!(received.seq, 2);
        assert!(matches!(received.body, Body::Command(Command { command_id: id, .. }) if id == command_id));

        // Woven to the server through an inbound handler.
        send(&mut ws, &envelope(2, Body::Heartbeat(Heartbeat { running: vec![command_id] }))).await;
        let inbound = tokio::time::timeout(WAIT, heartbeats.recv()).await.unwrap().unwrap();
        assert_eq!(inbound.host_id, host.host_id);
        assert_eq!(inbound.session_id, online.session_id);
        assert!(matches!(&inbound.envelope.body, Body::Heartbeat(h) if h.running == [command_id]));
        // The session records the last-seen time before it reads its first frame after `welcome`.
        let row = SqlHostRepo::new(world.db().clone()).get(&host.host_id).await.unwrap();
        assert!(row.last_seen_at.is_some());

        ws.close(None).await.unwrap();
        let offline = presence_change(&mut presence, false).await;
        assert_eq!(offline.reason, Some("closed by Woven"));
        assert!(!hub.is_online(&host.host_id));
        assert_eq!(hub.last_error(&host.host_id), None);
        assert!(hub.try_send(&host.host_id, Outbound::new(Body::Command(Command {
            command_id,
            lease_secs: 60,
            attempt: 2,
            kind: CommandKind::InventoryRefresh,
        }))).is_err());

        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_and_revoked_hosts_get_reject_revoked() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let disabled = enroll(&world, 4).await;
        let revoked = enroll(&world, 5).await;
        let (port, handle) = serve(&world).await;

        disable_host(&world, &disabled.host_id).await;
        assert_eq!(
            rejected(port, &disabled, hello(1, PROTOCOL_VERSION, "0.1.0")).await,
            RejectReason::Revoked
        );
        revoke_certs(&world, &revoked.host_id).await;
        assert_eq!(
            rejected(port, &revoked, hello(1, PROTOCOL_VERSION, "0.1.0")).await,
            RejectReason::Revoked
        );
        let hub = hub(&world);
        assert!(!hub.is_online(&disabled.host_id));
        let error = hub.last_error(&disabled.host_id).unwrap();
        assert_eq!(error.stage, ErrorStage::Handshake);
        assert!(error.reason.contains("revoked"), "{error:?}");

        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_protocol_mismatch_gets_update_required() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = enroll(&world, 6).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);

        hub.set_config(HubConfig {
            protocol_min: PROTOCOL_VERSION + 1,
            protocol_max: PROTOCOL_VERSION + 1,
            min_woven_version: "0.2.0".into(),
            ..HubConfig::default()
        });
        assert_eq!(
            rejected(port, &host, hello(1, PROTOCOL_VERSION, "0.1.0")).await,
            RejectReason::UpdateRequired {
                min_version: "0.2.0".into()
            }
        );
        hub.set_config(HubConfig {
            min_woven_version: "0.2.0".into(),
            ..HubConfig::default()
        });
        assert_eq!(
            rejected(port, &host, hello(1, PROTOCOL_VERSION, "0.1.9")).await,
            RejectReason::UpdateRequired {
                min_version: "0.2.0".into()
            }
        );
        hub.set_config(HubConfig::default());
        // Woven 0.1.0 speaks protocol 1 only.
        assert_eq!(
            rejected(port, &host, hello(1, 1, "0.1.0")).await,
            RejectReason::UpdateRequired {
                min_version: MIN_PROTOCOL_RELEASE.into()
            }
        );
        assert_eq!(
            rejected(
                port,
                &host,
                hello(PROTOCOL_VERSION + 1, PROTOCOL_VERSION + 2, "9.0.0")
            )
            .await,
            RejectReason::Unsupported
        );
        let error = hub.last_error(&host.host_id).unwrap();
        assert_eq!(error.stage, ErrorStage::Handshake);
        assert!(!hub.is_online(&host.host_id));

        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_connection_replaces_the_older_and_revocation_ends_it() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = enroll(&world, 7).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        let mut presence = hub.subscribe_presence();

        let mut first = welcomed(port, &host).await;
        let first_session = presence_change(&mut presence, true).await.session_id;
        let mut second = welcomed(port, &host).await;
        let second_session = presence_change(&mut presence, true).await.session_id;
        assert_ne!(first_session, second_session);
        let (code, reason) = closed(&mut first).await;
        assert_eq!(code, Some(1000));
        assert_eq!(reason, "replaced by a newer connection");
        assert_eq!(
            hub.presence(&host.host_id).unwrap().session_id,
            second_session
        );

        revoke_certs(&world, &host.host_id).await;
        world
            .app
            .state
            .woven()
            .unwrap()
            .announce_revocation(&host.host_id);
        let reject = frame(&mut second).await;
        assert!(
            matches!(reject.body, Body::Reject(ref r) if r.reason == RejectReason::Revoked),
            "{reject:?}"
        );
        let (code, reason) = closed(&mut second).await;
        assert_eq!(code, Some(1008));
        assert_eq!(reason, "host revoked");
        let offline = presence_change(&mut presence, false).await;
        assert_eq!(offline.session_id, second_session);
        assert!(!hub.is_online(&host.host_id));

        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn heartbeats_keep_a_session_alive() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = enroll(&world, 8).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        hub.set_config(HubConfig {
            heartbeat_secs: 1,
            ..HubConfig::default()
        });
        let mut presence = hub.subscribe_presence();

        let mut ws = welcomed(port, &host).await;
        presence_change(&mut presence, true).await;
        for seq in 2..8 {
            tokio::time::sleep(Duration::from_millis(700)).await;
            send(
                &mut ws,
                &envelope(
                    seq,
                    Body::Heartbeat(Heartbeat {
                        running: Vec::new(),
                    }),
                ),
            )
            .await;
        }
        // Over four seconds have passed, more than the three-second window.
        assert!(hub.is_online(&host.host_id));

        stop(&world, handle).await;
    })
    .await;
}

/// Runs on one thread so the clock can be paused once the session is up.
#[tokio::test]
async fn the_host_goes_offline_after_three_missed_heartbeats() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = enroll(&world, 9).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        let mut presence = hub.subscribe_presence();

        let mut ws = welcomed(port, &host).await;
        presence_change(&mut presence, true).await;
        let mut bus = world
            .app
            .state
            .events
            .subscribe(&Topic::host(&host.host_id), None)
            .unwrap();
        // Once a heartbeat reached its handler the session is in its read loop and the
        // three-heartbeat window restarted from that frame.
        let mut heartbeats = hub.subscribe_inbound(InboundKind::Heartbeat);
        send(&mut ws, &envelope(2, Body::Heartbeat(Heartbeat { running: Vec::new() }))).await;
        tokio::time::timeout(WAIT, heartbeats.recv()).await.unwrap().unwrap();

        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(44)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(hub.is_online(&host.host_id), "offline before three heartbeats were missed");
        tokio::time::advance(Duration::from_secs(2)).await;
        let offline = presence_change(&mut presence, false).await;
        assert_eq!(offline.reason, Some("heartbeat timeout"), "{offline:?}");
        assert!(!hub.is_online(&host.host_id));
        let event = bus.events.recv().await.unwrap();
        assert!(
            matches!(
                &event.payload,
                EventPayload::HostPresence { online: false, reason: Some(reason), .. } if reason == "heartbeat timeout"
            ),
            "{event:?}"
        );
        let error = hub.last_error(&host.host_id).unwrap();
        assert_eq!(error.stage, ErrorStage::Session);
        assert_eq!(error.reason, "heartbeat timeout");
        tokio::time::resume();
        let (code, reason) = closed(&mut ws).await;
        assert_eq!(code, Some(1008));
        assert_eq!(reason, "heartbeat timeout");

        stop(&world, handle).await;
    })
    .await;
}

/// Frame ids named by `receipt` frames that arrive within `wait`.
async fn receipts_within(ws: &mut Ws, wait: Duration) -> Vec<Uuid> {
    let deadline = tokio::time::Instant::now() + wait;
    let mut ids = Vec::new();
    while let Ok(received) = tokio::time::timeout_at(deadline, receive(ws)).await {
        match received {
            Received::Frame(frame) => {
                if let Body::Receipt(receipt) = frame.body {
                    ids.extend(receipt.ids);
                }
            }
            Received::Closed(code, reason) => panic!("closed ({code:?}, {reason})"),
        }
    }
    ids
}

fn log_event(message: &str) -> Body {
    Body::Event(Event::Log {
        level: LogLevel::Info,
        message: message.into(),
        server_id: None,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn outbox_frames_are_receipted_once_every_handler_is_done() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let host = enroll(&world, 10).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        let mut logs = hub.subscribe_inbound(InboundKind::Log);
        let mut ws = welcomed(port, &host).await;

        // A log event its handler still holds, a result the command queue ignores (no such
        // command) and a heartbeat: only the result is receipted.
        let held = envelope(2, log_event("first"));
        send(&mut ws, &held).await;
        let held_inbound = tokio::time::timeout(WAIT, logs.recv())
            .await
            .unwrap()
            .unwrap();
        let result = envelope(
            3,
            Body::Result(CommandResult {
                command_id: Uuid::new_v4(),
                outcome: Outcome::Succeeded,
                data: None,
            }),
        );
        send(&mut ws, &result).await;
        let heartbeat = envelope(
            4,
            Body::Heartbeat(Heartbeat {
                running: Vec::new(),
            }),
        );
        send(&mut ws, &heartbeat).await;
        let receipted = receipts_within(&mut ws, Duration::from_millis(800)).await;
        assert_eq!(receipted, vec![result.id]);

        // A handler that could not take its frame withholds the receipt; one done with it
        // lets the receipt go.
        held_inbound.withhold();
        drop(held_inbound);
        let handled = envelope(5, log_event("second"));
        send(&mut ws, &handled).await;
        drop(
            tokio::time::timeout(WAIT, logs.recv())
                .await
                .unwrap()
                .unwrap(),
        );
        let receipted = receipts_within(&mut ws, Duration::from_millis(800)).await;
        assert_eq!(receipted, vec![handled.id]);

        ws.close(None).await.unwrap();
        stop(&world, handle).await;
    })
    .await;
}
