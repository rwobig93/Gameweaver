//! Shared helpers for WebSocket tests: a server on a real listener (127.0.0.1, any port) and a
//! client that speaks the browser protocol.
//!
//! Declared once in `tests/it/main.rs` as `ws_support`, next to the auth support.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use gw_protocol::browser::{ClientMessage, ServerMessage};
use gw_server::app::{AppState, serve_listener};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// How long a test waits for something that should happen.
pub const PATIENCE: Duration = Duration::from_secs(5);

/// How long a test waits for something the server reaches through periodic work, such as a
/// socket recheck that finds a session deleted by another process: a tick, then several
/// database round trips per open socket, which a fully loaded test run (one process per test,
/// hundreds of PostgreSQL connections) stretches to seconds. The wait ends as soon as the
/// condition holds, so the bound only costs time when the test fails.
pub const PERIODIC_PATIENCE: Duration = Duration::from_secs(30);

/// A server on a real listener.
pub struct Live {
    pub addr: SocketAddr,
    pub state: AppState,
    task: JoinHandle<()>,
}

impl Live {
    /// Serve `state` on 127.0.0.1 with an OS-chosen port.
    pub async fn start(state: AppState) -> Self {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let serving = state.clone();
        let task = tokio::spawn(async move {
            let _ = serve_listener(serving, tcp).await;
        });
        Self { addr, state, task }
    }

    /// The origin a browser page of this server has.
    pub fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Connect with the session `cookie` and the server's own origin.
    pub async fn connect(&self, cookie: &str) -> Client {
        Client::connect(self.addr, Some(cookie), Some(&self.origin()))
            .await
            .expect("websocket handshake")
    }

    /// Stop serving and wait for the listener task.
    pub async fn stop(self) {
        self.state.shutdown.cancel();
        let _ = tokio::time::timeout(PATIENCE, self.task).await;
    }
}

/// What the client saw next.
#[derive(Debug)]
pub enum Incoming {
    Message(ServerMessage),
    /// The server closed the connection, with this close code when it sent one.
    Closed(Option<u16>),
    /// Nothing arrived in time.
    Silence,
}

/// A browser-protocol client.
pub struct Client {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl Client {
    /// Open a connection; `Err` holds the HTTP status of a refused handshake.
    pub async fn connect(
        addr: SocketAddr,
        cookie: Option<&str>,
        origin: Option<&str>,
    ) -> Result<Self, u16> {
        Self::connect_to(addr, "/api/ws", cookie, origin).await
    }

    /// Like [`Self::connect`] to `path` (which may carry a query string).
    pub async fn connect_to(
        addr: SocketAddr,
        path: &str,
        cookie: Option<&str>,
        origin: Option<&str>,
    ) -> Result<Self, u16> {
        Self::connect_with(addr, path, cookie, origin, &[]).await
    }

    /// Like [`Self::connect_to`] with extra request headers.
    pub async fn connect_with(
        addr: SocketAddr,
        path: &str,
        cookie: Option<&str>,
        origin: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<Self, u16> {
        let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
        for (name, value) in headers {
            request.headers_mut().insert(
                tungstenite::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        if let Some(cookie) = cookie {
            request.headers_mut().insert(
                "cookie",
                format!("__Host-gw_session={cookie}").parse().unwrap(),
            );
        }
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert("origin", origin.parse().unwrap());
        }
        match tokio_tungstenite::connect_async(request).await {
            Ok((stream, _)) => Ok(Self { stream }),
            Err(tungstenite::Error::Http(response)) => Err(response.status().as_u16()),
            Err(other) => panic!("handshake failed: {other}"),
        }
    }

    /// Send a protocol message.
    pub async fn send(&mut self, message: &ClientMessage) {
        let text = serde_json::to_string(message).unwrap();
        self.send_text(&text).await;
    }

    /// Send raw text.
    pub async fn send_text(&mut self, text: &str) {
        let _ = self.stream.send(Message::text(text.to_owned())).await;
    }

    /// Send a binary frame.
    pub async fn send_binary(&mut self, bytes: Vec<u8>) {
        let _ = self.stream.send(Message::binary(bytes)).await;
    }

    /// Subscribe without resuming.
    pub async fn subscribe(&mut self, topic: &str) {
        self.send(&ClientMessage::Subscribe {
            topic: topic.to_owned(),
            since_seq: None,
            epoch: None,
        })
        .await;
    }

    /// The next protocol message or close, waiting up to `wait`.
    pub async fn next_within(&mut self, wait: Duration) -> Incoming {
        loop {
            match tokio::time::timeout(wait, self.stream.next()).await {
                Err(_) => return Incoming::Silence,
                Ok(None | Some(Err(_))) => return Incoming::Closed(None),
                Ok(Some(Ok(Message::Text(text)))) => {
                    let message = serde_json::from_str(text.as_str())
                        .unwrap_or_else(|e| panic!("unreadable server message {text}: {e}"));
                    return Incoming::Message(message);
                }
                Ok(Some(Ok(Message::Close(frame)))) => {
                    return Incoming::Closed(frame.map(|f| u16::from(f.code)));
                }
                Ok(Some(Ok(_))) => {}
            }
        }
    }

    /// The next protocol message; panics on close or silence.
    pub async fn expect_message(&mut self) -> ServerMessage {
        self.expect_message_within(PATIENCE).await
    }

    /// The next protocol message within `wait`; panics on close or silence.
    pub async fn expect_message_within(&mut self, wait: Duration) -> ServerMessage {
        match self.next_within(wait).await {
            Incoming::Message(message) => message,
            other => panic!("expected a message, got {other:?}"),
        }
    }

    /// Wait for the server to close the connection; returns the close code.
    pub async fn expect_close(&mut self, wait: Duration) -> Option<u16> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.next_within(left).await {
                Incoming::Closed(code) => return code,
                Incoming::Silence => panic!("the connection stayed open for {wait:?}"),
                Incoming::Message(_) => {}
            }
        }
    }

    /// Assert that nothing arrives for `wait` and the connection is still open.
    pub async fn expect_silence(&mut self, wait: Duration) {
        match self.next_within(wait).await {
            Incoming::Silence => {}
            other => panic!("expected silence, got {other:?}"),
        }
    }

    /// Close the connection politely.
    pub async fn close(mut self) {
        let _ = self.stream.close(None).await;
    }
}

/// The close code for `code`, as clients compare it.
pub fn code_of(code: CloseCode) -> u16 {
    u16::from(code)
}
