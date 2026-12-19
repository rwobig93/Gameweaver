//! The transfer channel to the server: file chunks out (`PUT`) and new content in (`GET`)
//! on the Woven listener's transfer route, over the same mTLS identity as the session.
//!
//! [`TransferLink`] is the seam: [`HttpTransfers`] on a real host, an in-memory link in tests.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::files::{CHUNK_EOF, CHUNK_MODIFIED_AT, CHUNK_OFFSET, CHUNK_SIZE, transfer_path};
use rustls::ClientConfig;
use uuid::Uuid;

use crate::conn::ServerUrl;

/// Time one chunk request may take.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(60);
/// Time a whole content fetch may take.
const FETCH_TIMEOUT: Duration = Duration::from_hours(6);
/// Time to open the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A transfer failed; the message is safe to show (no content, no secrets).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TransferError(pub String);

/// Where a chunk belongs in the file being sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkInfo {
    /// Byte offset of the chunk.
    pub offset: u64,
    /// Size of the whole file.
    pub size: u64,
    /// Modification time of the file, in milliseconds since the Unix epoch.
    pub modified_at: i64,
    /// This is the last chunk.
    pub eof: bool,
}

/// Content being fetched, read in pieces.
pub trait ContentStream: Send {
    /// The next piece, or `None` at the end.
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, TransferError>>;
}

/// The server side of transfers.
pub trait TransferLink: Send + Sync + 'static {
    /// Send one chunk of the file of transfer `id`. Chunks go in order, one at a time.
    fn send_chunk(
        &self,
        id: Uuid,
        chunk: ChunkInfo,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<(), TransferError>>;

    /// Fetch the content of transfer `id`, with its announced length when the server gave it.
    fn fetch(&self, id: Uuid) -> BoxFuture<'_, Result<Fetched, TransferError>>;
}

/// Content being fetched: its announced length, when the server gave one, and the stream.
pub type Fetched = (Option<u64>, Box<dyn ContentStream>);

/// Builds the client configuration with the current identity for each transfer, because the
/// certificate can be renewed while Woven runs.
pub type TlsSource = Arc<dyn Fn() -> Result<ClientConfig, TransferError> + Send + Sync>;

/// Transfers over HTTPS to the enrolled server.
pub struct HttpTransfers {
    server: ServerUrl,
    tls: TlsSource,
}

impl std::fmt::Debug for HttpTransfers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpTransfers").finish_non_exhaustive()
    }
}

impl HttpTransfers {
    /// Transfers with `server`, presenting the identity `tls` yields.
    pub fn new(server: ServerUrl, tls: TlsSource) -> Self {
        Self { server, tls }
    }

    fn client(&self, timeout: Duration) -> Result<reqwest::Client, TransferError> {
        // Redirects are never followed and no proxy is used, like the session connection.
        reqwest::Client::builder()
            .tls_backend_preconfigured((self.tls)()?)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .http1_only()
            .timeout(timeout)
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("gw-woven/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| TransferError(format!("cannot build the HTTP client: {e}")))
    }
}

fn refused(status: reqwest::StatusCode) -> TransferError {
    TransferError(format!("the server refused the transfer ({status})"))
}

fn transport(error: reqwest::Error) -> TransferError {
    TransferError(format!("the transfer failed: {}", error.without_url()))
}

struct HttpContent(reqwest::Response);

impl ContentStream for HttpContent {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, TransferError>> {
        Box::pin(async move {
            self.0
                .chunk()
                .await
                .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
                .map_err(transport)
        })
    }
}

impl TransferLink for HttpTransfers {
    fn send_chunk(
        &self,
        id: Uuid,
        chunk: ChunkInfo,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<(), TransferError>> {
        Box::pin(async move {
            let client = self.client(CHUNK_TIMEOUT)?;
            let url = format!(
                "{}?{CHUNK_OFFSET}={}&{CHUNK_SIZE}={}&{CHUNK_MODIFIED_AT}={}&{CHUNK_EOF}={}",
                self.server.https(&transfer_path(id)),
                chunk.offset,
                chunk.size,
                chunk.modified_at,
                chunk.eof
            );
            let response = client
                .put(&url)
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .body(bytes)
                .send()
                .await
                .map_err(transport)?;
            if response.status().is_success() {
                Ok(())
            } else {
                Err(refused(response.status()))
            }
        })
    }

    fn fetch(&self, id: Uuid) -> BoxFuture<'_, Result<Fetched, TransferError>> {
        Box::pin(async move {
            let client = self.client(FETCH_TIMEOUT)?;
            let url = self.server.https(&transfer_path(id));
            let response = client.get(&url).send().await.map_err(transport)?;
            if !response.status().is_success() {
                return Err(refused(response.status()));
            }
            let length = response.content_length();
            Ok((
                length,
                Box::new(HttpContent(response)) as Box<dyn ContentStream>,
            ))
        })
    }
}
