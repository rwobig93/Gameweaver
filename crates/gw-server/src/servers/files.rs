//! The file manager on the server: transfer tokens, the transfer channel to Woven, and the
//! file operations behind `/api/v1/servers/{id}/files`.
//!
//! File content never goes through the command queue. A read (`file_read`) opens an
//! outbound slot and Woven sends the file into it in chunks over the Woven listener
//! (`PUT /woven/v1/transfers/{id}`); the browser's response streams from the slot. A write
//! (`file_write`) stages the content first (in memory for the editor, under
//! `<data_dir>/transfers` for uploads) and Woven fetches it once
//! (`GET /woven/v1/transfers/{id}`). A slot accepts only the host the command went to and
//! goes away with the request or command that opened it.
//!
//! Large downloads and uploads also need a transfer token: 256 random bits, stored as their
//! SHA-256, bound to the account, the server, the path and the direction, valid for 60
//! seconds and for one use. Tokens are revoked when the account's grants change (all tokens
//! when a role changes) and when the server is deleted.

use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Extension, Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::put;
use futures_util::Stream;
use gw_db::repo::commands::{CommandRepo, OPEN};
use gw_db::repo::game_servers::GameServerRow;
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_protocol::files::{MAX_TRANSFER_BYTES, MAX_TRANSFER_CHUNK_BYTES, TRANSFER_PATH};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use super::service::{ServerRemoval, ServerService};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::audit::summary::label;
use crate::auth::{OpaqueToken, hex};
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::rbac::cache::Invalidation;
use crate::rbac::manage::audit_actor;
use crate::woven::commands::{CommandActor, Finished, NewCommand};
use crate::woven::hosts::WovenPeer;

/// Largest file the editor opens or saves, in bytes.
pub const EDITOR_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// A NUL byte in this many leading bytes marks a file as binary, so it is not edited.
pub const BINARY_SNIFF_BYTES: usize = 8 * 1024;
/// How long a transfer token is valid.
pub const TOKEN_TTL: Duration = Duration::from_secs(60);
/// How long a list, delete, rename or directory command may take before the API answers 202
/// with the activity instead.
pub const RESULT_WAIT: Duration = Duration::from_secs(20);
/// How long a read waits for Woven's first chunk.
pub const FIRST_CHUNK_WAIT: Duration = Duration::from_secs(20);
/// How long an upload waits for its result before answering 202 with the activity.
pub const UPLOAD_RESULT_WAIT: Duration = Duration::from_secs(120);
/// How long staged content waits for Woven to fetch it.
pub const STAGED_TTL: Duration = Duration::from_mins(15);
/// How long a chunk may wait for the browser to take the one before it. Below the Woven
/// listener's request timeout, so Woven sees a clean refusal.
const CHUNK_WAIT: Duration = Duration::from_secs(25);
/// Longest a streamed read may run.
const STREAM_TTL: Duration = Duration::from_hours(6);
/// Tokens one account may hold at once.
const MAX_TOKENS_PER_ACCOUNT: usize = 16;
/// Tokens held at once.
const MAX_TOKENS: usize = 4096;
/// Transfers open at once.
const MAX_SLOTS: usize = 256;
/// Chunks buffered between Woven and the browser.
const CHUNK_BUFFER: usize = 2;

/// Command kinds during which a server's files must not be changed.
const BUSY_KINDS: [&str; 5] = [
    "server_install",
    "server_update",
    "server_rollback",
    "server_uninstall",
    "backup_restore",
];

/// Which way a token lets content move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// From the server's host to the browser.
    Download,
    /// From the browser to the server's host.
    Upload,
}

#[derive(Debug)]
struct TokenEntry {
    account: String,
    server: String,
    path: String,
    direction: Direction,
    expires: Instant,
}

/// Size and modification time of a file being read, from its first chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileMeta {
    /// Size in bytes.
    pub size: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub modified_at: i64,
}

type ChunkSender = mpsc::Sender<Result<Bytes, io::Error>>;

#[derive(Debug)]
struct Outbound {
    host_id: String,
    max_bytes: u64,
    next_offset: u64,
    size: Option<u64>,
    in_flight: bool,
    meta: Option<oneshot::Sender<FileMeta>>,
    data: ChunkSender,
}

#[derive(Debug)]
struct Inbound {
    host_id: String,
    content: Staged,
}

#[derive(Debug)]
enum Slot {
    Outbound(Outbound),
    Inbound(Inbound),
}

/// Content waiting for Woven to fetch it.
#[derive(Debug)]
pub enum Staged {
    /// Held in memory (editor saves).
    Memory(Bytes),
    /// A file under `<data_dir>/transfers`, removed when this is dropped.
    File(StagedFile),
}

impl Staged {
    /// Size in bytes.
    pub fn len(&self) -> u64 {
        match self {
            Self::Memory(bytes) => bytes.len() as u64,
            Self::File(file) => file.size,
        }
    }

    /// Whether there is no content.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// An upload written to disk, removed when dropped.
#[derive(Debug)]
pub struct StagedFile {
    path: PathBuf,
    size: u64,
    sha256: String,
}

impl StagedFile {
    /// SHA-256 of the content, lowercase hex.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        // Best effort: a leftover is never served, its name is not reachable from outside.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Why Woven's chunk was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkRefusal {
    /// No such transfer for this host.
    Unknown,
    /// The chunk does not continue the transfer, or breaks its size.
    OutOfOrder,
    /// The file is larger than the transfer allows.
    TooLarge,
    /// The reader went away.
    Gone,
}

impl ChunkRefusal {
    fn status(self) -> StatusCode {
        match self {
            Self::Unknown => StatusCode::NOT_FOUND,
            Self::OutOfOrder => StatusCode::CONFLICT,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Gone => StatusCode::GONE,
        }
    }
}

/// Where a chunk belongs, from the chunk request's query.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ChunkQuery {
    /// Byte offset of the chunk.
    pub offset: u64,
    /// Size of the whole file.
    pub size: u64,
    /// Modification time of the file in milliseconds since the Unix epoch.
    pub modified_at: i64,
    /// Whether this is the last chunk.
    pub eof: bool,
}

/// Transfer tokens and open transfers of this server process.
#[derive(Debug, Default)]
pub struct FileTransfers {
    tokens: Mutex<HashMap<[u8; 32], TokenEntry>>,
    slots: Mutex<HashMap<Uuid, Slot>>,
}

impl FileTransfers {
    fn tokens(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 32], TokenEntry>> {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new token for `account` to move `path` of `server` in `direction`, valid for
    /// [`TOKEN_TTL`] and one use. Returns the token's text.
    pub fn issue(
        &self,
        account: &str,
        server: &str,
        path: &str,
        direction: Direction,
    ) -> Result<String, ApiError> {
        self.issue_at(account, server, path, direction, Instant::now())
    }

    fn issue_at(
        &self,
        account: &str,
        server: &str,
        path: &str,
        direction: Direction,
        now: Instant,
    ) -> Result<String, ApiError> {
        let token = OpaqueToken::generate().map_err(|e| ApiError::internal(anyhow::anyhow!(e)))?;
        let mut tokens = self.tokens();
        tokens.retain(|_, entry| entry.expires > now);
        let held = tokens.values().filter(|e| e.account == account).count();
        if held >= MAX_TOKENS_PER_ACCOUNT || tokens.len() >= MAX_TOKENS {
            return Err(ApiError::Coded {
                status: StatusCode::TOO_MANY_REQUESTS,
                code: "too_many_transfers",
                message: "too many file transfers are waiting; use or let them expire first".into(),
            });
        }
        tokens.insert(
            token.hash(),
            TokenEntry {
                account: account.to_owned(),
                server: server.to_owned(),
                path: path.to_owned(),
                direction,
                expires: now + TOKEN_TTL,
            },
        );
        Ok(token.to_hex().to_string())
    }

    /// Uses up `token` for `account` moving `path` of `server` in `direction`. The token is
    /// gone after this call whatever the answer, so a wrong guess also spends it.
    pub fn redeem(
        &self,
        token: &str,
        account: &str,
        server: &str,
        path: &str,
        direction: Direction,
    ) -> Result<(), ApiError> {
        self.redeem_at(token, account, server, path, direction, Instant::now())
    }

    fn redeem_at(
        &self,
        token: &str,
        account: &str,
        server: &str,
        path: &str,
        direction: Direction,
        now: Instant,
    ) -> Result<(), ApiError> {
        let refused = || ApiError::Coded {
            status: StatusCode::FORBIDDEN,
            code: "invalid_transfer_token",
            message: "the transfer token is missing, used, expired or for something else".into(),
        };
        let parsed = OpaqueToken::parse(token).ok_or_else(refused)?;
        let entry = self.tokens().remove(&parsed.hash()).ok_or_else(refused)?;
        let valid = entry.expires > now
            && entry.account == account
            && entry.server == server
            && entry.path == path
            && entry.direction == direction;
        if valid { Ok(()) } else { Err(refused()) }
    }

    /// Revokes every token of `account`.
    pub fn revoke_account(&self, account: &str) {
        self.tokens().retain(|_, e| e.account != account);
    }

    /// Revokes every token.
    pub fn revoke_all(&self) {
        self.tokens().clear();
    }

    /// Revokes every token for `server`.
    pub fn revoke_server(&self, server: &str) {
        self.tokens().retain(|_, e| e.server != server);
    }

    /// Revokes the tokens an access change makes stale: one account's, one server's or all.
    pub fn on_invalidation(&self, change: &Invalidation) {
        match change {
            Invalidation::User(account) => self.revoke_account(account),
            Invalidation::Server(server) => self.revoke_server(server),
            Invalidation::All => self.revoke_all(),
        }
    }

    /// Tokens currently held, expired ones included until the next issue.
    pub fn token_count(&self) -> usize {
        self.tokens().len()
    }

    fn insert(&self, slot: Slot) -> Result<Uuid, ApiError> {
        let mut slots = self.slots();
        if slots.len() >= MAX_SLOTS {
            return Err(ApiError::Coded {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "too_many_transfers",
                message: "too many file transfers are running; try again shortly".into(),
            });
        }
        let id = Uuid::new_v4();
        slots.insert(id, slot);
        Ok(id)
    }

    /// Opens a read from `host_id` of at most `max_bytes`; Woven sends chunks to the returned
    /// id. Dropping the returned reader closes the transfer.
    pub fn open_outbound(
        self: &Arc<Self>,
        host_id: &str,
        max_bytes: u64,
    ) -> Result<OutboundReader, ApiError> {
        let (meta_tx, meta_rx) = oneshot::channel();
        let (data_tx, data_rx) = mpsc::channel(CHUNK_BUFFER);
        let id = self.insert(Slot::Outbound(Outbound {
            host_id: host_id.to_owned(),
            max_bytes,
            next_offset: 0,
            size: None,
            in_flight: false,
            meta: Some(meta_tx),
            data: data_tx,
        }))?;
        Ok(OutboundReader {
            guard: SlotGuard {
                id,
                transfers: Arc::clone(self),
            },
            meta: meta_rx,
            known: None,
            closed: false,
            data: data_rx,
        })
    }

    /// Stages `content` for `host_id` to fetch once. Dropping the guard removes it.
    pub fn open_inbound(
        self: &Arc<Self>,
        host_id: &str,
        content: Staged,
    ) -> Result<SlotGuard, ApiError> {
        let id = self.insert(Slot::Inbound(Inbound {
            host_id: host_id.to_owned(),
            content,
        }))?;
        Ok(SlotGuard {
            id,
            transfers: Arc::clone(self),
        })
    }

    /// Ends transfer `id`; a reader still streaming sees an error.
    pub fn abort(&self, id: Uuid) {
        if let Some(Slot::Outbound(outbound)) = self.slots().remove(&id) {
            let _ = outbound
                .data
                .try_send(Err(io::Error::other("the host stopped sending the file")));
        }
    }

    /// Whether transfer `id` is open.
    pub fn is_open(&self, id: Uuid) -> bool {
        self.slots().contains_key(&id)
    }

    /// Accepts one chunk Woven `host_id` sent for transfer `id`, waiting until the reader
    /// can take it.
    pub async fn accept_chunk(
        &self,
        id: Uuid,
        host_id: &str,
        chunk: ChunkQuery,
        body: Bytes,
    ) -> Result<(), ChunkRefusal> {
        let len = body.len() as u64;
        let end = chunk
            .offset
            .checked_add(len)
            .ok_or(ChunkRefusal::OutOfOrder)?;
        let sender = {
            let mut slots = self.slots();
            let Some(Slot::Outbound(outbound)) = slots.get_mut(&id) else {
                return Err(ChunkRefusal::Unknown);
            };
            if outbound.host_id != host_id {
                return Err(ChunkRefusal::Unknown);
            }
            let checked = check_chunk(outbound, chunk, end);
            if let Err(refusal) = checked {
                drop(slots);
                self.abort(id);
                return Err(refusal);
            }
            outbound.in_flight = true;
            outbound.data.clone()
        };
        let sent = if body.is_empty() {
            true
        } else {
            matches!(
                tokio::time::timeout(CHUNK_WAIT, sender.send(Ok(body))).await,
                Ok(Ok(()))
            )
        };
        drop(sender);
        let mut slots = self.slots();
        if !sent {
            slots.remove(&id);
            return Err(ChunkRefusal::Gone);
        }
        if let Some(Slot::Outbound(outbound)) = slots.get_mut(&id) {
            outbound.next_offset = end;
            outbound.in_flight = false;
        }
        if chunk.eof {
            slots.remove(&id);
        }
        Ok(())
    }

    /// Takes the staged content of transfer `id` for `host_id`; a second fetch finds nothing.
    pub fn take_inbound(&self, id: Uuid, host_id: &str) -> Option<Staged> {
        let mut slots = self.slots();
        match slots.get(&id) {
            Some(Slot::Inbound(inbound)) if inbound.host_id == host_id => {}
            _ => return None,
        }
        match slots.remove(&id) {
            Some(Slot::Inbound(inbound)) => Some(inbound.content),
            _ => None,
        }
    }
}

fn check_chunk(outbound: &mut Outbound, chunk: ChunkQuery, end: u64) -> Result<(), ChunkRefusal> {
    if outbound.in_flight || chunk.offset != outbound.next_offset {
        return Err(ChunkRefusal::OutOfOrder);
    }
    match outbound.size {
        None => {
            if chunk.size > outbound.max_bytes {
                return Err(ChunkRefusal::TooLarge);
            }
            outbound.size = Some(chunk.size);
            if let Some(meta) = outbound.meta.take() {
                let _ = meta.send(FileMeta {
                    size: chunk.size,
                    modified_at: chunk.modified_at,
                });
            }
        }
        Some(size) if size != chunk.size => return Err(ChunkRefusal::OutOfOrder),
        Some(_) => {}
    }
    if end > chunk.size || chunk.eof != (end == chunk.size) {
        return Err(ChunkRefusal::OutOfOrder);
    }
    Ok(())
}

/// Removes its transfer when dropped.
#[derive(Debug)]
pub struct SlotGuard {
    id: Uuid,
    transfers: Arc<FileTransfers>,
}

impl SlotGuard {
    /// The transfer id Woven uses.
    pub fn id(&self) -> Uuid {
        self.id
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.transfers.slots().remove(&self.id);
    }
}

/// The browser side of a read.
#[derive(Debug)]
pub struct OutboundReader {
    guard: SlotGuard,
    meta: oneshot::Receiver<FileMeta>,
    known: Option<FileMeta>,
    closed: bool,
    data: mpsc::Receiver<Result<Bytes, io::Error>>,
}

impl OutboundReader {
    /// The transfer id Woven uses.
    pub fn id(&self) -> Uuid {
        self.guard.id
    }

    /// Waits for the first chunk's size and time; `None` when the transfer closed before it.
    /// Safe to call again, also after a wait was dropped.
    pub async fn meta(&mut self) -> Option<FileMeta> {
        if self.known.is_none() && !self.closed {
            match (&mut self.meta).await {
                Ok(meta) => self.known = Some(meta),
                Err(_) => self.closed = true,
            }
        }
        self.known
    }

    /// Reads everything into memory, at most `cap` bytes.
    pub async fn collect(mut self, cap: u64) -> Result<Vec<u8>, io::Error> {
        let mut out = Vec::new();
        while let Some(piece) = self.data.recv().await {
            let piece = piece?;
            if (out.len() + piece.len()) as u64 > cap {
                return Err(io::Error::other("the file is larger than allowed"));
            }
            out.extend_from_slice(&piece);
        }
        Ok(out)
    }
}

impl Stream for OutboundReader {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.data.poll_recv(cx)
    }
}

/// Streams a staged file and removes it once the stream is gone.
struct StagedStream {
    inner: tokio_util::io::ReaderStream<tokio::fs::File>,
    // Dropped after `inner`, so the file is closed before it is removed (Windows).
    _file: StagedFile,
}

impl Stream for StagedStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

// ---------------------------------------------------------------------------------------------
// Start-up: revocation on grant changes and server deletion.

#[derive(Debug)]
struct RevokeOnRemoval(Arc<FileTransfers>);

impl ServerRemoval for RevokeOnRemoval {
    fn removed<'a>(
        &'a self,
        server: &'a GameServerRow,
        _delete_backups: bool,
    ) -> super::create::HookFuture<'a, ()> {
        self.0.revoke_server(&server.id);
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Revoke transfer tokens when grants change and when a server is deleted. Called once by
/// `servers::start`.
pub fn register(service: &Arc<ServerService>, state: &AppState) {
    let transfers = Arc::clone(&service.files);
    service.register_removal(Arc::new(RevokeOnRemoval(Arc::clone(&transfers))));
    let mut changes = state.rbac.cache.subscribe();
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                change = changes.recv() => match change {
                    Ok(change) => transfers.on_invalidation(&change),
                    Err(broadcast::error::RecvError::Lagged(_)) => transfers.revoke_all(),
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            }
        }
    });
}

// ---------------------------------------------------------------------------------------------
// The Woven listener side.

/// The transfer routes, for the Woven listener.
pub fn woven_routes() -> Router<AppState> {
    Router::new().route(TRANSFER_PATH, put(chunk_in).get(content_out))
}

fn peer_of(peer: Option<Extension<WovenPeer>>) -> Result<WovenPeer, ApiError> {
    peer.map(|Extension(p)| p)
        .ok_or_else(|| ApiError::Unauthorized("a Woven client certificate is required".into()))
}

async fn chunk_in(
    State(state): State<AppState>,
    peer: Option<Extension<WovenPeer>>,
    Path(transfer_id): Path<Uuid>,
    Query(chunk): Query<ChunkQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let peer = peer_of(peer)?;
    if body.len() > MAX_TRANSFER_CHUNK_BYTES {
        return Ok(StatusCode::PAYLOAD_TOO_LARGE.into_response());
    }
    let transfers = Arc::clone(&state.servers()?.files);
    match transfers
        .accept_chunk(transfer_id, &peer.host_id, chunk, body)
        .await
    {
        Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(refusal) => Ok(refusal.status().into_response()),
    }
}

async fn content_out(
    State(state): State<AppState>,
    peer: Option<Extension<WovenPeer>>,
    Path(transfer_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let peer = peer_of(peer)?;
    let Some(staged) = state
        .servers()?
        .files
        .take_inbound(transfer_id, &peer.host_id)
    else {
        return Err(ApiError::not_found("no such transfer"));
    };
    let len = staged.len();
    let body = match staged {
        Staged::Memory(bytes) => Body::from(bytes),
        Staged::File(file) => {
            let handle = tokio::fs::File::open(&file.path)
                .await
                .map_err(ApiError::internal)?;
            Body::from_stream(StagedStream {
                inner: tokio_util::io::ReaderStream::new(handle),
                _file: file,
            })
        }
    };
    Ok((
        StatusCode::OK,
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (CONTENT_LENGTH, HeaderValue::from(len)),
        ],
        body,
    )
        .into_response())
}

// ---------------------------------------------------------------------------------------------
// Operations for the API.

fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

/// Checks a path from a request: `""` (only where `allow_root`) or a valid relative path.
/// Returns it normalized to `/` separators.
pub fn check_path(path: &str, allow_root: bool) -> Result<String, ApiError> {
    if path.is_empty() && allow_root {
        return Ok(String::new());
    }
    gw_common::paths::validate_relative(path).map_err(|e| {
        coded(
            StatusCode::BAD_REQUEST,
            "invalid_path",
            format!("path: {e}"),
        )
    })
}

/// The server's id as a UUID when its files can be read now: not being deleted, installed,
/// on a connected host.
pub fn check_readable(service: &ServerService, row: &GameServerRow) -> Result<Uuid, ApiError> {
    if row.delete_requested_at.is_some() {
        return Err(coded(
            StatusCode::CONFLICT,
            "server_deleting",
            "the server is being deleted",
        ));
    }
    if row.actual_state == gw_db::repo::game_servers::STATE_NOT_INSTALLED {
        return Err(coded(
            StatusCode::CONFLICT,
            "not_installed",
            "the server is not installed yet",
        ));
    }
    if !service.woven.hub().is_online(&row.host_id) {
        return Err(coded(
            StatusCode::CONFLICT,
            "host_offline",
            "the server's host is not connected",
        ));
    }
    Uuid::parse_str(&row.id).map_err(ApiError::internal)
}

/// Like [`check_readable`], and no install, update, rollback, uninstall or restore is queued
/// or running for the server.
pub async fn check_writable(
    service: &ServerService,
    row: &GameServerRow,
) -> Result<Uuid, ApiError> {
    let id = check_readable(service, row)?;
    if matches!(row.actual_state.as_str(), "installing" | "updating") {
        return Err(busy());
    }
    let repo = service.commands().repo();
    for kind in BUSY_KINDS {
        let open = repo
            .open_of_kind(&row.host_id, kind)
            .await
            .map_err(ApiError::internal)?;
        if open.iter().any(|c| {
            c.server_id.as_deref() == Some(row.id.as_str()) && OPEN.contains(&c.state.as_str())
        }) {
            return Err(busy());
        }
    }
    Ok(id)
}

fn busy() -> ApiError {
    coded(
        StatusCode::CONFLICT,
        "server_busy",
        "an install, update or restore is queued or running for this server",
    )
}

/// How a command ended, or that it is still running.
#[derive(Debug)]
pub enum Settled {
    /// It succeeded with this data.
    Done(Option<ResultData>),
    /// It is still queued or running after the wait.
    Pending,
}

/// Waits up to `wait` for command `id` to finish.
pub async fn wait_finished(
    finished: &mut broadcast::Receiver<Arc<Finished>>,
    id: &str,
    wait: Duration,
) -> Option<Arc<Finished>> {
    tokio::time::timeout(wait, async {
        loop {
            match finished.recv().await {
                Ok(done) if done.command_id == id => return Some(done),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// Queues `kind` for `row`'s host and waits up to `wait` for it.
pub async fn run(
    service: &ServerService,
    authz: &Authz,
    row: &GameServerRow,
    kind: CommandKind,
    wait: Duration,
) -> Result<(String, Settled), ApiError> {
    let commands = service.commands();
    let mut finished = commands.subscribe_finished();
    let queued = commands
        .enqueue(NewCommand::new(
            row.host_id.clone(),
            kind,
            CommandActor::of(authz),
        ))
        .await?;
    let settled = settle(service, &mut finished, &queued.id, wait).await?;
    Ok((queued.id, settled))
}

/// The outcome of command `id` after waiting up to `wait`: its data, or the API error its
/// failure code maps to.
pub async fn settle(
    service: &ServerService,
    finished: &mut broadcast::Receiver<Arc<Finished>>,
    id: &str,
    wait: Duration,
) -> Result<Settled, ApiError> {
    let Some(done) = wait_finished(finished, id, wait).await else {
        return Ok(Settled::Pending);
    };
    if done.state == gw_db::repo::commands::SUCCEEDED {
        return Ok(Settled::Done(done.data.clone()));
    }
    let stored = service
        .commands()
        .get(id)
        .await
        .map_err(ApiError::internal)?;
    let (code, message) = stored
        .and_then(|r| r.error_code.zip(r.message))
        .unwrap_or_else(|| {
            (
                done.state.to_owned(),
                "the command did not finish".to_owned(),
            )
        });
    Err(failure(&code, message))
}

/// The API error for a failed file command.
pub fn failure(code: &str, message: String) -> ApiError {
    use StatusCode as S;
    let (status, code) = match code {
        "invalid_path" => (S::BAD_REQUEST, "invalid_path"),
        "not_found" => (S::NOT_FOUND, "file_not_found"),
        "stale_file" => (S::CONFLICT, "stale_file"),
        "exists" => (S::CONFLICT, "exists"),
        "directory_not_empty" => (S::CONFLICT, "directory_not_empty"),
        "file_too_large" => (S::PAYLOAD_TOO_LARGE, "file_too_large"),
        "untrusted_file" => (S::UNPROCESSABLE_ENTITY, "untrusted_file"),
        "link_refused" => (S::UNPROCESSABLE_ENTITY, "link_refused"),
        "is_directory" => (S::UNPROCESSABLE_ENTITY, "is_directory"),
        "not_a_file" => (S::UNPROCESSABLE_ENTITY, "not_a_file"),
        "not_a_directory" => (S::UNPROCESSABLE_ENTITY, "not_a_directory"),
        "invalid_move" => (S::UNPROCESSABLE_ENTITY, "invalid_move"),
        "not_installed" | "unknown_server" => (S::CONFLICT, "not_installed"),
        "transfer_unavailable" => (S::CONFLICT, "transfer_unavailable"),
        "unsupported_command" => (S::CONFLICT, "unsupported_on_host"),
        "canceled" => (S::CONFLICT, "canceled"),
        "expired" => (S::GATEWAY_TIMEOUT, "host_timeout"),
        _ => (S::BAD_GATEWAY, "host_error"),
    };
    coded(status, code, message)
}

/// The sentence for a file action, from the paths in its `changes`.
fn file_summary(action: &str, server: &str, changes: &serde_json::Value) -> String {
    let path = |key: &str| label(changes[key].as_str().unwrap_or_default());
    let server = label(server);
    match action {
        "server.file_write" => format!("wrote file {} on server {server}", path("path")),
        "server.file_download" => format!("downloaded file {} of server {server}", path("path")),
        "server.file_upload" => format!("uploaded file {} to server {server}", path("path")),
        "server.file_delete" => format!("deleted {} on server {server}", path("path")),
        "server.file_rename" => format!(
            "renamed {} to {} on server {server}",
            path("from"),
            path("to")
        ),
        "server.file_mkdir" => format!("created folder {} on server {server}", path("path")),
        "server.permissions_repair" => {
            format!("repaired the file permissions of server {server}")
        }
        _ => format!("{action} on server {server}"),
    }
}

/// Audits a file action on `row` with its paths; never content.
pub fn audit(
    state: &AppState,
    authz: &Authz,
    row: &GameServerRow,
    action: &'static str,
    changes: serde_json::Value,
    ip: IpAddr,
) {
    state.auth.audit(
        AuditEvent::new(action, audit_actor(authz))
            .target("server", &row.id)
            .ip(ip)
            .summary(file_summary(action, &row.name, &changes))
            .changes(changes),
    );
}

/// The account behind `authz`, which tokens are bound to.
pub fn account_of(authz: &Authz) -> Result<&str, ApiError> {
    authz
        .account_id()
        .ok_or_else(|| ApiError::Forbidden("file transfers need an account".into()))
}

/// A read in progress: the command's id and the stream once Woven started sending.
#[derive(Debug)]
pub struct StartedRead {
    /// The activity.
    pub activity_id: String,
    /// Size and time from the first chunk.
    pub meta: FileMeta,
    /// The content.
    pub reader: OutboundReader,
}

/// Starts reading `path` of `row` (at most `max_bytes`) and waits for Woven's first chunk.
/// A command that fails first answers with its mapped error. While the stream runs, a
/// failure of the command aborts it.
pub async fn start_read(
    service: &Arc<ServerService>,
    authz: &Authz,
    row: &GameServerRow,
    server_id: Uuid,
    path: &str,
    max_bytes: u64,
) -> Result<StartedRead, ApiError> {
    let transfers = Arc::clone(&service.files);
    let mut reader = transfers.open_outbound(&row.host_id, max_bytes)?;
    let commands = service.commands();
    let mut finished = commands.subscribe_finished();
    let mut watch = commands.subscribe_finished();
    let queued = commands
        .enqueue(NewCommand::new(
            row.host_id.clone(),
            CommandKind::FileRead {
                server_id,
                path: path.to_owned(),
                transfer_id: reader.id(),
                max_bytes,
            },
            CommandActor::of(authz),
        ))
        .await?;
    let meta = tokio::select! {
        meta = tokio::time::timeout(FIRST_CHUNK_WAIT, reader.meta()) => meta,
        settled = settle(service, &mut finished, &queued.id, FIRST_CHUNK_WAIT) => {
            // A command that ends before the first chunk failed, or sent an empty file whose
            // only chunk is already in the reader.
            match settled? {
                Settled::Done(_) => Ok(reader.meta().await),
                Settled::Pending => Ok(None),
            }
        }
    };
    let Ok(Some(meta)) = meta else {
        return Err(coded(
            StatusCode::GATEWAY_TIMEOUT,
            "host_timeout",
            format!("the host did not start sending; see activity {}", queued.id),
        ));
    };
    let transfer = reader.id();
    let id = queued.id.clone();
    tokio::spawn(async move {
        if let Some(done) = wait_finished(&mut watch, &id, STREAM_TTL).await
            && done.state != gw_db::repo::commands::SUCCEEDED
        {
            transfers.abort(transfer);
        }
    });
    Ok(StartedRead {
        activity_id: queued.id,
        meta,
        reader,
    })
}

/// Content to write and how it meets the existing file.
#[derive(Debug)]
pub struct WriteRequest {
    /// Target path, validated.
    pub path: String,
    /// The content.
    pub content: Staged,
    /// SHA-256 of the content, lowercase hex.
    pub sha256: String,
    /// The file must still have this modification time.
    pub expected_modified_at: Option<i64>,
    /// Replace an existing file without an expected time.
    pub overwrite: bool,
}

/// Queues a write of `request` for `row` and waits up to `wait` for it. The staged content
/// stays fetchable until the command ends or [`STAGED_TTL`] passes.
pub async fn write(
    service: &Arc<ServerService>,
    authz: &Authz,
    row: &GameServerRow,
    server_id: Uuid,
    request: WriteRequest,
    wait: Duration,
) -> Result<(String, Settled), ApiError> {
    let size = request.content.len();
    let guard = service.files.open_inbound(&row.host_id, request.content)?;
    let commands = service.commands();
    let mut finished = commands.subscribe_finished();
    let mut keep = commands.subscribe_finished();
    let queued = commands
        .enqueue(NewCommand::new(
            row.host_id.clone(),
            CommandKind::FileWrite {
                server_id,
                path: request.path,
                transfer_id: guard.id(),
                size_bytes: size,
                sha256: request.sha256,
                expected_modified_at: request.expected_modified_at,
                overwrite: request.overwrite,
            },
            CommandActor::of(authz),
        ))
        .await?;
    let id = queued.id.clone();
    tokio::spawn(async move {
        let _ = wait_finished(&mut keep, &id, STAGED_TTL).await;
        drop(guard);
    });
    let settled = settle(service, &mut finished, &queued.id, wait).await?;
    Ok((queued.id, settled))
}

/// SHA-256 of `bytes`, lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// An upload being written to `<data_dir>/transfers`.
#[derive(Debug)]
pub struct Staging {
    file: Option<tokio::fs::File>,
    staged: StagedFile,
    hasher: Sha256,
    cap: u64,
}

impl Staging {
    /// Starts a staged upload of at most `cap` bytes below `data_dir`.
    pub async fn begin(data_dir: &std::path::Path, cap: u64) -> Result<Self, ApiError> {
        let dir = data_dir.join("transfers");
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(ApiError::internal)?;
        let path = dir.join(Uuid::new_v4().simple().to_string());
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map_err(ApiError::internal)?;
        Ok(Self {
            file: Some(file),
            staged: StagedFile {
                path,
                size: 0,
                sha256: String::new(),
            },
            hasher: Sha256::new(),
            cap: cap.min(MAX_TRANSFER_BYTES),
        })
    }

    /// Appends `chunk`; refuses to go past the cap.
    pub async fn write(&mut self, chunk: &[u8]) -> Result<(), ApiError> {
        let next = self.staged.size.saturating_add(chunk.len() as u64);
        if next > self.cap {
            return Err(coded(
                StatusCode::PAYLOAD_TOO_LARGE,
                "file_too_large",
                format!("uploads are limited to {} bytes", self.cap),
            ));
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("the staged file is closed")))?;
        file.write_all(chunk).await.map_err(ApiError::internal)?;
        self.hasher.update(chunk);
        self.staged.size = next;
        Ok(())
    }

    /// Flushes the file and returns it with its size and digest.
    pub async fn finish(mut self) -> Result<StagedFile, ApiError> {
        if let Some(mut file) = self.file.take() {
            file.flush().await.map_err(ApiError::internal)?;
            file.sync_all().await.map_err(ApiError::internal)?;
        }
        let mut staged = std::mem::replace(
            &mut self.staged,
            StagedFile {
                path: PathBuf::new(),
                size: 0,
                sha256: String::new(),
            },
        );
        staged.sha256 = hex(&self.hasher.clone().finalize());
        Ok(staged)
    }
}

#[cfg(test)]
mod tests;
