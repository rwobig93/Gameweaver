//! The file manager commands: `file_list`, `file_read`, `file_write`, `file_delete`,
//! `file_rename`, `file_mkdir` and `repair_permissions`, over [`crate::files`].
//!
//! Each command acts inside the install directory Woven stores for its server. `file_read`
//! sends the file to the server in chunks over the transfer channel and `file_write` fetches
//! the new content from it; neither puts content in a result. Written files and created
//! directories are handed to the game account like config files.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_common::paths::{Confined, FsError};
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_protocol::files::MAX_TRANSFER_CHUNK_BYTES;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::config_apply::{KeepOwner, OwnershipHandBack};
use super::{CommandContext, Handler, HandlerRegistry, HandlerResult};
use crate::conn::{EnrolledServer, Identity};
use crate::exec::{CommandError, codes as exec_codes};
use crate::files::transfer::{ChunkInfo, HttpTransfers, TransferError, TransferLink};
use crate::files::{self, OpenedFile, TrustedOwners, WriteRule, codes};
use crate::keystore::Keystore;
use crate::runtime::first_start::Marker;
use crate::runtime::isolation::{self, IsolationConfig};

/// The kinds these handlers serve.
pub const KINDS: [&str; 8] = [
    "file_list",
    "file_read",
    "file_write",
    "file_delete",
    "file_rename",
    "file_mkdir",
    "repair_permissions",
    "discovery_scan",
];

/// Progress is reported each time this share of a transfer (in percent) is done.
const PROGRESS_STEP: u64 = 10;

/// What a transfer needs from the command running it: cancellation, the watchdog and
/// progress. [`CommandContext`] in Woven; a stub in tests.
pub trait Activity: Send + Sync {
    /// Canceled when the command must stop.
    fn token(&self) -> CancellationToken;
    /// Reset the watchdog.
    fn touch(&self);
    /// Report progress of `phase`.
    fn progress<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
    ) -> BoxFuture<'a, Result<(), CommandError>>;
}

impl Activity for CommandContext {
    fn token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    fn touch(&self) {
        Self::touch(self);
    }

    fn progress<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
    ) -> BoxFuture<'a, Result<(), CommandError>> {
        Box::pin(Self::progress(self, phase, percent, ""))
    }
}

/// The file manager handlers.
#[derive(Clone)]
pub struct FileHandlers {
    owners: Arc<TrustedOwners>,
    hand_back: Arc<dyn OwnershipHandBack>,
    link: Option<Arc<dyn TransferLink>>,
    isolation: Option<IsolationConfig>,
}

impl std::fmt::Debug for FileHandlers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileHandlers")
            .field("owners", &self.owners)
            .field("link", &self.link.is_some())
            .finish_non_exhaustive()
    }
}

impl FileHandlers {
    /// Handlers that read files of `owners` and leave written files as written; add a link
    /// for reads and writes and an isolation config for permission repairs.
    pub fn new(owners: TrustedOwners) -> Self {
        Self {
            owners: Arc::new(owners),
            hand_back: Arc::new(KeepOwner),
            link: None,
            isolation: None,
        }
    }

    /// Hand written files and created directories back through `hand_back`.
    #[must_use]
    pub fn with_hand_back(mut self, hand_back: Arc<dyn OwnershipHandBack>) -> Self {
        self.hand_back = hand_back;
        self
    }

    /// Move content over `link`.
    #[must_use]
    pub fn with_link(mut self, link: Arc<dyn TransferLink>) -> Self {
        self.link = Some(link);
        self
    }

    /// Repair permissions under `config`.
    #[must_use]
    pub fn with_isolation(mut self, config: IsolationConfig) -> Self {
        self.isolation = Some(config);
        self
    }

    /// Register for every kind in [`KINDS`].
    pub fn register(self, registry: &mut HandlerRegistry) {
        let this: Arc<dyn Handler> = Arc::new(self);
        for kind in KINDS {
            registry.register(kind, Arc::clone(&this));
        }
    }
}

/// Register the file manager of a real host: the trusted owners and the hand-back of the
/// isolation policy, transfers over the enrolled server's listener. Without an enrollment the
/// listing, delete, rename and directory commands still work; reads and writes fail with
/// `transfer_unavailable`.
pub fn register_for_host(
    registry: &mut HandlerRegistry,
    paths: &crate::paths::WovenPaths,
    config: &crate::config::WovenConfig,
    keystore: &Arc<Keystore>,
) {
    let mut handlers = FileHandlers::new(TrustedOwners::detect())
        .with_hand_back(Arc::new(isolation::GameOwnerHandBack::detect()))
        .with_isolation(IsolationConfig::from_woven(paths, config));
    match EnrolledServer::read(keystore).map(|s| s.map(|s| s.url())) {
        Ok(Some(Ok(server))) => {
            let identity = Arc::clone(keystore);
            let tls = Arc::new(move || {
                let unavailable = |e: &dyn std::fmt::Display| TransferError(e.to_string());
                Identity::load(&identity)
                    .map_err(|e| unavailable(&e))?
                    .client_config()
                    .map_err(|e| unavailable(&e))
            });
            handlers = handlers.with_link(Arc::new(HttpTransfers::new(server, tls)));
        }
        Ok(None) => tracing::warn!("file transfers are unavailable: this host is not enrolled"),
        Ok(Some(Err(error))) | Err(error) => {
            tracing::warn!(%error, "file transfers are unavailable: the server address is unreadable");
        }
    }
    handlers.register(registry);
}

async fn blocking<T, F>(work: F) -> Result<T, CommandError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, CommandError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| CommandError::new(exec_codes::WOVEN_TASK_CRASHED, "the file task failed"))?
}

fn transfer_failed(error: &TransferError) -> CommandError {
    CommandError::new(codes::TRANSFER_FAILED, error.to_string())
}

/// The install directory of `server_id` from local state.
async fn install_dir(ctx: &CommandContext, server_id: Uuid) -> Result<PathBuf, CommandError> {
    let record = ctx
        .state()
        .servers
        .get(&server_id.to_string())
        .await
        .map_err(|e| CommandError::state(&e))?
        .ok_or_else(|| CommandError::new(exec_codes::UNKNOWN_SERVER, "unknown server"))?;
    if record.install_dir.is_empty() {
        return Err(not_installed());
    }
    Ok(PathBuf::from(record.install_dir))
}

fn not_installed() -> CommandError {
    CommandError::new("not_installed", "the server has no install directory yet")
}

/// Opens the install directory as the confinement root.
pub fn open_root(dir: &Path) -> Result<Confined, CommandError> {
    Confined::open_root(dir).map_err(|e| match &e {
        FsError::BadRoot(_) => not_installed(),
        FsError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
            not_installed()
        }
        _ => files::fs_error(&e),
    })
}

impl FileHandlers {
    fn link(&self) -> Result<Arc<dyn TransferLink>, CommandError> {
        self.link.clone().ok_or_else(|| {
            CommandError::new(
                codes::TRANSFER_UNAVAILABLE,
                "this host cannot transfer files: it is not enrolled",
            )
        })
    }

    async fn root(
        &self,
        ctx: &CommandContext,
        server_id: Uuid,
    ) -> Result<Arc<Confined>, CommandError> {
        let dir = install_dir(ctx, server_id).await?;
        blocking(move || open_root(&dir)).await.map(Arc::new)
    }

    /// Sends `rel` over transfer `id` in chunks. Blocking-free: reads run on the runtime's
    /// file threads.
    pub async fn send(
        &self,
        ctx: &dyn Activity,
        root: Arc<Confined>,
        rel: String,
        id: Uuid,
        max_bytes: u64,
    ) -> HandlerResult {
        let link = self.link()?;
        let cancel = ctx.token();
        let owners = Arc::clone(&self.owners);
        let OpenedFile {
            file,
            size,
            modified_at,
        } = blocking(move || files::open_for_read(&root, &owners, &rel, max_bytes)).await?;
        let mut file = tokio::fs::File::from_std(file);
        let mut offset = 0u64;
        let mut reported = 0u64;
        loop {
            if cancel.is_cancelled() {
                return Err(CommandError::canceled());
            }
            let left = size - offset;
            let want = usize::try_from(left.min(MAX_TRANSFER_CHUNK_BYTES as u64))
                .unwrap_or(MAX_TRANSFER_CHUNK_BYTES);
            let mut bytes = vec![0; want];
            file.read_exact(&mut bytes).await.map_err(|e| {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    CommandError::new(codes::FILE_CHANGED, "the file shrank while it was sent")
                } else {
                    files::io_error("", e)
                }
            })?;
            let eof = offset + want as u64 == size;
            let chunk = ChunkInfo {
                offset,
                size,
                modified_at,
                eof,
            };
            tokio::select! {
                sent = link.send_chunk(id, chunk, bytes) => sent.map_err(|e| transfer_failed(&e))?,
                () = cancel.cancelled() => return Err(CommandError::canceled()),
            }
            offset += want as u64;
            ctx.touch();
            let percent = (offset * 100).checked_div(size).unwrap_or(100);
            if percent >= reported + PROGRESS_STEP && !eof {
                reported = percent - percent % PROGRESS_STEP;
                ctx.progress("sending", u8::try_from(reported).ok()).await?;
            }
            if eof {
                break;
            }
        }
        Ok(Some(ResultData::FileSent {
            size_bytes: size,
            modified_at,
        }))
    }

    /// Fetches transfer `id` and writes it to `rel` atomically under `rule`.
    #[allow(clippy::too_many_arguments)]
    pub async fn receive(
        &self,
        ctx: &dyn Activity,
        root: Arc<Confined>,
        rel: String,
        id: Uuid,
        size: u64,
        sha256: String,
        rule: WriteRule,
    ) -> HandlerResult {
        let link = self.link()?;
        let cancel = ctx.token();
        {
            let (root, rel) = (Arc::clone(&root), rel.clone());
            blocking(move || files::check_write(&root, &rel, rule)).await?;
        }
        let fetched = tokio::select! {
            fetched = link.fetch(id) => fetched.map_err(|e| transfer_failed(&e))?,
            () = cancel.cancelled() => return Err(CommandError::canceled()),
        };
        let (length, mut stream) = fetched;
        if length.is_some_and(|l| l != size) {
            return Err(size_mismatch());
        }
        let mut file = {
            let (root, rel) = (Arc::clone(&root), rel.clone());
            blocking(move || files::begin_write(&root, &rel, &sha256)).await?
        };
        let mut written = 0u64;
        let mut reported = 0u64;
        loop {
            let piece = tokio::select! {
                piece = stream.next() => piece.map_err(|e| transfer_failed(&e))?,
                () = cancel.cancelled() => return Err(CommandError::canceled()),
            };
            let Some(piece) = piece else { break };
            written = written.saturating_add(piece.len() as u64);
            if written > size {
                return Err(size_mismatch());
            }
            let (back, outcome) = tokio::task::spawn_blocking(move || {
                use std::io::Write;
                let outcome = file.write_all(&piece);
                (file, outcome)
            })
            .await
            .map_err(|_| {
                CommandError::new(exec_codes::WOVEN_TASK_CRASHED, "the file task failed")
            })?;
            file = back;
            outcome.map_err(|e| files::io_error(file.rel(), e))?;
            ctx.touch();
            let percent = (written * 100).checked_div(size).unwrap_or(100);
            if percent >= reported + PROGRESS_STEP && written < size {
                reported = percent - percent % PROGRESS_STEP;
                ctx.progress("receiving", u8::try_from(reported).ok())
                    .await?;
            }
        }
        if written != size {
            return Err(size_mismatch());
        }
        let hand_back = Arc::clone(&self.hand_back);
        let modified_at = blocking(move || {
            files::check_write(&root, &rel, rule)?;
            file.commit().map_err(|e| files::fs_error(&e))?;
            Marker::file_placed(&root, &rel);
            hand_back
                .hand_back(&root, &rel)
                .map_err(|e| ownership(&rel, &e))?;
            files::modified_at(&root, &rel)
        })
        .await?;
        Ok(Some(ResultData::FileWritten {
            size_bytes: size,
            modified_at,
        }))
    }
}

fn size_mismatch() -> CommandError {
    CommandError::new(
        codes::SIZE_MISMATCH,
        "the content does not have the announced size",
    )
}

fn ownership(rel: &str, error: &std::io::Error) -> CommandError {
    CommandError::new(
        codes::OWNERSHIP_FAILED,
        format!(
            "could not hand `{rel}` to the game account: {}",
            error.kind()
        ),
    )
}

impl Handler for FileHandlers {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let this = self.clone();
        Box::pin(async move { this.dispatch(&ctx, kind).await })
    }
}

impl FileHandlers {
    async fn dispatch(&self, ctx: &CommandContext, kind: CommandKind) -> HandlerResult {
        match kind {
            CommandKind::FileList { server_id, path } => {
                let root = self.root(ctx, server_id).await?;
                let listing = blocking(move || files::list(&root, &path)).await?;
                Ok(Some(ResultData::DirListing {
                    entries: listing.entries,
                    truncated: listing.truncated,
                    skipped: listing.skipped,
                }))
            }
            CommandKind::DiscoveryScan { server_id } => {
                let root = self.root(ctx, server_id).await?;
                let owners = Arc::clone(&self.owners);
                let found = blocking(move || files::scan::scan(&root, &owners)).await?;
                Ok(Some(ResultData::DiscoveryScan {
                    files: found.files,
                    truncated: found.truncated,
                    skipped: found.skipped,
                }))
            }
            CommandKind::FileRead {
                server_id,
                path,
                transfer_id,
                max_bytes,
            } => {
                let root = self.root(ctx, server_id).await?;
                self.send(ctx, root, path, transfer_id, max_bytes).await
            }
            CommandKind::FileWrite {
                server_id,
                path,
                transfer_id,
                size_bytes,
                sha256,
                expected_modified_at,
                overwrite,
            } => {
                let root = self.root(ctx, server_id).await?;
                let rule = WriteRule {
                    expected_modified_at,
                    overwrite,
                };
                self.receive(ctx, root, path, transfer_id, size_bytes, sha256, rule)
                    .await
            }
            CommandKind::FileDelete {
                server_id,
                path,
                recursive,
            } => {
                let root = self.root(ctx, server_id).await?;
                blocking(move || files::delete(&root, &path, recursive)).await?;
                Ok(None)
            }
            CommandKind::FileRename {
                server_id,
                from,
                to,
            } => {
                let root = self.root(ctx, server_id).await?;
                blocking(move || files::rename(&root, &from, &to)).await?;
                Ok(None)
            }
            CommandKind::FileMkdir { server_id, path } => {
                let root = self.root(ctx, server_id).await?;
                let hand_back = Arc::clone(&self.hand_back);
                blocking(move || {
                    files::mkdir(&root, &path)?;
                    hand_back
                        .hand_back(&root, &path)
                        .map_err(|e| ownership(&path, &e))
                })
                .await?;
                Ok(None)
            }
            CommandKind::RepairPermissions { server_id } => {
                let Some(config) = self.isolation.clone() else {
                    return Err(CommandError::new(
                        exec_codes::UNSUPPORTED_COMMAND,
                        "permission repair is not available on this host",
                    ));
                };
                let dir = install_dir(ctx, server_id).await?;
                let report = blocking(move || {
                    isolation::repair_permissions(&config, &dir)
                        .map_err(|e| CommandError::new("repair_failed", e.to_string()))
                })
                .await?;
                for failure in &report.failed {
                    tracing::warn!(%failure, server = %server_id, "cannot repair a file's permissions");
                }
                Ok(Some(ResultData::PermissionsRepaired {
                    fixed: u32::try_from(report.fixed.len()).unwrap_or(u32::MAX),
                    failed: u32::try_from(report.failed.len()).unwrap_or(u32::MAX),
                }))
            }
            _ => Err(CommandError::new(
                exec_codes::UNSUPPORTED_COMMAND,
                "not a file manager command",
            )),
        }
    }
}

#[cfg(test)]
mod tests;
