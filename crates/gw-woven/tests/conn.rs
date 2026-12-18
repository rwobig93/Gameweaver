//! Woven's connection against a real in-process server listener: enrollment with the CA pin,
//! the hello and welcome exchange, heartbeats, frames both ways, reconnect backoff after the
//! server stops, certificate renewal, `update_required` and revocation.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../gw-server/tests/support/auth.rs"]
mod auth_support;
#[path = "../../gw-server/tests/support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "../../gw-server/tests/support/woven.rs"]
mod woven_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use authz::World;
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_db::repo::woven_certs::{SqlWovenCertRepo, WovenCertRepo};
use gw_protocol::command::{Command, CommandKind};
use gw_protocol::envelope::Body;
use gw_protocol::event::{Ack, CommandResult, Heartbeat, Outcome};
use gw_server::auth::{now, timestamp};
use gw_server::http::tls as server_tls;
use gw_server::woven::hosts::authenticate_peer;
use gw_server::woven::hub::{HubConfig, InboundKind, Outbound, WovenHub};
use gw_server::woven::listener::{self, ListenerHandle};
use gw_woven::conn::client::{
    self, ConnState, ConnectionConfig, ConnectionEnd, ConnectionHandle, SendError, SessionEvent,
    SessionInfo, StatusRecord,
};
use gw_woven::conn::enroll::{EnrollError, Enrollment, Token};
use gw_woven::conn::renew::{self, Renewal};
use gw_woven::conn::{EnrolledServer, Identity, woven_version};
use gw_woven::keystore::{IdentityFile, Keystore, KeystoreStatus, Principal};
use harness::with_each_backend;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use woven_support::{admin_token, age_cert, rig};

const WAIT: Duration = Duration::from_secs(15);

async fn serve_on(world: &World, port: u16) -> ListenerHandle {
    server_tls::install_provider();
    let tcp = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    listener::start(world.app.state.clone(), tcp).unwrap()
}

async fn serve(world: &World) -> (u16, ListenerHandle) {
    let handle = serve_on(world, 0).await;
    (handle.local_addr().port(), handle)
}

async fn stop_server(world: &World, handle: ListenerHandle) {
    world.app.state.shutdown.cancel();
    tokio::time::timeout(WAIT, handle.join()).await.unwrap();
}

fn hub(world: &World) -> Arc<WovenHub> {
    Arc::clone(world.app.state.woven().unwrap().hub())
}

fn fingerprint(world: &World) -> String {
    world
        .app
        .state
        .woven()
        .unwrap()
        .ca()
        .fingerprint()
        .to_owned()
}

fn url(port: u16) -> String {
    format!("https://localhost:{port}")
}

fn keystore(dir: &Path) -> Arc<Keystore> {
    Arc::new(Keystore::new(dir.join("identity"), Principal::CurrentUser).unwrap())
}

async fn enroll(world: &World, port: u16, store: &Keystore) -> EnrolledServer {
    let (token, _) = admin_token(world).await;
    Enrollment::new(&url(port), &fingerprint(world), false)
        .unwrap()
        .run(store, Token::parse(&token).unwrap())
        .await
        .unwrap()
}

fn fast(status: PathBuf) -> ConnectionConfig {
    ConnectionConfig {
        backoff_base: Duration::from_millis(100),
        backoff_cap: Duration::from_millis(1600),
        connect_timeout: Duration::from_secs(2),
        welcome_timeout: Duration::from_secs(5),
        status_file: Some(status),
        ..ConnectionConfig::default()
    }
}

async fn next_event(conn: &mut ConnectionHandle) -> SessionEvent {
    tokio::time::timeout(WAIT, conn.events.recv())
        .await
        .unwrap_or_else(|_| panic!("no session event in time; state {:?}", *conn.state.borrow()))
        .expect("the connection ended")
}

async fn connected(conn: &mut ConnectionHandle) -> SessionInfo {
    loop {
        if let SessionEvent::Connected(info) = next_event(conn).await {
            return info;
        }
    }
}

async fn disconnected(conn: &mut ConnectionHandle) -> u64 {
    loop {
        if let SessionEvent::Disconnected { session, .. } = next_event(conn).await {
            return session;
        }
    }
}

async fn ended(conn: ConnectionHandle) -> ConnectionEnd {
    tokio::time::timeout(WAIT, conn.task)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn enrollment_pins_the_ca_and_never_sends_the_token_elsewhere() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let dir = tempfile::tempdir().unwrap();
        let store = keystore(dir.path());
        let (token, _) = admin_token(&world).await;

        let wrong = "0f".repeat(32);
        let err = Enrollment::new(&url(port), &wrong, false)
            .unwrap()
            .run(&store, Token::parse(&token).unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, EnrollError::Unreachable(_)), "{err}");
        assert!(err.to_string().contains("--ca-sha256"), "{err}");
        // The handshake failed, so no request reached the enrollment route.
        assert!(!world.app.audit.actions().contains(&"host.enroll"));
        assert!(
            hub(&world)
                .unattributed_errors()
                .iter()
                .any(|f| f.reason.starts_with("TLS handshake failed")),
        );
        assert_eq!(store.status().unwrap(), KeystoreStatus::NotEnrolled);
        assert!(
            store
                .read_staged(IdentityFile::ClientKey)
                .unwrap()
                .is_none()
        );

        // The untouched token still works with the right pin.
        let server = Enrollment::new(&url(port), &fingerprint(&world), false)
            .unwrap()
            .run(&store, Token::parse(&token).unwrap())
            .await
            .unwrap();
        assert!(world.app.audit.actions().contains(&"host.enroll"));
        assert_eq!(store.status().unwrap(), KeystoreStatus::Enrolled);
        assert_eq!(server.server_url, url(port));
        assert_eq!(server.ca_sha256, fingerprint(&world));
        let identity = Identity::load(&store).unwrap();
        assert_eq!(identity.server, server);
        let host = SqlHostRepo::new(world.db().clone())
            .get(&server.host_id)
            .await
            .unwrap();
        assert_eq!(host.os, std::env::consts::OS);
        assert_eq!(host.woven_version, woven_version());
        let peer = authenticate_peer(world.db(), identity.cert.as_ref(), now())
            .await
            .unwrap();
        assert_eq!(peer.host_id, server.host_id);

        // Enrolling again needs --force, and the used token is refused without touching the
        // stored identity.
        let again = Enrollment::new(&url(port), &fingerprint(&world), false)
            .unwrap()
            .run(&store, Token::parse(&token).unwrap())
            .await
            .unwrap_err();
        assert!(matches!(again, EnrollError::AlreadyEnrolled(_)), "{again}");
        let refused = Enrollment::new(&url(port), &fingerprint(&world), true)
            .unwrap()
            .run(&store, Token::parse(&token).unwrap())
            .await
            .unwrap_err();
        assert!(matches!(refused, EnrollError::Refused), "{refused}");
        assert_eq!(Identity::load(&store).unwrap().cert, identity.cert);
        assert!(
            store
                .read_staged(IdentityFile::ClientKey)
                .unwrap()
                .is_none()
        );

        stop_server(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_session_heartbeats_and_carries_frames_and_backs_off_while_the_server_is_down() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        hub.set_config(HubConfig {
            heartbeat_secs: 1,
            ..HubConfig::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let store = keystore(dir.path());
        let server = enroll(&world, port, &store).await;
        let mut heartbeats = hub.subscribe_inbound(InboundKind::Heartbeat);
        let mut results = hub.subscribe_inbound(InboundKind::Result);
        let status = dir.path().join(client::STATUS_FILE_NAME);
        let stop = CancellationToken::new();
        let mut conn = client::start(Arc::clone(&store), fast(status.clone()), stop.clone());

        let info = connected(&mut conn).await;
        assert_eq!(info.session, 1);
        assert_eq!(info.welcome.host_id.to_string(), server.host_id);
        assert_eq!(info.welcome.heartbeat_secs, 1);
        assert!(hub.is_online(&server.host_id));
        let seen = hub.presence(&server.host_id).unwrap();
        assert_eq!(seen.hello.woven_version, woven_version());
        assert_eq!(seen.hello.os, std::env::consts::OS);

        // Heartbeats flow every second and list the running commands; after more than the
        // three-second window the host is still online.
        let running = Uuid::new_v4();
        conn.sender.set_running(vec![running]);
        let mut listed = false;
        for _ in 0..4 {
            let beat = tokio::time::timeout(WAIT, heartbeats.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(beat.host_id, server.host_id);
            if let Body::Heartbeat(heartbeat) = &beat.envelope.body {
                listed |= heartbeat.running.contains(&running);
            }
        }
        assert!(listed, "no heartbeat listed the running command");
        assert!(hub.is_online(&server.host_id));
        assert!(matches!(
            *conn.state.borrow(),
            ConnState::Connected {
                session: 1,
                heartbeat_secs: 1,
                ..
            }
        ));
        let record = StatusRecord::read(&status).unwrap();
        assert!(
            matches!(record.state, ConnState::Connected { .. }),
            "{record:?}"
        );

        // A command reaches Woven; a result reaches the server.
        let command_id = Uuid::new_v4();
        let command = Command {
            command_id,
            lease_secs: 60,
            attempt: 1,
            kind: CommandKind::InventoryRefresh,
        };
        hub.send(
            &server.host_id,
            Outbound::new(Body::Command(command.clone())),
        )
        .await
        .unwrap();
        loop {
            if let SessionEvent::Frame { session, envelope } = next_event(&mut conn).await {
                assert_eq!(session, 1);
                assert_eq!(envelope.body, Body::Command(command));
                break;
            }
        }
        let delivery = conn
            .sender
            .send(Body::Result(CommandResult {
                command_id,
                outcome: Outcome::Succeeded,
                data: None,
            }))
            .await
            .unwrap();
        assert_eq!(delivery.session, 1);
        let result = tokio::time::timeout(WAIT, results.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.envelope.id, delivery.frame_id);
        assert_eq!(
            conn.sender
                .send(Body::Heartbeat(Heartbeat {
                    running: Vec::new()
                }))
                .await,
            Err(SendError::NotWovenMessage)
        );

        // With the server gone, attempts back off: each failure doubles the ceiling and every
        // drawn delay stays under it.
        let mut state = conn.state.clone();
        stop_server(&world, handle).await;
        assert_eq!(disconnected(&mut conn).await, 1);
        let mut ceilings = std::collections::BTreeMap::new();
        while ceilings.len() < 4 {
            tokio::time::timeout(WAIT, state.changed())
                .await
                .unwrap()
                .unwrap();
            if let ConnState::Waiting {
                attempt,
                ceiling_ms,
                delay_ms,
                ..
            } = state.borrow_and_update().clone()
            {
                assert!(delay_ms <= ceiling_ms, "{delay_ms} > {ceiling_ms}");
                ceilings.insert(attempt, ceiling_ms);
            }
        }
        for (attempt, ceiling) in &ceilings {
            assert_eq!(
                *ceiling,
                (100u64 << (attempt - 1)).min(1600),
                "{ceilings:?}"
            );
        }
        let ack = Body::Ack(Ack { command_id });
        assert_eq!(conn.sender.send(ack).await, Err(SendError::NotConnected));

        // The server comes back on the same port and Woven reconnects.
        world.app.state.shutdown = CancellationToken::new();
        let handle = serve_on(&world, port).await;
        assert_eq!(connected(&mut conn).await.session, 2);
        assert!(hub.is_online(&server.host_id));

        stop.cancel();
        assert_eq!(ended(conn).await, ConnectionEnd::Stopped);
        let record = StatusRecord::read(&status).unwrap();
        assert_eq!(record.state, ConnState::Stopped);
        stop_server(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn renewal_replaces_the_certificate_and_the_session_reconnects_with_it() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let dir = tempfile::tempdir().unwrap();
        let store = keystore(dir.path());
        let server = enroll(&world, port, &store).await;
        let stop = CancellationToken::new();
        let mut conn = client::start(
            Arc::clone(&store),
            fast(dir.path().join(client::STATUS_FILE_NAME)),
            stop.clone(),
        );
        assert_eq!(connected(&mut conn).await.session, 1);

        let before = Identity::load(&store).unwrap();
        let key_before = store.read(IdentityFile::ClientKey).unwrap().unwrap();
        assert_eq!(
            renew::renew(&store, &before).await.unwrap(),
            Renewal::NotDue
        );
        assert_eq!(Identity::load(&store).unwrap().cert, before.cert);
        assert!(
            store
                .read_staged(IdentityFile::ClientKey)
                .unwrap()
                .is_none()
        );

        let old = authenticate_peer(world.db(), before.cert.as_ref(), now())
            .await
            .unwrap();
        age_cert(world.db(), &old.serial, 61).await;
        let Renewal::Renewed { validity } = renew::renew(&store, &before).await.unwrap() else {
            panic!("renewal was not done");
        };
        let after = Identity::load(&store).unwrap();
        assert_ne!(after.cert, before.cert);
        assert_eq!(after.validity, validity);
        let key_after = store.read(IdentityFile::ClientKey).unwrap().unwrap();
        assert_ne!(
            key_after.expose().as_slice(),
            key_before.expose().as_slice()
        );
        assert!(
            store
                .read_staged(IdentityFile::ClientCert)
                .unwrap()
                .is_none()
        );
        let new = authenticate_peer(world.db(), after.cert.as_ref(), now())
            .await
            .unwrap();
        assert_eq!(new.host_id, server.host_id);
        assert_ne!(new.serial, old.serial);

        // The session moves to the new certificate.
        conn.sender.reconnect();
        assert_eq!(disconnected(&mut conn).await, 1);
        assert_eq!(connected(&mut conn).await.session, 2);
        assert!(hub(&world).is_online(&server.host_id));

        stop.cancel();
        assert_eq!(ended(conn).await, ConnectionEnd::Stopped);
        stop_server(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn update_required_waits_and_revocation_stops_reconnecting() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        let hub = hub(&world);
        hub.set_config(HubConfig {
            min_woven_version: "999.0.0".into(),
            ..HubConfig::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let store = keystore(dir.path());
        let server = enroll(&world, port, &store).await;
        let status = dir.path().join(client::STATUS_FILE_NAME);
        let stop = CancellationToken::new();
        let mut conn = client::start(Arc::clone(&store), fast(status.clone()), stop.clone());

        let mut state = conn.state.clone();
        tokio::time::timeout(
            WAIT,
            state.wait_for(|s| matches!(s, ConnState::UpdateRequired { .. })),
        )
        .await
        .unwrap()
        .unwrap();
        let record = StatusRecord::read(&status).unwrap();
        assert_eq!(
            record.state,
            ConnState::UpdateRequired {
                min_version: "999.0.0".into(),
                retry_secs: 3600
            }
        );
        // No hammering: the hourly wait holds.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(matches!(*state.borrow(), ConnState::UpdateRequired { .. }));

        hub.set_config(HubConfig::default());
        conn.sender.reconnect();
        assert_eq!(connected(&mut conn).await.session, 1);

        let (repo, id, at) = (
            SqlWovenCertRepo::new(world.db().clone()),
            server.host_id.clone(),
            timestamp(now()),
        );
        world
            .db()
            .tx(move |tx| {
                Box::pin(async move { repo.revoke_host_in(tx, &id, &at).await.map(|_| ()) })
            })
            .await
            .unwrap();
        world
            .app
            .state
            .woven()
            .unwrap()
            .announce_revocation(&server.host_id);
        assert_eq!(disconnected(&mut conn).await, 1);
        assert_eq!(ended(conn).await, ConnectionEnd::Revoked);
        assert_eq!(
            StatusRecord::read(&status).unwrap().state,
            ConnState::Revoked
        );
        drop(stop);

        stop_server(&world, handle).await;
    })
    .await;
}
