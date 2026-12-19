//! Woven's runtime IPC endpoint: shims dial in, prove who they are, stream console lines and
//! report exits; Woven sends stdin lines, stop requests and replay requests
//! (docs/dev/adr/0003-persistent-game-processes.md).
//!
//! Endpoint per OS:
//!
//! - Linux: the Unix socket [`LINUX_ENDPOINT`] in Woven's runtime directory. The directory must
//!   belong to Woven and must not be writable by group or others, so nobody else can plant a
//!   socket there; the socket is 0660 with the game group.
//! - Windows: the named pipe [`WINDOWS_ENDPOINT`] with the DACL from [`pipe_sddl`], created
//!   with `FILE_FLAG_FIRST_PIPE_INSTANCE`. If the name already exists Woven refuses to serve
//!   ([`IpcError::EndpointInUse`]), so a squatter is detected rather than raced.
//!
//! Per connection: the first frame must be `Hello` for a server with a runtime record of the
//! same launch; the peer's OS identity must match the record ([`ipc_auth::verify_peer`]);
//! then the HMAC handshake. Any failure is answered with a generic `Rejected`, counted, and
//! logged as a host warning with the detail. A frame over the cap closes the connection.
//!
//! After `Welcome`, Woven asks for every console line after the record's `console_seq` and
//! hands what arrives to the [`ShimEventSink`]: console lines (and gaps) for the console
//! pipeline, the exit report for the supervisor. [`IpcHandle`] sends stdin lines, stop and
//! replay requests to an attached shim.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_shim::protocol::{
    ConsoleLine, ExitReport, FrameError, MAX_LINE_BYTES, Message, ProtocolPolicy, RejectReason,
    StopMode, read_message, valid_stdin_line, write_message,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::ipc_auth::{self, PeerLookup, ServerHandshake};
use crate::state::{RuntimeRecord, RuntimeRepo, unix_now};

/// The Linux endpoint, inside Woven's runtime directory (`RuntimeDirectory=gameweaver-woven`,
/// mode 0750, group `gameweaver-game`).
pub const LINUX_ENDPOINT: &str = "/run/gameweaver-woven/runtime.sock";
/// The Windows endpoint.
pub const WINDOWS_ENDPOINT: &str = r"\\.\pipe\gameweaver-woven-runtime";
/// Access the game user gets on the pipe: read data, write data, read attributes and
/// synchronize. `GENERIC_WRITE` is avoided because it includes `FILE_CREATE_PIPE_INSTANCE`.
pub const PIPE_GAME_ACCESS: &str = "0x00100083";

/// The pipe DACL: SYSTEM and Woven full access, the game user [`PIPE_GAME_ACCESS`], nothing
/// inherited.
pub fn pipe_sddl(woven_sid: &str, game_sid: Option<&str>) -> Result<String, IpcError> {
    let mut sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{})", checked_sid(woven_sid)?);
    if let Some(game) = game_sid {
        sddl = format!("{sddl}(A;;{PIPE_GAME_ACCESS};;;{})", checked_sid(game)?);
    }
    Ok(sddl)
}

fn checked_sid(sid: &str) -> Result<&str, IpcError> {
    let valid = sid.len() <= 184
        && sid.starts_with("S-1-")
        && sid[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-')
        && !sid.ends_with('-');
    if valid {
        Ok(sid)
    } else {
        Err(IpcError::Config(format!("`{sid}` is not a SID")))
    }
}

/// Endpoint and limits of the IPC server.
#[derive(Debug, Clone)]
pub struct IpcServerConfig {
    /// Socket path (Linux) or pipe name (Windows).
    pub endpoint: String,
    /// Linux: group given access to the socket (`gameweaver-game`).
    pub socket_group: Option<u32>,
    /// Windows: SID of the game user, granted [`PIPE_GAME_ACCESS`].
    pub game_sid: Option<String>,
    /// Windows: SID with full access besides SYSTEM; the current user (Woven's service SID)
    /// when `None`.
    pub woven_sid: Option<String>,
    /// Protocol versions accepted.
    pub policy: ProtocolPolicy,
    /// Limit for the whole handshake.
    pub handshake_timeout: Duration,
    /// Interval of liveness pings.
    pub ping_interval: Duration,
    /// A session with no frame from the shim for this long is closed.
    pub idle_timeout: Duration,
    /// Connections allowed in the handshake at once; more are closed at once.
    pub max_pending: usize,
    /// How often the delivered console position is stored at most.
    pub seq_store_interval: Duration,
}

impl IpcServerConfig {
    /// The platform endpoint with default limits.
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            socket_group: None,
            game_sid: None,
            woven_sid: None,
            policy: ProtocolPolicy::default(),
            handshake_timeout: Duration::from_secs(5),
            ping_interval: Duration::from_secs(20),
            idle_timeout: Duration::from_secs(60),
            max_pending: 32,
            seq_store_interval: Duration::from_secs(1),
        }
    }

    /// [`LINUX_ENDPOINT`] or [`WINDOWS_ENDPOINT`].
    pub fn platform_default() -> Self {
        Self::new(if cfg!(windows) {
            WINDOWS_ENDPOINT
        } else {
            LINUX_ENDPOINT
        })
    }
}

/// What a shim reported, handed to the sink in order per server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimEvent {
    /// The shim of `launch_id` attached.
    Attached {
        /// The launch.
        launch_id: Uuid,
        /// Shim build it announced.
        shim_version: String,
        /// Protocol version agreed.
        protocol: u16,
        /// The shim's process id.
        shim_pid: u32,
    },
    /// New console lines, in order, never repeating one already delivered.
    Console(Vec<ConsoleLine>),
    /// Lines `first..=last` are no longer available from the shim (older than its log
    /// retention); report them as a gap.
    Gap {
        /// First missing sequence number.
        first: u64,
        /// Last missing sequence number.
        last: u64,
    },
    /// The game exited; the shim exits after Woven acknowledges.
    Exited(ExitReport),
    /// The session ended.
    Detached {
        /// Why, for the log.
        reason: String,
    },
}

/// Receives shim events (the console pipeline and the supervisor) and host warnings.
pub trait ShimEventSink: fmt::Debug + Send + Sync + 'static {
    /// Handles one event. The session waits for the returned future, so a slow sink slows
    /// only that server's shim, which keeps the lines in its ring and log meanwhile. Return
    /// once console lines are handed on: the delivered position is then stored and not asked
    /// for again.
    fn deliver(&self, server_id: Uuid, event: ShimEvent) -> BoxFuture<'_, ()>;

    /// A host-level warning, such as a rejected connection. Must not block.
    fn host_warning(&self, server_id: Option<Uuid>, message: String);
}

/// A sink that drops events and logs warnings only.
#[derive(Debug, Default)]
pub struct LogOnlySink;

impl ShimEventSink for LogOnlySink {
    fn deliver(&self, _server_id: Uuid, _event: ShimEvent) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn host_warning(&self, _server_id: Option<Uuid>, _message: String) {}
}

/// A failed IPC operation.
#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    /// The endpoint name is taken: another process created the pipe or socket first.
    #[error(
        "the runtime endpoint {0} already exists; refusing to serve behind a possible squatter"
    )]
    EndpointInUse(String),
    /// The endpoint's directory is not safe.
    #[error("the runtime endpoint directory is unsafe: {0}")]
    EndpointUnsafe(String),
    /// The configuration is invalid.
    #[error("invalid runtime IPC configuration: {0}")]
    Config(String),
    /// The server has no attached shim.
    #[error("server {0} has no attached shim")]
    NotAttached(Uuid),
    /// The request is invalid.
    #[error("{0}")]
    InvalidInput(&'static str),
    /// The shim did not take the request in time.
    #[error("the shim of server {0} is not taking requests")]
    Busy(Uuid),
    /// An OS call failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Connection outcomes since start, for diagnostics.
#[derive(Debug, Default)]
struct Counters {
    accepted: AtomicU64,
    unknown_server: AtomicU64,
    peer: AtomicU64,
    proof: AtomicU64,
    protocol: AtomicU64,
    frame: AtomicU64,
    busy: AtomicU64,
}

/// A snapshot of connection outcomes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IpcStats {
    /// Handshakes that succeeded.
    pub accepted: u64,
    /// No record, or a record of another launch.
    pub rejected_unknown_server: u64,
    /// The OS identity did not match the record.
    pub rejected_peer: u64,
    /// The shim's proof was wrong.
    pub rejected_proof: u64,
    /// No common protocol version.
    pub rejected_protocol: u64,
    /// A frame over the cap, a malformed frame or a message out of order.
    pub rejected_frame: u64,
    /// Closed because too many handshakes were in progress.
    pub dropped_busy: u64,
}

enum Outbound {
    Message(Message),
    Replay(u64),
}

struct ConnEntry {
    id: u64,
    tx: mpsc::Sender<Outbound>,
}

/// Throttles host warnings so a process hammering the endpoint cannot flood the log.
#[derive(Debug)]
struct WarnLimiter {
    window_start: Instant,
    sent: u32,
    suppressed: u64,
}

const WARN_WINDOW: Duration = Duration::from_secs(60);
const WARNS_PER_WINDOW: u32 = 20;

struct Shared {
    config: IpcServerConfig,
    runtime: RuntimeRepo,
    lookup: Arc<dyn PeerLookup>,
    sink: Arc<dyn ShimEventSink>,
    conns: Mutex<HashMap<Uuid, ConnEntry>>,
    changed: watch::Sender<u64>,
    next_id: AtomicU64,
    counters: Counters,
    pending: Arc<Semaphore>,
    warn: Mutex<WarnLimiter>,
}

impl Shared {
    fn conns(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, ConnEntry>> {
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn warn(&self, server_id: Option<Uuid>, message: String) {
        let summary = {
            let mut limiter = self
                .warn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut summary = None;
            if limiter.window_start.elapsed() >= WARN_WINDOW {
                if limiter.suppressed > 0 {
                    summary = Some(limiter.suppressed);
                }
                limiter.window_start = Instant::now();
                limiter.sent = 0;
                limiter.suppressed = 0;
            }
            if limiter.sent >= WARNS_PER_WINDOW {
                limiter.suppressed += 1;
                return;
            }
            limiter.sent += 1;
            summary
        };
        if let Some(count) = summary {
            let text = format!("{count} more runtime IPC rejections were not logged");
            tracing::warn!("{text}");
            self.sink.host_warning(None, text);
        }
        tracing::warn!(server = ?server_id, "{message}");
        self.sink.host_warning(server_id, message);
    }
}

/// Sends requests to attached shims; cheap to clone.
#[derive(Clone)]
pub struct IpcHandle {
    shared: Arc<Shared>,
}

impl fmt::Debug for IpcHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IpcHandle")
            .field("endpoint", &self.shared.config.endpoint)
            .finish_non_exhaustive()
    }
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

impl IpcHandle {
    /// Whether a shim of `server_id` is attached.
    pub fn is_attached(&self, server_id: Uuid) -> bool {
        self.shared.conns().contains_key(&server_id)
    }

    /// Waits up to `limit` for a shim of `server_id` to attach.
    pub async fn wait_attached(&self, server_id: Uuid, limit: Duration) -> bool {
        let mut changed = self.shared.changed.subscribe();
        let deadline = Instant::now() + limit;
        loop {
            if self.is_attached(server_id) {
                return true;
            }
            match tokio::time::timeout_at(deadline, changed.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(_) => return self.is_attached(server_id),
            }
        }
    }

    async fn send(&self, server_id: Uuid, outbound: Outbound) -> Result<(), IpcError> {
        let tx = self
            .shared
            .conns()
            .get(&server_id)
            .map(|c| c.tx.clone())
            .ok_or(IpcError::NotAttached(server_id))?;
        match timeout(REQUEST_TIMEOUT, tx.send(outbound)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(IpcError::NotAttached(server_id)),
            Err(_) => Err(IpcError::Busy(server_id)),
        }
    }

    /// Writes `line` to the game's stdin. The line is checked here and again by the shim.
    pub async fn send_stdin(&self, server_id: Uuid, line: &str) -> Result<(), IpcError> {
        if !valid_stdin_line(line) {
            return Err(IpcError::InvalidInput(
                "a stdin line must be one line without NUL, at most 4096 bytes",
            ));
        }
        self.send(
            server_id,
            Outbound::Message(Message::Stdin {
                line: line.to_owned(),
            }),
        )
        .await
    }

    /// Asks the shim to stop the game.
    pub async fn request_stop(&self, server_id: Uuid, mode: StopMode) -> Result<(), IpcError> {
        self.send(server_id, Outbound::Message(Message::Stop { mode }))
            .await
    }

    /// Asks the shim to send every line after `since_seq` again; lines already delivered are
    /// delivered again.
    pub async fn replay_since(&self, server_id: Uuid, since_seq: u64) -> Result<(), IpcError> {
        self.send(server_id, Outbound::Replay(since_seq)).await
    }

    /// Closes the session of `server_id`, for example when its runtime record is removed.
    pub fn detach(&self, server_id: Uuid) {
        if self.shared.conns().remove(&server_id).is_some() {
            self.shared.changed.send_modify(|g| *g += 1);
        }
    }

    /// Connection outcomes since the server started.
    pub fn stats(&self) -> IpcStats {
        let c = &self.shared.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        IpcStats {
            accepted: get(&c.accepted),
            rejected_unknown_server: get(&c.unknown_server),
            rejected_peer: get(&c.peer),
            rejected_proof: get(&c.proof),
            rejected_protocol: get(&c.protocol),
            rejected_frame: get(&c.frame),
            dropped_busy: get(&c.busy),
        }
    }
}

#[cfg(unix)]
struct Listener {
    listener: tokio::net::UnixListener,
    path: std::path::PathBuf,
}

#[cfg(windows)]
struct Listener {
    next: tokio::net::windows::named_pipe::NamedPipeServer,
    sddl: String,
}

/// The bound endpoint, ready to [`serve`](Self::serve).
pub struct RuntimeIpc {
    listener: Listener,
    shared: Arc<Shared>,
}

impl fmt::Debug for RuntimeIpc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeIpc")
            .field("endpoint", &self.shared.config.endpoint)
            .finish_non_exhaustive()
    }
}

impl RuntimeIpc {
    /// Creates the endpoint. Fails when it cannot be created safely; Woven must not serve
    /// shims then.
    pub fn bind(
        config: IpcServerConfig,
        runtime: RuntimeRepo,
        lookup: Arc<dyn PeerLookup>,
        sink: Arc<dyn ShimEventSink>,
    ) -> Result<Self, IpcError> {
        if config.max_pending == 0 {
            return Err(IpcError::Config(
                "max_pending must be at least 1".to_owned(),
            ));
        }
        let listener = Listener::bind(&config)?;
        let (changed, _) = watch::channel(0);
        let shared = Arc::new(Shared {
            pending: Arc::new(Semaphore::new(config.max_pending)),
            config,
            runtime,
            lookup,
            sink,
            conns: Mutex::new(HashMap::new()),
            changed,
            next_id: AtomicU64::new(1),
            counters: Counters::default(),
            warn: Mutex::new(WarnLimiter {
                window_start: Instant::now(),
                sent: 0,
                suppressed: 0,
            }),
        });
        Ok(Self { listener, shared })
    }

    /// A handle for requests to attached shims.
    pub fn handle(&self) -> IpcHandle {
        IpcHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Accepts connections until `stop` is cancelled, then closes every session.
    pub async fn serve(self, stop: CancellationToken) {
        let Self {
            mut listener,
            shared,
        } = self;
        let mut sessions = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                Some(_) = sessions.join_next(), if !sessions.is_empty() => {}
                accepted = listener.accept(&shared) => match accepted {
                    Ok(Some(conn)) => {
                        let shared = Arc::clone(&shared);
                        let stop = stop.clone();
                        sessions.spawn(async move { conn.run(shared, stop).await });
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(%error, "runtime IPC accept failed");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                },
            }
        }
        // Sessions see the same token and end on their own, storing their console position;
        // anything still running after the grace period is aborted.
        let drained = timeout(Duration::from_secs(5), async {
            while sessions.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            sessions.shutdown().await;
        }
        shared.conns().clear();
        shared.changed.send_modify(|g| *g += 1);
        listener.close();
    }
}

#[cfg(unix)]
impl Listener {
    fn bind(config: &IpcServerConfig) -> Result<Self, IpcError> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        use std::path::Path;

        let path = Path::new(&config.endpoint);
        gw_shim::spec::validate_endpoint(&config.endpoint)
            .map_err(|e| IpcError::Config(e.to_string()))?;
        let dir = path
            .parent()
            .ok_or_else(|| IpcError::Config("the socket path has no directory".to_owned()))?;
        let meta = std::fs::symlink_metadata(dir)?;
        let uid = rustix::process::geteuid().as_raw();
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
            return Err(IpcError::EndpointUnsafe(format!(
                "{} must be a directory owned by Woven and not writable by group or others",
                dir.display()
            )));
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(path)?,
            Ok(_) => return Err(IpcError::EndpointInUse(config.endpoint.clone())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let listener = tokio::net::UnixListener::bind(path)?;
        rustix::fs::chmod(path, rustix::fs::Mode::from_raw_mode(0o660))
            .map_err(std::io::Error::from)?;
        if let Some(gid) = config.socket_group {
            rustix::fs::chown(path, None, Some(rustix::fs::Gid::from_raw(gid)))
                .map_err(std::io::Error::from)?;
        }
        Ok(Self {
            listener,
            path: path.to_path_buf(),
        })
    }

    async fn accept(&mut self, shared: &Arc<Shared>) -> std::io::Result<Option<Conn>> {
        let (stream, _) = self.listener.accept().await?;
        let pid = stream
            .peer_cred()
            .ok()
            .and_then(|c| c.pid())
            .and_then(|p| u32::try_from(p).ok());
        Ok(Conn::admit(shared, Box::new(stream), pid))
    }

    fn close(self) {
        drop(self.listener);
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(windows)]
impl Listener {
    fn bind(config: &IpcServerConfig) -> Result<Self, IpcError> {
        gw_shim::spec::validate_endpoint(&config.endpoint)
            .map_err(|e| IpcError::Config(e.to_string()))?;
        let woven_sid = match &config.woven_sid {
            Some(sid) => sid.clone(),
            None => crate::keystore_windows_ffi::current_user_sid()?,
        };
        let sddl = pipe_sddl(&woven_sid, config.game_sid.as_deref())?;
        let next = super::ipc_windows_ffi::create_pipe_instance(&config.endpoint, true, &sddl)
            .map_err(|error| {
                tracing::warn!(%error, endpoint = %config.endpoint, "cannot create the first pipe instance");
                IpcError::EndpointInUse(config.endpoint.clone())
            })?;
        Ok(Self { next, sddl })
    }

    async fn accept(&mut self, shared: &Arc<Shared>) -> std::io::Result<Option<Conn>> {
        self.next.connect().await?;
        let fresh = super::ipc_windows_ffi::create_pipe_instance(
            &shared.config.endpoint,
            false,
            &self.sddl,
        )?;
        let connected = std::mem::replace(&mut self.next, fresh);
        let pid = super::ipc_windows_ffi::client_pid(&connected).ok();
        Ok(Conn::admit(shared, Box::new(connected), pid))
    }

    fn close(self) {
        drop(self.next);
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

struct Conn {
    stream: Box<dyn Stream>,
    pid: Option<u32>,
    permit: tokio::sync::OwnedSemaphorePermit,
}

/// The result of a successful handshake.
struct Attached {
    server_id: Uuid,
    record: RuntimeRecord,
    protocol: u16,
    shim_version: String,
    pid: u32,
}

impl Conn {
    fn admit(shared: &Arc<Shared>, stream: Box<dyn Stream>, pid: Option<u32>) -> Option<Self> {
        if let Ok(permit) = Arc::clone(&shared.pending).try_acquire_owned() {
            Some(Self {
                stream,
                pid,
                permit,
            })
        } else {
            shared.counters.busy.fetch_add(1, Ordering::Relaxed);
            shared.warn(
                None,
                "runtime IPC: too many connections in the handshake; closing one".to_owned(),
            );
            None
        }
    }

    async fn run(self, shared: Arc<Shared>, stop: CancellationToken) {
        let Self {
            mut stream,
            pid,
            permit,
        } = self;
        let outcome = timeout(
            shared.config.handshake_timeout,
            authenticate(&shared, &mut stream, pid),
        )
        .await;
        drop(permit);
        let attached = match outcome {
            Ok(Ok(attached)) => attached,
            Ok(Err(())) => return,
            Err(_) => {
                shared.counters.frame.fetch_add(1, Ordering::Relaxed);
                shared.warn(
                    None,
                    format!("runtime IPC: peer pid {pid:?} did not finish the handshake in time"),
                );
                return;
            }
        };
        shared.counters.accepted.fetch_add(1, Ordering::Relaxed);
        Session::run(shared, stream, attached, stop).await;
    }
}

async fn reject(stream: &mut Box<dyn Stream>, reason: RejectReason) {
    let _ = timeout(
        Duration::from_secs(1),
        write_message(stream, &Message::Rejected { reason }),
    )
    .await;
}

async fn authenticate(
    shared: &Arc<Shared>,
    stream: &mut Box<dyn Stream>,
    pid: Option<u32>,
) -> Result<Attached, ()> {
    let counters = &shared.counters;
    let hello = match read_message(stream).await {
        Ok(message) => message,
        Err(FrameError::Closed) => return Err(()),
        Err(error) => {
            counters.frame.fetch_add(1, Ordering::Relaxed);
            shared.warn(
                None,
                format!("runtime IPC: closing a connection from pid {pid:?}: {error}"),
            );
            return Err(());
        }
    };
    let Message::Hello {
        protocol: shim_protocol,
        server_id,
        launch_id,
        shim_version,
        nonce: shim_nonce,
        ..
    } = hello
    else {
        counters.frame.fetch_add(1, Ordering::Relaxed);
        shared.warn(
            None,
            format!(
                "runtime IPC: pid {pid:?} sent {} before hello",
                hello.kind()
            ),
        );
        reject(stream, RejectReason::ProtocolError).await;
        return Err(());
    };
    // `server_id` is the server's id for its primary launch step, or the channel id of one
    // of its other launch steps.
    let key = server_id.hyphenated().to_string();
    let record = match shared.runtime.get_channel(&key).await {
        Ok(Some(record)) if record.launch_id == launch_id.hyphenated().to_string() => record,
        Ok(found) => {
            counters.unknown_server.fetch_add(1, Ordering::Relaxed);
            let why = if found.is_some() {
                "a launch that is not the current one"
            } else {
                "a server without a runtime record"
            };
            shared.warn(
                Some(server_id),
                format!("runtime IPC: rejected pid {pid:?} claiming {why}"),
            );
            reject(stream, RejectReason::UnknownServer).await;
            return Err(());
        }
        Err(error) => {
            tracing::warn!(%error, server = %server_id, "cannot read the runtime record");
            reject(stream, RejectReason::UnknownServer).await;
            return Err(());
        }
    };
    let Some(protocol) = shared.config.policy.negotiate(shim_protocol) else {
        counters.protocol.fetch_add(1, Ordering::Relaxed);
        shared.warn(
            Some(server_id),
            format!("runtime IPC: shim speaks protocol {shim_protocol}, which this Woven does not accept"),
        );
        reject(stream, RejectReason::UnsupportedProtocol).await;
        return Err(());
    };
    let peer = match pid {
        Some(pid) => ipc_auth::verify_peer(&record, pid, shared.lookup.as_ref()).map(|()| pid),
        None => Err(ipc_auth::PeerRejection::Lookup {
            pid: 0,
            reason: "the OS did not report the peer pid".to_owned(),
        }),
    };
    let pid = match peer {
        Ok(pid) => pid,
        Err(rejection) => {
            counters.peer.fetch_add(1, Ordering::Relaxed);
            shared.warn(
                Some(server_id),
                format!("runtime IPC: rejected: {rejection}"),
            );
            reject(stream, RejectReason::NotAuthorized).await;
            return Err(());
        }
    };
    let Ok(Some(secret)) = shared.runtime.ipc_secret(&key).await else {
        counters.unknown_server.fetch_add(1, Ordering::Relaxed);
        shared.warn(
            Some(server_id),
            "runtime IPC: the launch secret is missing".to_owned(),
        );
        reject(stream, RejectReason::UnknownServer).await;
        return Err(());
    };
    let Ok((handshake, challenge)) =
        ServerHandshake::challenge(&secret, server_id, shim_nonce, protocol)
    else {
        return Err(());
    };
    if write_message(stream, &challenge).await.is_err() {
        return Err(());
    }
    let proof = match read_message(stream).await {
        Ok(Message::Proof { proof }) => proof,
        Ok(_) | Err(FrameError::BadSize(_) | FrameError::Decode(_)) => {
            counters.frame.fetch_add(1, Ordering::Relaxed);
            shared.warn(
                Some(server_id),
                format!("runtime IPC: pid {pid} broke the handshake"),
            );
            reject(stream, RejectReason::ProtocolError).await;
            return Err(());
        }
        // A shim that found Woven's proof wrong hangs up here; nothing to log on this side.
        Err(_) => return Err(()),
    };
    if !handshake.verify(&secret, &proof) {
        counters.proof.fetch_add(1, Ordering::Relaxed);
        shared.warn(
            Some(server_id),
            format!("runtime IPC: rejected pid {pid}: wrong launch proof"),
        );
        reject(stream, RejectReason::NotAuthorized).await;
        return Err(());
    }
    if write_message(stream, &Message::Welcome).await.is_err() {
        return Err(());
    }
    Ok(Attached {
        server_id,
        record,
        protocol,
        shim_version: truncate(shim_version, 64),
        pid,
    })
}

fn truncate(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

struct Session {
    shared: Arc<Shared>,
    server_id: Uuid,
    key: String,
    // Lines after this are new to the sink; a replay request moves it back.
    delivered: u64,
    // Highest sequence number ever delivered; what is stored, so a replay never moves the
    // stored position back.
    high: u64,
    stored: u64,
    last_store: Instant,
}

impl Session {
    async fn run(
        shared: Arc<Shared>,
        stream: Box<dyn Stream>,
        attached: Attached,
        stop: CancellationToken,
    ) {
        let server_id = attached.server_id;
        let (out_tx, mut outbound) = mpsc::channel(32);
        let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
        let replaced = shared
            .conns()
            .insert(server_id, ConnEntry { id, tx: out_tx })
            .is_some();
        if replaced {
            tracing::info!(server = %server_id, "a new shim session replaces the previous one");
        }
        shared.changed.send_modify(|g| *g += 1);
        let since = u64::try_from(attached.record.console_seq).unwrap_or(0);
        let mut session = Self {
            key: attached.record.channel().to_owned(),
            shared: Arc::clone(&shared),
            server_id,
            delivered: since,
            high: since,
            stored: since,
            last_store: Instant::now(),
        };
        let shim_protocol = i64::from(attached.protocol);
        if let Err(error) = shared
            .runtime
            .set_shim_info(&session.key, &attached.shim_version, shim_protocol)
            .await
        {
            tracing::warn!(%error, server = %server_id, "cannot store the shim version");
        }
        if let Err(error) = shared.runtime.mark_attached(&session.key, unix_now()).await {
            tracing::warn!(%error, server = %server_id, "cannot store the attach time");
        }
        tracing::info!(server = %server_id, pid = attached.pid, protocol = attached.protocol, "shim attached");
        shared
            .sink
            .deliver(
                server_id,
                ShimEvent::Attached {
                    launch_id: Uuid::parse_str(&attached.record.launch_id).unwrap_or_default(),
                    shim_version: attached.shim_version,
                    protocol: attached.protocol,
                    shim_pid: attached.pid,
                },
            )
            .await;

        let (reader, mut writer) = tokio::io::split(stream);
        let (in_tx, mut inbound) = mpsc::channel(16);
        let reader_task = tokio::spawn(read_loop(reader, in_tx));
        let mut ping = tokio::time::interval(shared.config.ping_interval);
        ping.reset();
        let mut ping_id = 0_u64;
        let mut last_inbound = Instant::now();
        let mut end = session
            .write(&mut writer, &Message::Replay { since_seq: since })
            .await
            .err();
        while end.is_none() {
            end = tokio::select! {
                () = stop.cancelled() => Some("Woven is stopping".to_owned()),
                message = inbound.recv() => match message {
                    None => Some("connection closed".to_owned()),
                    Some(message) => {
                        last_inbound = Instant::now();
                        session.inbound(message, &mut writer).await.err()
                    }
                },
                request = outbound.recv() => match request {
                    None => Some("detached".to_owned()),
                    Some(Outbound::Message(message)) => session.write(&mut writer, &message).await.err(),
                    Some(Outbound::Replay(since_seq)) => {
                        session.delivered = since_seq;
                        session.write(&mut writer, &Message::Replay { since_seq }).await.err()
                    }
                },
                _ = ping.tick() => {
                    ping_id += 1;
                    session.write(&mut writer, &Message::Ping { id: ping_id }).await.err()
                }
                () = tokio::time::sleep_until(last_inbound + shared.config.idle_timeout) => {
                    Some("no message from the shim within the idle timeout".to_owned())
                }
            };
        }
        reader_task.abort();
        session.store_seq(true).await;
        {
            let mut conns = shared.conns();
            if conns.get(&server_id).is_some_and(|c| c.id == id) {
                conns.remove(&server_id);
            }
        }
        shared.changed.send_modify(|g| *g += 1);
        let reason = end.unwrap_or_default();
        tracing::info!(server = %server_id, %reason, "shim detached");
        shared
            .sink
            .deliver(server_id, ShimEvent::Detached { reason })
            .await;
    }

    async fn write<W: AsyncWrite + Unpin>(
        &self,
        writer: &mut W,
        message: &Message,
    ) -> Result<(), String> {
        match timeout(Duration::from_secs(10), write_message(writer, message)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("the shim stopped reading".to_owned()),
        }
    }

    async fn inbound<W: AsyncWrite + Unpin>(
        &mut self,
        message: Result<Message, FrameError>,
        writer: &mut W,
    ) -> Result<(), String> {
        let message = match message {
            Ok(message) => message,
            Err(FrameError::Closed) => return Err("connection closed".to_owned()),
            Err(error) => {
                self.protocol_error(&format!("bad frame: {error}"));
                return Err(error.to_string());
            }
        };
        match message {
            Message::ConsoleLines { from_seq, lines } => self.console(from_seq, lines).await,
            Message::Exited(report) => {
                if report.signal.is_some_and(|s| !(1..=128).contains(&s)) {
                    self.protocol_error("exit report with an invalid signal");
                    return Err("invalid exit report".to_owned());
                }
                self.store_seq(true).await;
                self.shared
                    .sink
                    .deliver(self.server_id, ShimEvent::Exited(report))
                    .await;
                self.write(writer, &Message::ExitedAck).await
            }
            Message::Ping { id } => self.write(writer, &Message::Pong { id }).await,
            Message::Pong { .. } | Message::Unknown => Ok(()),
            other => {
                self.protocol_error(&format!("unexpected {} message", other.kind()));
                Err(format!("unexpected {} message", other.kind()))
            }
        }
    }

    async fn console(&mut self, from_seq: u64, lines: Vec<ConsoleLine>) -> Result<(), String> {
        let well_formed = lines.first().is_some_and(|l| l.seq == from_seq)
            && lines.windows(2).all(|w| w[1].seq == w[0].seq + 1)
            && lines.iter().all(|l| l.text.len() <= MAX_LINE_BYTES);
        if !well_formed {
            self.protocol_error("console lines out of order or over the line cap");
            return Err("malformed console lines".to_owned());
        }
        let fresh: Vec<ConsoleLine> = lines
            .into_iter()
            .filter(|l| l.seq > self.delivered)
            .collect();
        let Some(first) = fresh.first().map(|l| l.seq) else {
            return Ok(());
        };
        if first > self.delivered + 1 {
            self.shared
                .sink
                .deliver(
                    self.server_id,
                    ShimEvent::Gap {
                        first: self.delivered + 1,
                        last: first - 1,
                    },
                )
                .await;
        }
        let last = fresh.last().map_or(first, |l| l.seq);
        self.shared
            .sink
            .deliver(self.server_id, ShimEvent::Console(fresh))
            .await;
        self.delivered = last;
        self.high = self.high.max(last);
        self.store_seq(false).await;
        Ok(())
    }

    fn protocol_error(&self, detail: &str) {
        self.shared.counters.frame.fetch_add(1, Ordering::Relaxed);
        self.shared.warn(
            Some(self.server_id),
            format!("runtime IPC: closing the shim session: {detail}"),
        );
    }

    async fn store_seq(&mut self, force: bool) {
        if self.high == self.stored {
            return;
        }
        if !force && self.last_store.elapsed() < self.shared.config.seq_store_interval {
            return;
        }
        let seq = i64::try_from(self.high).unwrap_or(i64::MAX);
        match self.shared.runtime.set_console_seq(&self.key, seq).await {
            Ok(()) => {
                self.stored = self.high;
                self.last_store = Instant::now();
            }
            Err(error) => {
                tracing::warn!(%error, server = %self.server_id, "cannot store the console position");
            }
        }
    }
}

async fn read_loop<R: AsyncRead>(
    reader: tokio::io::ReadHalf<R>,
    inbound: mpsc::Sender<Result<Message, FrameError>>,
) {
    let mut reader = reader;
    loop {
        let message = read_message(&mut reader).await;
        let done = message.is_err();
        if inbound.send(message).await.is_err() || done {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use gw_shim::ipc_client::{Backoff, ClientConfig, ClientError, dial, handshake};
    use gw_shim::protocol::{
        Hex, MAX_FRAME, SECRET_LEN, Stream as LineStream, encode, generate_secret,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zeroize::Zeroizing;

    use super::*;
    use crate::keystore::Principal;
    use crate::state::{RuntimeKind, StateStore};

    #[derive(Debug, Default)]
    struct RecordingSink {
        events: StdMutex<Vec<(Uuid, ShimEvent)>>,
        warnings: StdMutex<Vec<String>>,
    }

    impl RecordingSink {
        fn events(&self) -> Vec<ShimEvent> {
            self.events
                .lock()
                .unwrap()
                .iter()
                .map(|(_, e)| e.clone())
                .collect()
        }

        fn warnings(&self) -> Vec<String> {
            self.warnings.lock().unwrap().clone()
        }
    }

    impl ShimEventSink for RecordingSink {
        fn deliver(&self, server_id: Uuid, event: ShimEvent) -> BoxFuture<'_, ()> {
            self.events.lock().unwrap().push((server_id, event));
            Box::pin(async {})
        }

        fn host_warning(&self, _server_id: Option<Uuid>, message: String) {
            self.warnings.lock().unwrap().push(message);
        }
    }

    /// Maps every pid to one unit, standing in for a systemd unit the test process is not in.
    #[derive(Debug)]
    struct FixedUnit(Option<String>);

    impl PeerLookup for FixedUnit {
        fn facts(&self, _pid: u32) -> std::io::Result<ipc_auth::PeerFacts> {
            Ok(ipc_auth::PeerFacts {
                unit: self.0.clone(),
                created_at: None,
            })
        }
    }

    fn unit_of(server: Uuid) -> String {
        format!("gw-game@{server}.service")
    }

    fn lookup_for(server: Uuid) -> Arc<dyn PeerLookup> {
        if cfg!(windows) {
            Arc::new(ipc_auth::OsPeerLookup)
        } else {
            Arc::new(FixedUnit(Some(unit_of(server))))
        }
    }

    fn endpoint(dir: &std::path::Path) -> String {
        if cfg!(windows) {
            format!(r"\\.\pipe\gw-woven-ipc-test-{}", Uuid::new_v4())
        } else {
            let sock = dir.join("run");
            std::fs::create_dir(&sock).unwrap();
            sock.join("runtime.sock").to_string_lossy().into_owned()
        }
    }

    /// A runtime record naming the test process as the shim.
    fn record(server: Uuid, launch: Uuid) -> RuntimeRecord {
        let pid = i64::from(std::process::id());
        if cfg!(windows) {
            let mut record = RuntimeRecord::new(
                server.to_string(),
                launch.to_string(),
                RuntimeKind::WindowsJob,
                unix_now(),
            );
            record.shim_pid = Some(pid);
            #[cfg(windows)]
            {
                record.shim_created_at =
                    Some(ipc_auth::process_created_at(std::process::id()).unwrap());
            }
            record
        } else {
            let mut record = RuntimeRecord::new(
                server.to_string(),
                launch.to_string(),
                RuntimeKind::Systemd,
                unix_now(),
            );
            record.unit_name = Some(unit_of(server));
            record.main_pid = Some(pid);
            record
        }
    }

    struct Rig {
        _dir: tempfile::TempDir,
        state: StateStore,
        endpoint: String,
        server: Uuid,
        launch: Uuid,
        secret: Zeroizing<Vec<u8>>,
        sink: Arc<RecordingSink>,
        handle: IpcHandle,
        stop: CancellationToken,
        task: tokio::task::JoinHandle<()>,
    }

    impl Rig {
        async fn start(policy: ProtocolPolicy, change: impl FnOnce(&mut RuntimeRecord)) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
                .await
                .unwrap();
            let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
            let secret = generate_secret().unwrap();
            let mut rec = record(server, launch);
            change(&mut rec);
            state.runtime.register_launch(&rec, &secret).await.unwrap();
            let endpoint = endpoint(dir.path());
            let mut config = IpcServerConfig::new(endpoint.clone());
            config.policy = policy;
            config.handshake_timeout = Duration::from_secs(3);
            let sink = Arc::new(RecordingSink::default());
            let ipc = RuntimeIpc::bind(
                config,
                state.runtime.clone(),
                lookup_for(server),
                Arc::clone(&sink) as Arc<dyn ShimEventSink>,
            )
            .unwrap();
            let handle = ipc.handle();
            let stop = CancellationToken::new();
            let task = tokio::spawn(ipc.serve(stop.clone()));
            Self {
                _dir: dir,
                state,
                endpoint,
                server,
                launch,
                secret,
                sink,
                handle,
                stop,
                task,
            }
        }

        fn client(&self, secret: &[u8], policy: ProtocolPolicy) -> ClientConfig {
            ClientConfig {
                endpoint: self.endpoint.clone(),
                server_id: self.server,
                launch_id: self.launch,
                secret: Arc::new(Zeroizing::new(secret.to_vec())),
                policy,
                shim_version: "test".to_owned(),
                backoff: Backoff::default(),
            }
        }

        async fn attach(&self, policy: ProtocolPolicy) -> Result<(TestConn, u16), ClientError> {
            let mut stream = dial(&self.endpoint).await.map_err(ClientError::Connect)?;
            let protocol = handshake(&mut stream, &self.client(&self.secret, policy)).await?;
            Ok((TestConn(stream), protocol))
        }

        async fn shutdown(self) {
            self.stop.cancel();
            tokio::time::timeout(Duration::from_secs(10), self.task)
                .await
                .unwrap()
                .unwrap();
        }
    }

    #[cfg(unix)]
    type Transport = tokio::net::UnixStream;
    #[cfg(windows)]
    type Transport = tokio::net::windows::named_pipe::NamedPipeClient;

    struct TestConn(Transport);

    impl TestConn {
        async fn read(&mut self) -> Result<Message, FrameError> {
            tokio::time::timeout(Duration::from_secs(5), read_message(&mut self.0))
                .await
                .unwrap_or(Err(FrameError::Closed))
        }

        async fn write(&mut self, message: &Message) {
            write_message(&mut self.0, message).await.unwrap();
        }
    }

    async fn wait_for(sink: &RecordingSink, what: impl Fn(&[ShimEvent]) -> bool) {
        for _ in 0..100 {
            if what(&sink.events()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("events never matched: {:?}", sink.events());
    }

    fn line(seq: u64, text: &str) -> ConsoleLine {
        ConsoleLine {
            seq,
            stream: LineStream::Out,
            at_ms: 1,
            text: text.to_owned(),
        }
    }

    #[tokio::test]
    async fn an_authenticated_shim_streams_console_and_takes_requests() {
        let rig = Rig::start(ProtocolPolicy::default(), |r| r.console_seq = 2).await;
        let (mut conn, protocol) = rig.attach(ProtocolPolicy::default()).await.unwrap();
        assert_eq!(protocol, 1);
        assert_eq!(conn.read().await.unwrap(), Message::Replay { since_seq: 2 });
        assert!(
            rig.handle
                .wait_attached(rig.server, Duration::from_secs(5))
                .await
        );

        // Lines 1..=2 were delivered before; 3 is new, 5 follows a gap at 4.
        conn.write(&Message::ConsoleLines {
            from_seq: 1,
            lines: vec![line(1, "old"), line(2, "old"), line(3, "three")],
        })
        .await;
        conn.write(&Message::ConsoleLines {
            from_seq: 5,
            lines: vec![line(5, "five")],
        })
        .await;
        wait_for(&rig.sink, |e| {
            e.iter()
                .any(|e| matches!(e, ShimEvent::Console(l) if l[0].seq == 5))
        })
        .await;
        let events = rig.sink.events();
        assert!(
            matches!(&events[0], ShimEvent::Attached { protocol: 1, shim_version, .. } if shim_version == "test")
        );
        assert_eq!(events[1], ShimEvent::Console(vec![line(3, "three")]));
        assert_eq!(events[2], ShimEvent::Gap { first: 4, last: 4 });
        assert_eq!(events[3], ShimEvent::Console(vec![line(5, "five")]));

        rig.handle.send_stdin(rig.server, "say hi").await.unwrap();
        assert_eq!(
            conn.read().await.unwrap(),
            Message::Stdin {
                line: "say hi".to_owned()
            }
        );
        assert!(matches!(
            rig.handle.send_stdin(rig.server, "two\nlines").await,
            Err(IpcError::InvalidInput(_))
        ));
        rig.handle
            .request_stop(rig.server, StopMode::Graceful)
            .await
            .unwrap();
        assert_eq!(
            conn.read().await.unwrap(),
            Message::Stop {
                mode: StopMode::Graceful
            }
        );
        rig.handle.replay_since(rig.server, 0).await.unwrap();
        assert_eq!(conn.read().await.unwrap(), Message::Replay { since_seq: 0 });

        let report = ExitReport {
            code: Some(0),
            signal: None,
            at: 5,
            reason: gw_shim::protocol::ExitReason::Stop,
            last_seq: 5,
        };
        conn.write(&Message::Exited(report.clone())).await;
        assert_eq!(conn.read().await.unwrap(), Message::ExitedAck);
        wait_for(&rig.sink, |e| {
            e.contains(&ShimEvent::Exited(report.clone()))
        })
        .await;

        let stored = rig
            .state
            .runtime
            .get(&rig.server.to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.console_seq, 5);
        assert_eq!(stored.shim_version.as_deref(), Some("test"));
        assert_eq!(stored.shim_protocol, Some(1));
        assert!(stored.last_attached_at.is_some());
        assert_eq!(rig.handle.stats().accepted, 1);

        drop(conn);
        wait_for(&rig.sink, |e| {
            e.iter().any(|e| matches!(e, ShimEvent::Detached { .. }))
        })
        .await;
        assert!(!rig.handle.is_attached(rig.server));
        assert!(matches!(
            rig.handle.send_stdin(rig.server, "x").await,
            Err(IpcError::NotAttached(_))
        ));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn a_peer_with_the_wrong_pid_is_rejected() {
        let rig = Rig::start(ProtocolPolicy::default(), |r| {
            let other = i64::from(std::process::id()) + 1;
            r.main_pid = r.main_pid.map(|_| other);
            r.shim_pid = r.shim_pid.map(|_| other);
        })
        .await;
        let error = rig.attach(ProtocolPolicy::default()).await.err().unwrap();
        assert!(
            matches!(error, ClientError::Rejected(RejectReason::NotAuthorized)),
            "{error}"
        );
        assert_eq!(rig.handle.stats().rejected_peer, 1);
        assert!(rig.sink.warnings()[0].contains("is not the recorded shim pid"));
        assert!(!rig.handle.is_attached(rig.server));
        rig.shutdown().await;
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_peer_in_another_unit_is_rejected() {
        let rig = Rig::start(ProtocolPolicy::default(), |r| {
            r.unit_name = Some(unit_of(Uuid::new_v4()));
        })
        .await;
        let error = rig.attach(ProtocolPolicy::default()).await.err().unwrap();
        assert!(
            matches!(error, ClientError::Rejected(RejectReason::NotAuthorized)),
            "{error}"
        );
        assert_eq!(rig.handle.stats().rejected_peer, 1);
        assert!(rig.sink.warnings()[0].contains("is in unit"));
        rig.shutdown().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_peer_with_the_wrong_creation_time_is_rejected() {
        let rig = Rig::start(ProtocolPolicy::default(), |r| {
            r.shim_created_at = r.shim_created_at.map(|t| t + 1);
        })
        .await;
        let error = rig.attach(ProtocolPolicy::default()).await.err().unwrap();
        assert!(
            matches!(error, ClientError::Rejected(RejectReason::NotAuthorized)),
            "{error}"
        );
        assert_eq!(rig.handle.stats().rejected_peer, 1);
        assert!(rig.sink.warnings()[0].contains("was created at"));
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn a_wrong_proof_is_rejected_and_a_wrong_secret_never_proves_woven() {
        let rig = Rig::start(ProtocolPolicy::default(), |_| {}).await;

        // A client holding another secret refuses Woven's proof and proves nothing.
        let mut stream = dial(&rig.endpoint).await.unwrap();
        let other = vec![1_u8; SECRET_LEN];
        let error = handshake(&mut stream, &rig.client(&other, ProtocolPolicy::default()))
            .await
            .err()
            .unwrap();
        assert!(matches!(error, ClientError::ServerProofInvalid), "{error}");
        drop(stream);

        // A raw peer that answers the challenge with a wrong MAC is rejected by Woven.
        let mut conn = TestConn(dial(&rig.endpoint).await.unwrap());
        conn.write(&Message::Hello {
            protocol: 1,
            server_id: rig.server,
            launch_id: rig.launch,
            shim_version: "raw".to_owned(),
            pid: std::process::id(),
            nonce: gw_shim::protocol::nonce().unwrap(),
        })
        .await;
        assert!(matches!(
            conn.read().await.unwrap(),
            Message::Challenge { .. }
        ));
        conn.write(&Message::Proof {
            proof: Hex::new(vec![0; 32]),
        })
        .await;
        assert_eq!(
            conn.read().await.unwrap(),
            Message::Rejected {
                reason: RejectReason::NotAuthorized
            }
        );
        for _ in 0..50 {
            if rig.handle.stats().rejected_proof == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(rig.handle.stats().rejected_proof, 1);
        assert_eq!(rig.handle.stats().accepted, 0);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn unknown_servers_and_stale_launches_are_rejected() {
        let rig = Rig::start(ProtocolPolicy::default(), |_| {}).await;
        for (server, launch) in [(Uuid::new_v4(), rig.launch), (rig.server, Uuid::new_v4())] {
            let mut config = rig.client(&rig.secret, ProtocolPolicy::default());
            config.server_id = server;
            config.launch_id = launch;
            let mut stream = dial(&rig.endpoint).await.unwrap();
            let error = handshake(&mut stream, &config).await.err().unwrap();
            assert!(
                matches!(error, ClientError::Rejected(RejectReason::UnknownServer)),
                "{error}"
            );
        }
        assert_eq!(rig.handle.stats().rejected_unknown_server, 2);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn a_frame_over_the_cap_closes_the_connection() {
        let rig = Rig::start(ProtocolPolicy::default(), |_| {}).await;
        let mut conn = dial(&rig.endpoint).await.unwrap();
        let len = u32::try_from(MAX_FRAME + 1).unwrap().to_be_bytes();
        conn.write_all(&len).await.unwrap();
        // Woven must not wait for the announced body.
        let _ = conn.write_all(&[b'{'; 128]).await;
        let mut buf = [0_u8; 16];
        let read = tokio::time::timeout(Duration::from_secs(5), conn.read(&mut buf))
            .await
            .expect("Woven kept the connection open");
        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
        assert_eq!(rig.handle.stats().rejected_frame, 1);
        assert!(rig.sink.warnings()[0].contains("outside the allowed size"));

        // The same cap applies after the handshake: the session is closed.
        let (mut conn, _) = rig.attach(ProtocolPolicy::default()).await.unwrap();
        assert!(matches!(conn.read().await.unwrap(), Message::Replay { .. }));
        conn.0.write_all(&len).await.unwrap();
        let _ = conn.0.write_all(&[b'{'; 128]).await;
        wait_for(&rig.sink, |e| {
            e.iter().any(|e| matches!(e, ShimEvent::Detached { .. }))
        })
        .await;
        assert_eq!(rig.handle.stats().rejected_frame, 2);
        rig.shutdown().await;
    }

    #[tokio::test]
    async fn woven_at_protocol_n_accepts_a_shim_at_n_minus_1() {
        let woven = ProtocolPolicy {
            current: 2,
            oldest: 1,
        };
        let rig = Rig::start(woven, |_| {}).await;
        let old_shim = ProtocolPolicy {
            current: 1,
            oldest: 1,
        };
        let (mut conn, protocol) = rig.attach(old_shim).await.unwrap();
        assert_eq!(protocol, 1);
        assert!(matches!(conn.read().await.unwrap(), Message::Replay { .. }));
        wait_for(&rig.sink, |e| {
            matches!(e.first(), Some(ShimEvent::Attached { protocol: 1, .. }))
        })
        .await;
        drop(conn);

        // A shim that only speaks a newer version gets a version it refuses.
        let new_only = ProtocolPolicy {
            current: 3,
            oldest: 3,
        };
        let error = rig.attach(new_only).await.err().unwrap();
        assert!(matches!(error, ClientError::Protocol(2)), "{error}");
        rig.shutdown().await;

        // A Woven that dropped version 1 refuses the old shim.
        let strict = Rig::start(
            ProtocolPolicy {
                current: 3,
                oldest: 2,
            },
            |_| {},
        )
        .await;
        let error = strict.attach(old_shim).await.err().unwrap();
        assert!(
            matches!(
                error,
                ClientError::Rejected(RejectReason::UnsupportedProtocol)
            ),
            "{error}"
        );
        assert_eq!(strict.handle.stats().rejected_protocol, 1);
        strict.shutdown().await;
    }

    #[tokio::test]
    async fn rejection_warnings_are_rate_limited() {
        let rig = Rig::start(ProtocolPolicy::default(), |_| {}).await;
        for _ in 0..(WARNS_PER_WINDOW + 5) {
            let mut config = rig.client(&rig.secret, ProtocolPolicy::default());
            config.server_id = Uuid::new_v4();
            let mut stream = dial(&rig.endpoint).await.unwrap();
            assert!(handshake(&mut stream, &config).await.is_err());
        }
        assert_eq!(
            rig.handle.stats().rejected_unknown_server,
            u64::from(WARNS_PER_WINDOW + 5)
        );
        assert_eq!(rig.sink.warnings().len(), WARNS_PER_WINDOW as usize);
        rig.shutdown().await;
    }

    #[test]
    fn pipe_sddl_grants_only_system_woven_and_the_game_user() {
        assert_eq!(
            pipe_sddl("S-1-5-80-1-2", Some("S-1-5-21-9-8-1001")).unwrap(),
            "D:P(A;;GA;;;SY)(A;;GA;;;S-1-5-80-1-2)(A;;0x00100083;;;S-1-5-21-9-8-1001)"
        );
        assert!(pipe_sddl("S-1-5-80-1-2)(A;;GA;;;WD", None).is_err());
        assert!(pipe_sddl("S-1-5-80", Some("WD")).is_err());
        assert!(pipe_sddl("S-1-", None).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unsafe_socket_directory_or_a_planted_file_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let bind = |endpoint: String| {
            RuntimeIpc::bind(
                IpcServerConfig::new(endpoint),
                state.runtime.clone(),
                Arc::new(FixedUnit(None)),
                Arc::new(LogOnlySink),
            )
        };
        let result = bind(open.join("runtime.sock").to_string_lossy().into_owned());
        assert!(
            matches!(result, Err(IpcError::EndpointUnsafe(_))),
            "{result:?}"
        );

        let safe = dir.path().join("safe");
        std::fs::create_dir(&safe).unwrap();
        std::fs::set_permissions(&safe, std::fs::Permissions::from_mode(0o750)).unwrap();
        let planted = safe.join("runtime.sock");
        std::fs::write(&planted, b"not a socket").unwrap();
        let result = bind(planted.to_string_lossy().into_owned());
        assert!(
            matches!(result, Err(IpcError::EndpointInUse(_))),
            "{result:?}"
        );

        std::fs::remove_file(&planted).unwrap();
        let ipc = bind(planted.to_string_lossy().into_owned()).unwrap();
        let mode = std::fs::metadata(&planted).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o660);
        drop(ipc);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_squatted_pipe_name_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let name = format!(r"\\.\pipe\gw-woven-ipc-squat-{}", Uuid::new_v4());
        let squatter = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)
            .unwrap();
        let result = RuntimeIpc::bind(
            IpcServerConfig::new(name.clone()),
            state.runtime.clone(),
            Arc::new(ipc_auth::OsPeerLookup),
            Arc::new(LogOnlySink),
        );
        assert!(
            matches!(result, Err(IpcError::EndpointInUse(_))),
            "{result:?}"
        );
        drop(squatter);
        RuntimeIpc::bind(
            IpcServerConfig::new(name),
            state.runtime.clone(),
            Arc::new(ipc_auth::OsPeerLookup),
            Arc::new(LogOnlySink),
        )
        .unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn the_pipe_dacl_grants_system_woven_and_the_game_user_only() {
        use std::os::windows::fs::OpenOptionsExt;

        use crate::keystore_windows_ffi::{AceKind, current_user_sid, query};

        const READ_CONTROL: u32 = 0x0002_0000;
        const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let name = format!(r"\\.\pipe\gw-woven-ipc-dacl-{}", Uuid::new_v4());
        let game = "S-1-5-21-1111111111-2222222222-3333333333-1001";
        let mut config = IpcServerConfig::new(name.clone());
        config.game_sid = Some(game.to_owned());
        let ipc = RuntimeIpc::bind(
            config,
            state.runtime.clone(),
            Arc::new(ipc_auth::OsPeerLookup),
            Arc::new(LogOnlySink),
        )
        .unwrap();
        let file = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL)
            .open(&name)
            .unwrap();
        let info = query(&file).unwrap();
        assert!(info.dacl_present && info.protected, "{info:?}");
        let me = current_user_sid().unwrap();
        let aces: Vec<(AceKind, u32, String)> = info
            .aces
            .iter()
            .map(|a| (a.kind, a.mask, a.sid.clone().unwrap()))
            .collect();
        assert_eq!(
            aces,
            vec![
                (AceKind::Allow, FILE_ALL_ACCESS, "S-1-5-18".to_owned()),
                (AceKind::Allow, FILE_ALL_ACCESS, me),
                (AceKind::Allow, 0x0010_0083, game.to_owned()),
            ]
        );
        drop(file);
        drop(ipc);
    }

    #[tokio::test]
    async fn encoded_frames_from_the_shim_crate_are_read_here() {
        // The two crates share one codec; a sanity check that the length prefix is big-endian.
        let frame = encode(&Message::Welcome).unwrap();
        assert_eq!(
            &frame[..4],
            &u32::try_from(frame.len() - 4).unwrap().to_be_bytes()
        );
    }
}
