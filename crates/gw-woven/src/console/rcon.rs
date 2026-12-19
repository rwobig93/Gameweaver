//! A small Source RCON client (also spoken by Minecraft and most games with RCON).
//!
//! Wire format: little-endian `size: i32` (the bytes that follow), `id: i32`, `type: i32`, the
//! body and two NUL bytes. Woven authenticates with type 3 (`SERVERDATA_AUTH`), answered by
//! type 2 with the same id or with id -1 for a wrong password, then sends the command as type
//! 2 (`SERVERDATA_EXECCOMMAND`) followed by an empty type 0 packet. Replies to the command come
//! as type 0 packets with the command's id; because servers answer in order, the reply to the
//! empty packet marks the end of a reply split over several packets. Servers that ignore the
//! empty packet end the reply by going quiet.
//!
//! Everything is bounded: connections go to loopback only, each exchange has one deadline,
//! packets over [`MAX_PACKET_BYTES`] and replies over [`MAX_RCON_REPLY_BYTES`] end the read,
//! and the password never appears in logs, errors or `Debug` output.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_gamedef::{Placeholder, PortRole};
use gw_protocol::console::clean_text;
use gw_protocol::limits::MAX_RCON_REPLY_BYTES;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::runtime::launch::{self, LaunchValueSource};
use crate::runtime::native::RconStop;
use crate::state::StateStore;

/// Packet type of the login request.
pub const SERVERDATA_AUTH: i32 = 3;
/// Packet type of the login answer.
pub const SERVERDATA_AUTH_RESPONSE: i32 = 2;
/// Packet type of a command.
pub const SERVERDATA_EXECCOMMAND: i32 = 2;
/// Packet type of a reply.
pub const SERVERDATA_RESPONSE_VALUE: i32 = 0;
/// Largest packet accepted from a game, `size` field included. Games send at most 4 KiB of
/// body per packet; the slack allows for servers that pad.
pub const MAX_PACKET_BYTES: usize = 16 * 1024;
/// Longest body Woven sends; Source servers read packets of at most 4096 bytes.
pub const MAX_BODY_BYTES: usize = 4096 - 14;
/// Longest password accepted.
pub const MAX_PASSWORD_BYTES: usize = 512;

const AUTH_ID: i32 = 1;
const COMMAND_ID: i32 = 2;
const END_ID: i32 = 3;
/// Packets read before an exchange is given up as a protocol error.
const MAX_PACKETS: usize = 1024;

/// Time limits of one exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RconLimits {
    /// Connect, login, command and reply together.
    pub deadline: Duration,
    /// After a reply packet, how long silence counts as the end of the reply.
    pub quiet: Duration,
}

impl Default for RconLimits {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(10),
            quiet: Duration::from_millis(500),
        }
    }
}

/// A game's reply to a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RconReply {
    /// The reply, cleaned of control characters except line feeds and colour sequences.
    pub text: String,
    /// The reply was longer than [`MAX_RCON_REPLY_BYTES`] and was cut.
    pub truncated: bool,
}

/// Why an RCON exchange failed. Messages never contain the password or the command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RconError {
    /// The server is not managed by this host.
    #[error("the server is not managed by this host")]
    UnknownServer,
    /// The server has no RCON port or password.
    #[error("RCON is not configured for this server: {0}")]
    NotConfigured(&'static str),
    /// The command or password cannot be sent.
    #[error("{0}")]
    InvalidInput(&'static str),
    /// Nothing accepted the connection.
    #[error("cannot connect to the RCON port: {0}")]
    Unreachable(String),
    /// The game refused the password.
    #[error("the game refused the RCON password")]
    AuthFailed,
    /// The exchange did not finish in time.
    #[error("the game did not answer over RCON in time")]
    Timeout,
    /// The game broke the protocol.
    #[error("RCON protocol error: {0}")]
    Protocol(&'static str),
}

impl RconError {
    /// Stable failure code for command results.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnknownServer => "unknown_server",
            Self::NotConfigured(_) => "rcon_not_configured",
            Self::InvalidInput(_) => "invalid_input",
            Self::Unreachable(_) => "rcon_unreachable",
            Self::AuthFailed => "rcon_auth_failed",
            Self::Timeout => "rcon_timeout",
            Self::Protocol(_) => "rcon_protocol",
        }
    }
}

/// An RCON password; `Debug` never prints it and the memory is cleared on drop.
#[derive(Clone)]
pub struct RconPassword(Zeroizing<String>);

impl RconPassword {
    /// Wraps `password`.
    pub fn new(password: impl Into<String>) -> Self {
        Self(Zeroizing::new(password.into()))
    }

    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RconPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RconPassword(<redacted>)")
    }
}

/// Where a server's RCON listens and how to log in.
#[derive(Debug, Clone)]
pub struct RconTarget {
    /// Loopback port.
    pub port: u16,
    /// Password.
    pub password: RconPassword,
}

/// Finds the RCON port and password of a server.
pub trait RconTargets: fmt::Debug + Send + Sync + 'static {
    /// The target of `server_id`.
    fn target(&self, server_id: Uuid) -> BoxFuture<'_, Result<RconTarget, RconError>>;
}

/// The targets of the native runtime: the launch values (RCON port and password) of each
/// server, read through the same [`LaunchValueSource`] the runtime starts servers with.
#[derive(Debug)]
pub struct LaunchValueTargets {
    state: StateStore,
    values: Arc<dyn LaunchValueSource>,
}

impl LaunchValueTargets {
    /// Targets from `values` for the servers in `state`.
    pub fn new(state: StateStore, values: Arc<dyn LaunchValueSource>) -> Self {
        Self { state, values }
    }
}

impl RconTargets for LaunchValueTargets {
    fn target(&self, server_id: Uuid) -> BoxFuture<'_, Result<RconTarget, RconError>> {
        Box::pin(async move {
            let record = self
                .state
                .servers
                .get(&server_id.to_string())
                .await
                .map_err(|_| RconError::NotConfigured("the server record cannot be read"))?
                .ok_or(RconError::UnknownServer)?;
            let definition = launch::definition(&record)
                .map_err(|_| RconError::NotConfigured("the game definition cannot be read"))?;
            let values = self
                .values
                .values(&record, &definition)
                .await
                .map_err(|_| RconError::NotConfigured("the launch values cannot be read"))?;
            let port = values
                .ports
                .get(&PortRole::Rcon)
                .copied()
                .or_else(|| {
                    values
                        .placeholders
                        .get(Placeholder::RconPort)
                        .and_then(|p| p.parse().ok())
                })
                .filter(|port| *port != 0)
                .ok_or(RconError::NotConfigured("no RCON port"))?;
            let password = values
                .placeholders
                .get(Placeholder::RconPassword)
                .filter(|p| !p.is_empty())
                .ok_or(RconError::NotConfigured("no RCON password"))?;
            Ok(RconTarget {
                port,
                password: RconPassword::new(password),
            })
        })
    }
}

/// Sends commands to game servers over RCON on loopback; also the runtime's [`RconStop`].
#[derive(Debug, Clone)]
pub struct RconClient {
    targets: Arc<dyn RconTargets>,
    limits: RconLimits,
}

impl RconClient {
    /// A client finding servers through `targets`.
    pub fn new(targets: Arc<dyn RconTargets>) -> Self {
        Self {
            targets,
            limits: RconLimits::default(),
        }
    }

    /// The same client with other time limits.
    #[must_use]
    pub const fn with_limits(mut self, limits: RconLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Sends `command` to `server_id` and returns its reply.
    pub async fn execute(&self, server_id: Uuid, command: &str) -> Result<RconReply, RconError> {
        let target = self.targets.target(server_id).await?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, target.port));
        exchange(addr, &target.password, command, self.limits).await
    }
}

impl RconStop for RconClient {
    fn send<'a>(&'a self, server_id: Uuid, command: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.execute(server_id, command)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }
}

/// Logs in to the RCON server at `addr` (which must be a loopback address), runs `command` and
/// returns the reply, all within `limits.deadline`.
pub async fn exchange(
    addr: SocketAddr,
    password: &RconPassword,
    command: &str,
    limits: RconLimits,
) -> Result<RconReply, RconError> {
    if !addr.ip().is_loopback() {
        return Err(RconError::InvalidInput("RCON connects to loopback only"));
    }
    check_body(
        password.expose(),
        MAX_PASSWORD_BYTES,
        "the RCON password is too long",
        "the RCON password contains a line break or NUL",
    )?;
    if command.is_empty() {
        return Err(RconError::InvalidInput("the command is empty"));
    }
    check_body(
        command,
        MAX_BODY_BYTES,
        "the command is too long for RCON",
        "the command must be one line without NUL",
    )?;
    let deadline = Instant::now() + limits.deadline;
    let mut stream = timeout_at(deadline, TcpStream::connect(addr))
        .await
        .map_err(|_| RconError::Timeout)?
        .map_err(|e| RconError::Unreachable(e.kind().to_string()))?;
    let _ = stream.set_nodelay(true);
    let result = session(&mut stream, password, command, deadline, limits.quiet).await;
    let _ = stream.shutdown().await;
    result
}

fn check_body(
    text: &str,
    max: usize,
    too_long: &'static str,
    bad_char: &'static str,
) -> Result<(), RconError> {
    if text.len() > max {
        return Err(RconError::InvalidInput(too_long));
    }
    if text.contains(['\0', '\r', '\n']) {
        return Err(RconError::InvalidInput(bad_char));
    }
    Ok(())
}

async fn within<T>(
    deadline: Instant,
    fut: impl Future<Output = Result<T, RconError>>,
) -> Result<T, RconError> {
    timeout_at(deadline, fut)
        .await
        .map_err(|_| RconError::Timeout)?
}

async fn session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    password: &RconPassword,
    command: &str,
    deadline: Instant,
    quiet: Duration,
) -> Result<RconReply, RconError> {
    within(
        deadline,
        write_packet(stream, AUTH_ID, SERVERDATA_AUTH, password.expose()),
    )
    .await?;
    let mut read = 0;
    loop {
        read += 1;
        if read > MAX_PACKETS {
            return Err(RconError::Protocol("too many packets during login"));
        }
        let packet = within(deadline, read_packet(stream)).await?;
        match (packet.kind, packet.id) {
            (SERVERDATA_AUTH_RESPONSE, -1) => return Err(RconError::AuthFailed),
            (SERVERDATA_AUTH_RESPONSE, AUTH_ID) => break,
            // Source servers send an empty reply before the login answer.
            (SERVERDATA_RESPONSE_VALUE, AUTH_ID) if packet.body.is_empty() => {}
            _ => return Err(RconError::Protocol("unexpected packet during login")),
        }
    }
    within(
        deadline,
        write_packet(stream, COMMAND_ID, SERVERDATA_EXECCOMMAND, command),
    )
    .await?;
    within(
        deadline,
        write_packet(stream, END_ID, SERVERDATA_RESPONSE_VALUE, ""),
    )
    .await?;

    let mut body = Vec::new();
    let mut truncated = false;
    let mut replied = false;
    for _ in 0..MAX_PACKETS {
        let wait = if replied {
            deadline.min(Instant::now() + quiet)
        } else {
            deadline
        };
        let packet = match timeout_at(wait, read_packet(stream)).await {
            Ok(Ok(packet)) => packet,
            Ok(Err(RconError::Protocol("connection closed"))) | Err(_) if replied => break,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(RconError::Timeout),
        };
        match packet.id {
            COMMAND_ID => {
                replied = true;
                let room = MAX_RCON_REPLY_BYTES.saturating_sub(body.len());
                if packet.body.len() > room {
                    body.extend_from_slice(&packet.body[..room]);
                    truncated = true;
                    break;
                }
                body.extend_from_slice(&packet.body);
            }
            END_ID => break,
            -1 => return Err(RconError::AuthFailed),
            _ => return Err(RconError::Protocol("reply to an unknown request")),
        }
    }
    let text = String::from_utf8_lossy(&body);
    let mut text = clean_text(&text, MAX_RCON_REPLY_BYTES, true);
    while text.ends_with('\n') {
        text.pop();
    }
    Ok(RconReply { text, truncated })
}

/// One packet as read from the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// Request id it answers.
    pub id: i32,
    /// Packet type.
    pub kind: i32,
    /// Body without its terminating NULs.
    pub body: Vec<u8>,
}

/// Writes one packet; `body` must not contain NUL.
pub async fn write_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: i32,
    kind: i32,
    body: &str,
) -> Result<(), RconError> {
    let size = i32::try_from(body.len() + 10)
        .map_err(|_| RconError::InvalidInput("the packet is too large"))?;
    // The buffer may hold the password, so it is cleared after the write.
    let mut packet = Zeroizing::new(Vec::with_capacity(body.len() + 14));
    packet.extend_from_slice(&size.to_le_bytes());
    packet.extend_from_slice(&id.to_le_bytes());
    packet.extend_from_slice(&kind.to_le_bytes());
    packet.extend_from_slice(body.as_bytes());
    packet.extend_from_slice(&[0, 0]);
    writer
        .write_all(&packet)
        .await
        .map_err(|_| RconError::Protocol("connection closed"))?;
    writer
        .flush()
        .await
        .map_err(|_| RconError::Protocol("connection closed"))
}

/// Reads one packet, refusing sizes outside 10 to [`MAX_PACKET_BYTES`].
pub async fn read_packet<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Packet, RconError> {
    let mut size = [0_u8; 4];
    reader
        .read_exact(&mut size)
        .await
        .map_err(|_| RconError::Protocol("connection closed"))?;
    let size = i32::from_le_bytes(size);
    let size = usize::try_from(size)
        .ok()
        .filter(|s| (10..=MAX_PACKET_BYTES - 4).contains(s))
        .ok_or(RconError::Protocol("packet size out of range"))?;
    let mut rest = vec![0_u8; size];
    reader
        .read_exact(&mut rest)
        .await
        .map_err(|_| RconError::Protocol("connection closed"))?;
    let id = i32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
    let kind = i32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
    let mut body = rest.split_off(8);
    while body.last() == Some(&0) {
        body.pop();
    }
    Ok(Packet { id, kind, body })
}

#[cfg(test)]
#[path = "rcon/tests.rs"]
mod tests;
