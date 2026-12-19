//! The shim's side of the runtime IPC: dial Woven, prove both sides, then stream console
//! lines and take stdin and stop requests.
//!
//! The shim re-dials with backoff while Woven is unavailable (50 ms doubling to a 500 ms cap,
//! docs/dev/adr/0003), and nothing it holds depends on the connection: the game keeps
//! running, output keeps going to the log and the ring, and a new connection replays from
//! whatever sequence number Woven asks for.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadHalf};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::console_log::{Console, DiskReplay, RingBatch};
use crate::protocol::{
    ConsoleLine, ExitReport, FrameError, MAX_FRAME, Message, ProofRole, ProtocolPolicy,
    RejectReason, StopMode, nonce, read_message, verify_proof, write_message,
};

/// Room left in a frame for the `console_lines` envelope.
const BATCH_BUDGET: usize = MAX_FRAME - 1024;
/// How long each handshake step may take.
const HANDSHAKE_STEP: Duration = Duration::from_secs(5);
/// A connection with no frame from Woven for this long is dropped and re-dialled.
const IDLE_LIMIT: Duration = Duration::from_secs(60);
/// How long one frame write may block on a Woven that stopped reading.
const WRITE_LIMIT: Duration = Duration::from_secs(30);
/// Batches sent before the session loop checks for inbound messages again.
const BATCHES_PER_TURN: usize = 8;

/// Re-dial delays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// First delay after a failed dial.
    pub initial: Duration,
    /// Largest delay.
    pub max: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(50),
            max: Duration::from_millis(500),
        }
    }
}

impl Backoff {
    /// The delay after `current`.
    pub fn next(self, current: Duration) -> Duration {
        current.saturating_mul(2).min(self.max)
    }
}

/// Everything the client needs to dial and authenticate.
#[derive(Clone)]
pub struct ClientConfig {
    /// Woven's endpoint: a socket path or a pipe name.
    pub endpoint: String,
    /// The server.
    pub server_id: Uuid,
    /// The launch.
    pub launch_id: Uuid,
    /// The per-launch secret.
    pub secret: Arc<Zeroizing<Vec<u8>>>,
    /// Protocol versions this shim speaks.
    pub policy: ProtocolPolicy,
    /// Reported in `Hello`.
    pub shim_version: String,
    /// Re-dial delays.
    pub backoff: Backoff,
}

impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("endpoint", &self.endpoint)
            .field("server_id", &self.server_id)
            .field("launch_id", &self.launch_id)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

/// Why a dial or handshake failed.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The endpoint could not be reached.
    #[error("cannot reach Woven: {0}")]
    Connect(std::io::Error),
    /// Framing or transport failed.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// Woven refused the shim.
    #[error("Woven rejected the shim: {0:?}")]
    Rejected(RejectReason),
    /// The peer's proof is wrong: it does not hold the launch secret (a squatter, or a
    /// record from another launch). Nothing was proven to it.
    #[error("server proof invalid (squatter?)")]
    ServerProofInvalid,
    /// Woven chose a protocol version this shim does not speak.
    #[error("Woven chose protocol {0}, which this shim does not speak")]
    Protocol(u16),
    /// Woven sent something out of order.
    #[error("unexpected {0} message during the handshake")]
    Unexpected(&'static str),
    /// A handshake step took too long.
    #[error("the handshake timed out")]
    Timeout,
    /// The random generator failed.
    #[error("random generator failed")]
    Crypto,
}

/// Requests from Woven for the supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Write a line to the game's stdin.
    Stdin(String),
    /// Stop the game.
    Stop(StopMode),
}

#[cfg(unix)]
type Transport = tokio::net::UnixStream;
#[cfg(windows)]
type Transport = tokio::net::windows::named_pipe::NamedPipeClient;

/// Opens a connection to `endpoint`.
// Async for the Unix connect; the Windows pipe open completes at once.
#[cfg_attr(windows, allow(clippy::unused_async))]
pub async fn dial(endpoint: &str) -> std::io::Result<Transport> {
    #[cfg(unix)]
    {
        tokio::net::UnixStream::connect(endpoint).await
    }
    #[cfg(windows)]
    {
        crate::ffi_windows::open_pipe_client(endpoint)
    }
}

async fn step<T>(
    future: impl std::future::Future<Output = Result<T, FrameError>>,
) -> Result<T, ClientError> {
    timeout(HANDSHAKE_STEP, future)
        .await
        .map_err(|_| ClientError::Timeout)?
        .map_err(ClientError::from)
}

/// Runs the shim's side of the handshake on `stream` and returns the agreed protocol
/// version. Woven's proof is checked before the shim sends its own.
pub async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    config: &ClientConfig,
) -> Result<u16, ClientError> {
    let shim_nonce = nonce().map_err(|_| ClientError::Crypto)?;
    let hello = Message::Hello {
        protocol: config.policy.current,
        server_id: config.server_id,
        launch_id: config.launch_id,
        shim_version: config.shim_version.clone(),
        pid: std::process::id(),
        nonce: shim_nonce.clone(),
    };
    step(write_message(stream, &hello)).await?;
    let (protocol, woven_nonce, woven_proof) = match step(read_message(stream)).await? {
        Message::Challenge {
            protocol,
            nonce,
            proof,
        } => (protocol, nonce, proof),
        Message::Rejected { reason } => return Err(ClientError::Rejected(reason)),
        other => return Err(ClientError::Unexpected(other.kind())),
    };
    if !verify_proof(
        &config.secret,
        ProofRole::Woven,
        config.server_id,
        &shim_nonce,
        &woven_nonce,
        &woven_proof,
    ) {
        return Err(ClientError::ServerProofInvalid);
    }
    if !config.policy.accepts(protocol) {
        return Err(ClientError::Protocol(protocol));
    }
    let proof = crate::protocol::proof(
        &config.secret,
        ProofRole::Shim,
        config.server_id,
        &shim_nonce,
        &woven_nonce,
    );
    step(write_message(stream, &Message::Proof { proof })).await?;
    match step(read_message(stream)).await? {
        Message::Welcome => Ok(protocol),
        Message::Rejected { reason } => Err(ClientError::Rejected(reason)),
        other => Err(ClientError::Unexpected(other.kind())),
    }
}

/// The running client: hand it the exit report when the game ends.
#[derive(Debug)]
pub struct ClientHandle {
    exit: watch::Sender<Option<ExitReport>>,
    acked: watch::Receiver<bool>,
    attached: watch::Receiver<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl ClientHandle {
    /// Gives the client the exit report and waits up to `wait` for Woven to acknowledge it.
    /// Returns whether it did. The report is already in `last-exit.json`, so an
    /// unacknowledged report is still seen by Woven on its next start.
    pub async fn report_exit(&self, report: ExitReport, wait: Duration) -> bool {
        self.exit.send_replace(Some(report));
        let mut acked = self.acked.clone();
        timeout(wait, acked.wait_for(|a| *a))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    /// Whether a session with Woven is up.
    pub fn attached(&self) -> bool {
        *self.attached.borrow()
    }

    /// Stops the client.
    pub fn abort(&self) {
        self.task.abort();
    }
}

/// Starts the dial loop.
pub fn spawn(
    config: ClientConfig,
    console: Arc<Console>,
    control: mpsc::Sender<Control>,
) -> ClientHandle {
    let (exit_tx, exit_rx) = watch::channel(None);
    let (acked_tx, acked_rx) = watch::channel(false);
    let (attached_tx, attached_rx) = watch::channel(false);
    let task = tokio::spawn(dial_loop(
        config,
        console,
        control,
        exit_rx,
        acked_tx,
        attached_tx,
    ));
    ClientHandle {
        exit: exit_tx,
        acked: acked_rx,
        attached: attached_rx,
        task,
    }
}

async fn dial_loop(
    config: ClientConfig,
    console: Arc<Console>,
    control: mpsc::Sender<Control>,
    exit: watch::Receiver<Option<ExitReport>>,
    acked: watch::Sender<bool>,
    attached: watch::Sender<bool>,
) {
    let mut delay = config.backoff.initial;
    let mut last_error = String::new();
    loop {
        let result = async {
            let mut stream = dial(&config.endpoint).await.map_err(ClientError::Connect)?;
            let protocol = handshake(&mut stream, &config).await?;
            Ok::<_, ClientError>((stream, protocol))
        }
        .await;
        match result {
            Ok((stream, protocol)) => {
                tracing::info!(protocol, "attached to Woven");
                delay = config.backoff.initial;
                last_error.clear();
                attached.send_replace(true);
                let end = Session {
                    console: &console,
                    control: &control,
                    exit: exit.clone(),
                    acked: &acked,
                }
                .run(stream)
                .await;
                attached.send_replace(false);
                tracing::info!(reason = %end, "detached from Woven; re-dialling");
            }
            Err(error) => {
                let text = error.to_string();
                // Log each new kind of failure once, not every retry while Woven is down.
                if text != last_error {
                    if matches!(error, ClientError::Connect(_)) {
                        tracing::info!(%text, "Woven is unavailable; re-dialling");
                    } else {
                        tracing::warn!(%text, "cannot attach to Woven; re-dialling");
                    }
                    last_error = text;
                }
                tokio::time::sleep(delay).await;
                delay = config.backoff.next(delay);
            }
        }
    }
}

struct Session<'a> {
    console: &'a Arc<Console>,
    control: &'a mpsc::Sender<Control>,
    exit: watch::Receiver<Option<ExitReport>>,
    acked: &'a watch::Sender<bool>,
}

impl Session<'_> {
    async fn run<S>(mut self, stream: S) -> String
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (reader, mut writer) = tokio::io::split(stream);
        let (inbound_tx, mut inbound) = mpsc::channel(16);
        let reader_task = tokio::spawn(read_loop(reader, inbound_tx));
        let mut latest = self.console.subscribe();
        let mut cursor: Option<u64> = None;
        let mut disk: Option<DiskReplay> = None;
        let mut exit_sent = false;
        let mut last_inbound = Instant::now();
        let end = loop {
            if let Some(after) = cursor.as_mut() {
                match self.send_lines(&mut writer, after, &mut disk).await {
                    Ok(()) => {}
                    Err(error) => break error,
                }
            }
            let report = self.exit.borrow().clone();
            if let (Some(report), Some(after), false) = (report, cursor, exit_sent)
                && after >= report.last_seq
            {
                if let Err(error) = send(&mut writer, &Message::Exited(report)).await {
                    break error;
                }
                exit_sent = true;
            }
            let caught_up = cursor.is_none_or(|c| c >= self.console.last_seq());
            tokio::select! {
                message = inbound.recv() => {
                    let Some(message) = message else {
                        break "connection closed".to_owned();
                    };
                    last_inbound = Instant::now();
                    match self.handle(message, &mut writer, &mut cursor, &mut disk).await {
                        Ok(()) => {}
                        Err(error) => break error,
                    }
                }
                changed = latest.changed(), if caught_up => {
                    if changed.is_err() {
                        break "console closed".to_owned();
                    }
                }
                _ = self.exit.changed(), if !exit_sent => {}
                () = tokio::time::sleep_until(last_inbound + IDLE_LIMIT) => {
                    break "no message from Woven for 60 s".to_owned();
                }
                () = std::future::ready(()), if !caught_up => {}
            }
        };
        reader_task.abort();
        end
    }

    async fn handle<W: AsyncWrite + Unpin>(
        &mut self,
        message: Result<Message, FrameError>,
        writer: &mut W,
        cursor: &mut Option<u64>,
        disk: &mut Option<DiskReplay>,
    ) -> Result<(), String> {
        match message.map_err(|e| e.to_string())? {
            Message::Replay { since_seq } => {
                *cursor = Some(since_seq);
                *disk = None;
            }
            Message::Stdin { line } => {
                if self.exit.borrow().is_none() {
                    let _ = self.control.send(Control::Stdin(line)).await;
                }
            }
            Message::Stop { mode } => {
                if self.exit.borrow().is_none() {
                    let _ = self.control.send(Control::Stop(mode)).await;
                }
            }
            Message::Ping { id } => send(writer, &Message::Pong { id }).await?,
            Message::ExitedAck => {
                self.acked.send_replace(true);
            }
            Message::Pong { .. } | Message::Unknown => {}
            other => return Err(format!("unexpected {} message", other.kind())),
        }
        Ok(())
    }

    async fn send_lines<W: AsyncWrite + Unpin>(
        &self,
        writer: &mut W,
        after: &mut u64,
        disk: &mut Option<DiskReplay>,
    ) -> Result<(), String> {
        for _ in 0..BATCHES_PER_TURN {
            let lines = next_batch(self.console, *after, disk);
            let Some(first) = lines.first().map(|l| l.seq) else {
                return Ok(());
            };
            let last = lines.last().map_or(first, |l| l.seq);
            send(
                writer,
                &Message::ConsoleLines {
                    from_seq: first,
                    lines,
                },
            )
            .await?;
            *after = last;
        }
        Ok(())
    }
}

/// The next lines after `after`: from an ongoing disk replay, then the ring. When the ring
/// starts later, the log files fill in; lines gone from both are skipped and Woven sees the
/// gap in the sequence numbers.
fn next_batch(console: &Console, after: u64, disk: &mut Option<DiskReplay>) -> Vec<ConsoleLine> {
    if let Some(replay) = disk.as_mut() {
        let lines = replay.next_batch(BATCH_BUDGET);
        if !lines.is_empty() {
            return lines;
        }
        *disk = None;
    }
    match console.ring_after(after, BATCH_BUDGET) {
        RingBatch::Lines(lines) => lines,
        RingBatch::UpToDate => Vec::new(),
        RingBatch::Behind { ring_first } => {
            if let Some(mut replay) = console.disk_replay(after, ring_first) {
                let lines = replay.next_batch(BATCH_BUDGET);
                if !lines.is_empty() {
                    *disk = Some(replay);
                    return lines;
                }
            }
            match console.ring_after(ring_first - 1, BATCH_BUDGET) {
                RingBatch::Lines(lines) => lines,
                _ => Vec::new(),
            }
        }
    }
}

async fn send<W: AsyncWrite + Unpin>(writer: &mut W, message: &Message) -> Result<(), String> {
    match timeout(WRITE_LIMIT, write_message(writer, message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("Woven stopped reading".to_owned()),
    }
}

async fn read_loop<R: AsyncRead>(
    reader: ReadHalf<R>,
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
