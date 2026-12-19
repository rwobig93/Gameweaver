//! Valve A2S queries over UDP: INFO, PLAYER and RULES.
//!
//! Challenges (`0x41`) are answered by resending the request with the challenge. Split
//! responses (`0xFFFFFFFE` header) are reassembled in any arrival order, capped at
//! [`MAX_SPLIT_PACKETS`] datagrams. Split packets compressed with bzip2 (old Source engine)
//! are not supported; such a response returns [`QueryError::Unsupported`].

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::time::timeout;

use crate::reader::Reader;
use crate::{DEFAULT_RETRIES, DEFAULT_TIMEOUT, QueryError, ensure_loopback};

/// Most datagrams a split response may consist of.
pub const MAX_SPLIT_PACKETS: usize = 32;
/// Receive buffer size; a datagram that fills it is rejected as oversized.
const RECV_BUF: usize = 4096;
/// Longest string accepted from a server.
const MAX_STRING: usize = 512;
/// Most player or rule entries accepted.
const MAX_ENTRIES: usize = 1024;
/// Most challenge round trips per query.
const MAX_CHALLENGES: u32 = 3;
/// Largest reassembled payload.
const MAX_PAYLOAD: usize = MAX_SPLIT_PACKETS * RECV_BUF;

const SINGLE: [u8; 4] = [0xFF; 4];
const SPLIT: [u8; 4] = [0xFE, 0xFF, 0xFF, 0xFF];
const INFO_REQUEST: &[u8] = b"Source Engine Query\0";
const NO_CHALLENGE: [u8; 4] = [0xFF; 4];

const KIND_INFO: u8 = 0x49;
const KIND_PLAYER: u8 = 0x44;
const KIND_RULES: u8 = 0x45;
const KIND_CHALLENGE: u8 = 0x41;

/// Kind of server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerType {
    /// Dedicated server (`d`).
    Dedicated,
    /// Listen server (`l`).
    Listen,
    /// `SourceTV` relay (`p`).
    SourceTv,
    /// Any other byte.
    Other(u8),
}

/// Operating system of the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    /// Linux (`l`).
    Linux,
    /// Windows (`w`).
    Windows,
    /// macOS (`m` or `o`).
    Mac,
    /// Any other byte.
    Other(u8),
}

/// Extra data flags of the INFO response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtraData {
    /// Game port.
    pub port: Option<u16>,
    /// Server Steam ID.
    pub steam_id: Option<u64>,
    /// `SourceTV` port.
    pub spectator_port: Option<u16>,
    /// `SourceTV` name.
    pub spectator_name: Option<String>,
    /// Server tags.
    pub keywords: Option<String>,
    /// Game ID (the low 24 bits are the app id).
    pub game_id: Option<u64>,
}

/// Parsed `A2S_INFO` response.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    /// Protocol version.
    pub protocol: u8,
    /// Server name.
    pub name: String,
    /// Current map.
    pub map: String,
    /// Game directory.
    pub folder: String,
    /// Game name.
    pub game: String,
    /// Steam application id.
    pub app_id: u16,
    /// Players connected.
    pub players: u8,
    /// Player slots.
    pub max_players: u8,
    /// Bots.
    pub bots: u8,
    /// Server kind.
    pub server_type: ServerType,
    /// Server operating system.
    pub environment: Environment,
    /// Whether a password is required.
    pub password: bool,
    /// Whether VAC is enabled.
    pub vac: bool,
    /// Game version string.
    pub version: String,
    /// Extra data flags.
    pub extra: ExtraData,
    /// Round trip of the final request and response; zero from [`parse_info`].
    pub latency: Duration,
}

/// One entry of the `A2S_PLAYER` response.
#[derive(Debug, Clone, PartialEq)]
pub struct Player {
    /// Slot index.
    pub index: u8,
    /// Player name.
    pub name: String,
    /// Score.
    pub score: i32,
    /// Seconds connected.
    pub duration: f32,
}

/// Parsed `A2S_RULES` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules(pub Vec<(String, String)>);

/// Strips the single-packet header and returns the response kind and the body after it.
fn split_header(payload: &[u8]) -> Result<(u8, Reader<'_>), QueryError> {
    let mut reader = Reader::new(payload);
    if reader.bytes(4)? != SINGLE {
        return Err(QueryError::Invalid("missing single packet header"));
    }
    let kind = reader.u8()?;
    Ok((kind, reader))
}

fn expect_kind(payload: &[u8], expected: u8) -> Result<Reader<'_>, QueryError> {
    let (kind, reader) = split_header(payload)?;
    if kind == expected {
        Ok(reader)
    } else {
        Err(QueryError::Unexpected(kind))
    }
}

/// Parses an `A2S_INFO` payload that starts with the `0xFFFFFFFF` header.
pub fn parse_info(payload: &[u8]) -> Result<Info, QueryError> {
    let mut r = expect_kind(payload, KIND_INFO)?;
    let protocol = r.u8()?;
    let name = r.cstring(MAX_STRING)?;
    let map = r.cstring(MAX_STRING)?;
    let folder = r.cstring(MAX_STRING)?;
    let game = r.cstring(MAX_STRING)?;
    let app_id = r.u16()?;
    let players = r.u8()?;
    let max_players = r.u8()?;
    let bots = r.u8()?;
    let server_type = match r.u8()? {
        b'd' => ServerType::Dedicated,
        b'l' => ServerType::Listen,
        b'p' => ServerType::SourceTv,
        other => ServerType::Other(other),
    };
    let environment = match r.u8()? {
        b'l' => Environment::Linux,
        b'w' => Environment::Windows,
        b'm' | b'o' => Environment::Mac,
        other => Environment::Other(other),
    };
    let password = r.u8()? != 0;
    let vac = r.u8()? != 0;
    if app_id == 2400 {
        // The Ship adds mode, witnesses and duration.
        r.bytes(3)?;
    }
    let version = r.cstring(MAX_STRING)?;
    let mut extra = ExtraData::default();
    if let Ok(flags) = r.u8() {
        if flags & 0x80 != 0 {
            extra.port = Some(r.u16()?);
        }
        if flags & 0x10 != 0 {
            extra.steam_id = Some(r.u64()?);
        }
        if flags & 0x40 != 0 {
            extra.spectator_port = Some(r.u16()?);
            extra.spectator_name = Some(r.cstring(MAX_STRING)?);
        }
        if flags & 0x20 != 0 {
            extra.keywords = Some(r.cstring(MAX_STRING)?);
        }
        if flags & 0x01 != 0 {
            extra.game_id = Some(r.u64()?);
        }
    }
    Ok(Info {
        protocol,
        name,
        map,
        folder,
        game,
        app_id,
        players,
        max_players,
        bots,
        server_type,
        environment,
        password,
        vac,
        version,
        extra,
        latency: Duration::ZERO,
    })
}

/// Parses an `A2S_PLAYER` payload that starts with the `0xFFFFFFFF` header.
pub fn parse_players(payload: &[u8]) -> Result<Vec<Player>, QueryError> {
    let mut r = expect_kind(payload, KIND_PLAYER)?;
    let count = usize::from(r.u8()?);
    let mut players = Vec::with_capacity(count);
    for _ in 0..count {
        players.push(Player {
            index: r.u8()?,
            name: r.cstring(MAX_STRING)?,
            score: r.i32()?,
            duration: r.f32()?,
        });
    }
    Ok(players)
}

/// Parses an `A2S_RULES` payload that starts with the `0xFFFFFFFF` header.
pub fn parse_rules(payload: &[u8]) -> Result<Rules, QueryError> {
    let mut r = expect_kind(payload, KIND_RULES)?;
    let count = usize::from(r.u16()?);
    if count > MAX_ENTRIES {
        return Err(QueryError::TooLarge);
    }
    let mut rules = Vec::with_capacity(count);
    for _ in 0..count {
        rules.push((r.cstring(MAX_STRING)?, r.cstring(MAX_STRING)?));
    }
    Ok(Rules(rules))
}

/// Reassembles a split response from datagrams in any order.
#[derive(Debug, Default)]
pub struct Reassembler {
    id: Option<u32>,
    parts: Vec<Option<Vec<u8>>>,
    size: usize,
}

impl Reassembler {
    /// An empty reassembler.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a datagram. Returns the complete payload (starting with the `0xFFFFFFFF` header)
    /// once every part arrived, and `None` while parts are missing. A datagram with the
    /// single packet header is returned as is.
    pub fn push(&mut self, datagram: &[u8]) -> Result<Option<Vec<u8>>, QueryError> {
        let mut r = Reader::new(datagram);
        let header = r.bytes(4)?;
        if header == SINGLE {
            return Ok(Some(datagram.to_vec()));
        }
        if header != SPLIT {
            return Err(QueryError::Invalid("unknown packet header"));
        }
        let id = r.u32()?;
        let total = usize::from(r.u8()?);
        let number = usize::from(r.u8()?);
        let _max_size = r.u16()?;
        if id & 0x8000_0000 != 0 {
            return Err(QueryError::Unsupported("bzip2 compressed split packet"));
        }
        if total == 0 || total > MAX_SPLIT_PACKETS {
            return Err(QueryError::Invalid("split packet count out of range"));
        }
        if number >= total {
            return Err(QueryError::Invalid("split packet number out of range"));
        }
        match self.id {
            None => {
                self.id = Some(id);
                self.parts = vec![None; total];
            }
            Some(current) if current != id => {
                return Err(QueryError::Invalid("split packet id changed"));
            }
            Some(_) if self.parts.len() != total => {
                return Err(QueryError::Invalid("split packet count changed"));
            }
            Some(_) => {}
        }
        if self.parts[number].is_none() {
            self.size += r.remaining();
            if self.size > MAX_PAYLOAD {
                return Err(QueryError::TooLarge);
            }
            self.parts[number] = Some(r.rest().to_vec());
        }
        if self.parts.iter().any(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(
            self.parts.iter().flatten().flatten().copied().collect(),
        ))
    }
}

/// An A2S client for one server address.
#[derive(Debug, Clone)]
pub struct A2sClient {
    addr: SocketAddr,
    timeout: Duration,
    retries: u32,
}

impl A2sClient {
    /// A client for `addr`, which must be a loopback address.
    pub fn new(addr: SocketAddr) -> Result<Self, QueryError> {
        ensure_loopback(addr)?;
        Ok(Self {
            addr,
            timeout: DEFAULT_TIMEOUT,
            retries: DEFAULT_RETRIES,
        })
    }

    /// Sets the per-attempt timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets how often a request is resent after a timeout.
    #[must_use]
    pub const fn with_retries(mut self, retries: u32) -> Self {
        self.retries = retries;
        self
    }

    /// Queries `A2S_INFO`.
    pub async fn info(&self) -> Result<Info, QueryError> {
        let (payload, latency) = self.exchange(KIND_INFO, build_info, None).await?;
        let mut info = parse_info(&payload)?;
        info.latency = latency;
        Ok(info)
    }

    /// Queries `A2S_PLAYER`.
    pub async fn players(&self) -> Result<Vec<Player>, QueryError> {
        let (payload, _) = self
            .exchange(
                KIND_PLAYER,
                |c| build_challenged(b'U', c),
                Some(NO_CHALLENGE),
            )
            .await?;
        parse_players(&payload)
    }

    /// Queries `A2S_RULES`.
    pub async fn rules(&self) -> Result<Rules, QueryError> {
        let (payload, _) = self
            .exchange(
                KIND_RULES,
                |c| build_challenged(b'V', c),
                Some(NO_CHALLENGE),
            )
            .await?;
        parse_rules(&payload)
    }

    /// Sends a request, answers challenges, retries on timeout and returns the response
    /// payload with the round trip of the final request.
    async fn exchange(
        &self,
        expected: u8,
        build: impl Fn(Option<[u8; 4]>) -> Vec<u8>,
        mut challenge: Option<[u8; 4]>,
    ) -> Result<(Vec<u8>, Duration), QueryError> {
        let bind: SocketAddr = if self.addr.is_ipv4() {
            (std::net::Ipv4Addr::LOCALHOST, 0).into()
        } else {
            (std::net::Ipv6Addr::LOCALHOST, 0).into()
        };
        let socket = UdpSocket::bind(bind).await?;
        socket.connect(self.addr).await?;
        let mut timeouts = 0;
        let mut challenges = 0;
        loop {
            let started = Instant::now();
            socket.send(&build(challenge)).await?;
            match timeout(self.timeout, receive(&socket)).await {
                Err(_) => {
                    timeouts += 1;
                    if timeouts > self.retries {
                        return Err(QueryError::Timeout);
                    }
                }
                Ok(result) => {
                    let payload = result?;
                    let (kind, mut body) = split_header(&payload)?;
                    if kind == KIND_CHALLENGE {
                        challenges += 1;
                        if challenges > MAX_CHALLENGES {
                            return Err(QueryError::Invalid("too many challenges"));
                        }
                        let mut value = [0u8; 4];
                        value.copy_from_slice(body.bytes(4)?);
                        challenge = Some(value);
                        continue;
                    }
                    if kind != expected {
                        return Err(QueryError::Unexpected(kind));
                    }
                    return Ok((payload, started.elapsed()));
                }
            }
        }
    }
}

fn build_info(challenge: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = SINGLE.to_vec();
    out.push(b'T');
    out.extend_from_slice(INFO_REQUEST);
    if let Some(c) = challenge {
        out.extend_from_slice(&c);
    }
    out
}

fn build_challenged(kind: u8, challenge: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = SINGLE.to_vec();
    out.push(kind);
    out.extend_from_slice(&challenge.unwrap_or(NO_CHALLENGE));
    out
}

/// Receives datagrams until one complete response is assembled.
async fn receive(socket: &UdpSocket) -> Result<Vec<u8>, QueryError> {
    let mut reassembler = Reassembler::new();
    let mut buf = vec![0u8; RECV_BUF];
    loop {
        let n = socket.recv(&mut buf).await?;
        if n == RECV_BUF {
            return Err(QueryError::TooLarge);
        }
        if let Some(payload) = reassembler.push(&buf[..n])? {
            return Ok(payload);
        }
    }
}
