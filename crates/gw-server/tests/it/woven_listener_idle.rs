//! The Woven listener's idle timeout closes connections that make no progress, but never cuts
//! a transfer that is still moving: a large body read slowly by the client, or a body the
//! server produces slowly while the client sends nothing.
//!
//! Runs the real axum/hyper connection over an in-memory stream wrapped in the listener's
//! `IdleIo`, with a short timeout instead of the listener's 120 s.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::routing::get;
use axum::serve::Listener;
use gw_server::woven::listener::IdleIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::{Semaphore, mpsc};

const IDLE: Duration = Duration::from_millis(300);
const BIG: usize = 64 * 1024;

struct OneShot {
    rx: mpsc::Receiver<IdleIo<DuplexStream>>,
}

impl Listener for OneShot {
    type Io = IdleIo<DuplexStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some(io) => (io, SocketAddr::from(([127, 0, 0, 1], 1))),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(SocketAddr::from(([127, 0, 0, 1], 0)))
    }
}

fn app() -> Router {
    Router::new()
        .route("/big", get(|| async { Body::from(vec![7u8; BIG]) }))
        .route(
            "/trickle",
            get(|| async {
                let chunks = futures_util::stream::unfold(0u32, |n| async move {
                    if n == 12 {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Some((Ok::<_, io::Error>(vec![b'x'; 1024]), n + 1))
                });
                Body::from_stream(chunks)
            }),
        )
}

/// A client stream connected to the app through `IdleIo` with the short timeout.
fn connect() -> DuplexStream {
    let (client, server) = tokio::io::duplex(2 * 1024);
    let (tx, rx) = mpsc::channel(1);
    let slot = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    tx.try_send(IdleIo::new(server, slot, IDLE)).unwrap();
    tokio::spawn(async move {
        let _keep = tx;
        let _ = axum::serve(OneShot { rx }, app()).await;
    });
    client
}

/// Reads the whole response, pausing `pause` after every read; returns the body length, or
/// the error that ended the read.
async fn read_response(client: &mut DuplexStream, pause: Duration) -> io::Result<usize> {
    let mut seen = Vec::new();
    let mut buf = vec![0u8; 2048];
    loop {
        let n = client.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        seen.extend_from_slice(&buf[..n]);
        if let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&seen[..end]).to_ascii_lowercase();
            let body = seen.len() - end - 4;
            if let Some(len) = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .and_then(|v| v.trim().parse::<usize>().ok())
                && body >= len
            {
                return Ok(body);
            }
            // Chunked: the terminating zero-length chunk.
            if head.contains("transfer-encoding: chunked") && seen.ends_with(b"\r\n0\r\n\r\n") {
                return Ok(body);
            }
        }
        if !pause.is_zero() {
            tokio::time::sleep(pause).await;
        }
    }
    Ok(seen.len())
}

#[tokio::test]
async fn a_slow_reader_gets_the_whole_body() {
    let mut client = connect();
    client
        .write_all(b"GET /big HTTP/1.1\r\nhost: woven\r\n\r\n")
        .await
        .unwrap();
    let started = tokio::time::Instant::now();
    let body = read_response(&mut client, Duration::from_millis(30))
        .await
        .unwrap();
    assert_eq!(body, BIG, "the transfer was cut");
    assert!(
        started.elapsed() > IDLE * 2,
        "the transfer was not slow enough to prove anything"
    );
}

#[tokio::test]
async fn a_slowly_produced_body_is_not_cut() {
    let mut client = connect();
    client
        .write_all(b"GET /trickle HTTP/1.1\r\nhost: woven\r\n\r\n")
        .await
        .unwrap();
    let body = read_response(&mut client, Duration::ZERO).await.unwrap();
    // 12 chunks of 1 KiB in chunked framing.
    assert!(body >= 12 * 1024, "the transfer was cut after {body} bytes");
}

#[tokio::test]
async fn an_idle_connection_is_closed() {
    let mut client = connect();
    let mut buf = [0u8; 64];
    let closed = tokio::time::timeout(Duration::from_secs(5), client.read(&mut buf))
        .await
        .expect("an idle connection stayed open");
    assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
}
