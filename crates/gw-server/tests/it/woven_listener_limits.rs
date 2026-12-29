//! The Woven listener holds at most a fixed number of TLS handshakes in progress and of
//! established connections; the next connection is dropped and a freed slot is reused.
//!
//! Runs the real listener over TCP and TLS with small limits instead of the production ones
//! (256 and 4096).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{authz, harness, woven_support};

use std::sync::Arc;
use std::time::{Duration, Instant};

use authz::World;
use gw_server::http::tls;
use gw_server::woven::listener::{self, Limits, ListenerHandle, WS_PATH};
use harness::with_each_backend;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use woven_support::{enroll_host, provider, rig, roots};

const WAIT: Duration = Duration::from_secs(10);

async fn serve(world: &World, limits: Limits) -> (u16, ListenerHandle) {
    tls::install_provider();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let handle = listener::start_with_limits(world.app.state.clone(), tcp, limits).unwrap();
    (handle.local_addr().port(), handle)
}

async fn stop(world: &World, handle: ListenerHandle) {
    world.app.state.shutdown.cancel();
    tokio::time::timeout(WAIT, handle.join()).await.unwrap();
}

/// A client that trusts the listener's CA and presents no certificate.
async fn client_config(world: &World) -> Arc<rustls::ClientConfig> {
    let enrolled = enroll_host(world, 1).await;
    let roots = roots(enrolled["ca_bundle_pem"].as_str().unwrap());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

async fn handshake(
    port: u16,
    config: &Arc<rustls::ClientConfig>,
) -> std::io::Result<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
    TlsConnector::from(Arc::clone(config))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
}

/// Whether the server ended the connection: end of stream or a reset, within [`WAIT`].
async fn ended_by_server(stream: &mut (impl AsyncRead + Unpin)) -> bool {
    let mut buf = [0_u8; 64];
    matches!(
        tokio::time::timeout(WAIT, stream.read(&mut buf)).await,
        Ok(Ok(0) | Err(_))
    )
}

/// The first line of the answer to a plain GET on the WebSocket path.
async fn answer(stream: &mut TlsStream<TcpStream>) -> String {
    let request = format!("GET {WS_PATH} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    let _ = tokio::time::timeout(WAIT, stream.read_to_end(&mut reply)).await;
    String::from_utf8_lossy(&reply)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_beyond_the_pending_handshake_limit_are_dropped() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let config = client_config(&world).await;
        let (port, handle) = serve(
            &world,
            Limits {
                pending_handshakes: 2,
                connections: 16,
            },
        )
        .await;

        // Two clients that never start the handshake hold both slots; the accept loop takes
        // connections in order, so the third arrives with no slot left.
        let first = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let second = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut third = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        assert!(
            ended_by_server(&mut third).await,
            "the third pending connection was kept"
        );

        // A slot freed by a closed client serves the next handshake.
        drop(first);
        let deadline = Instant::now() + WAIT;
        loop {
            match handshake(port, &config).await {
                Ok(mut stream) => {
                    assert!(answer(&mut stream).await.starts_with("HTTP/1.1 4"));
                    break;
                }
                Err(error) => assert!(
                    Instant::now() < deadline,
                    "no slot was freed for a new handshake: {error}"
                ),
            }
        }
        drop(second);
        stop(&world, handle).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_beyond_the_established_limit_are_dropped_and_slots_are_reused() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let config = client_config(&world).await;
        let (port, handle) = serve(
            &world,
            Limits {
                pending_handshakes: 16,
                connections: 1,
            },
        )
        .await;

        // The handshake completes on the client before the server decides; the server then
        // drops the connection that has no slot. Which of the two gets the slot is open, because
        // each is served by its own task.
        let mut held = handshake(port, &config).await.unwrap();
        let mut refused = handshake(port, &config).await.unwrap();
        let (ended, first_ended) = tokio::select! {
            ended = ended_by_server(&mut refused) => (ended, false),
            ended = ended_by_server(&mut held) => (ended, true),
        };
        assert!(ended, "a second established connection was kept");
        if first_ended {
            std::mem::swap(&mut held, &mut refused);
        }
        assert!(
            answer(&mut held).await.starts_with("HTTP/1.1 4"),
            "the connection within the limit stopped working"
        );

        // The held connection ended with its request (Connection: close); its slot is reused.
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(mut stream) = handshake(port, &config).await
                && answer(&mut stream).await.starts_with("HTTP/1.1 4")
            {
                break;
            }
            assert!(Instant::now() < deadline, "the slot was never released");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stop(&world, handle).await;
    })
    .await;
}
